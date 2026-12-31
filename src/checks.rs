use crate::{
    diagnostics::baseline::{Outcome, Stage},
    domain::same_process_start,
    operations::CheckedOperationRefused,
    provider_compatibility::BundleSet,
    scheduler::run_controls::{checks_held, ChecksHeld},
    snapshot::SnapshotManifest,
    store::{
        browser_launch_receipt_in, reserve_browser_launch_receipt_in, BrowserLaunchReceipt,
        BrowserLaunchReservation, Store,
    },
    supervisor::Supervisor,
    workflow::task_access,
};
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use nix::{
    dir::Dir,
    fcntl::{AtFlags, OFlag},
    sys::stat::{fstat, fstatat, FileStat, Mode},
};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    io::Read,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, ChildStderr, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) mod combined;

const PROCESS_INSPECTION_TIMEOUT: Duration = Duration::from_secs(2);
const PROCESS_INSPECTION_LIMIT: usize = 4 * 1024 * 1024;
const INSPECTION_REAP_GRACE: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct InterruptGeneration {
    check_id: String,
    pid: u32,
    start: String,
    group: i32,
    launch_boot: Option<String>,
    anchor: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum CheckInterruptOutcome {
    Issued,
    Pending { reason: String },
    PositivelyStale,
}

#[derive(Default)]
pub(crate) struct CheckInterruptProgress {
    targets: HashMap<InterruptGeneration, CheckInterruptOutcome>,
}

impl CheckInterruptProgress {
    fn attempt(
        &mut self,
        target: InterruptGeneration,
        inspect_and_signal: impl FnOnce() -> CheckInterruptOutcome,
    ) -> bool {
        if matches!(
            self.targets.get(&target),
            Some(CheckInterruptOutcome::Issued | CheckInterruptOutcome::PositivelyStale)
        ) {
            return false;
        }
        let outcome = inspect_and_signal();
        let issued = matches!(outcome, CheckInterruptOutcome::Issued);
        self.targets.insert(target, outcome);
        issued
    }

    pub(crate) fn pending(&self) -> bool {
        self.targets
            .values()
            .any(|value| matches!(value, CheckInterruptOutcome::Pending { .. }))
    }

    pub(crate) fn snapshot(&self) -> Vec<serde_json::Value> {
        self.targets
            .iter()
            .map(|(target, outcome)| {
                serde_json::json!({
                    "check_id":target.check_id,"pid":target.pid,"start_marker":target.start,
                    "process_group":target.group,"outcome":outcome
                })
            })
            .collect()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckSpec {
    pub executable: PathBuf,
    #[serde(default)]
    pub arguments: Vec<String>,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    #[serde(default = "default_version")]
    pub suite_version: i64,
    #[serde(default = "default_cwd")]
    pub cwd: PathBuf,
}
fn default_timeout() -> u64 {
    900
}
fn default_version() -> i64 {
    1
}
fn default_cwd() -> PathBuf {
    PathBuf::from(".")
}

fn browser_check_run_result(result: BrowserCheckRun) -> Result<serde_json::Value> {
    match result {
        BrowserCheckRun::Started(result) | BrowserCheckRun::Existing(result) => Ok(result),
    }
}

fn running_check_result(id: &str, attempt: &str, candidate: &str) -> serde_json::Value {
    serde_json::json!({
        "check_id":id,"attempt_id":attempt,"candidate_hash":candidate,
        "state":"running","browser_wait":"reservation_and_spawn_only",
    })
}

#[derive(Clone)]
struct ScheduledCheckLimit {
    occurrence: String,
    grant: String,
    task: String,
    attempt: String,
    wall_deadline: chrono::DateTime<Utc>,
    monotonic_deadline: Instant,
    command_deadline: Instant,
}

impl ScheduledCheckLimit {
    fn require_runtime(&self) -> Result<()> {
        if Utc::now() >= self.wall_deadline || Instant::now() >= self.monotonic_deadline {
            bail!("The original scheduled runtime allowance has ended")
        }
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    static BEFORE_MARKER: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    pub(crate) static BEFORE_CHECK_RELOAD: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    pub(crate) static BEFORE_CHECK_RESERVE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    static AFTER_MARKER: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    static SPAWN_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BACKGROUND_FINISHED: std::cell::Cell<Option<std::sync::mpsc::Sender<()>>> =
        const { std::cell::Cell::new(None) };
    static BEFORE_BACKGROUND_COMPLETION: std::cell::Cell<Option<std::sync::mpsc::Receiver<()>>> =
        const { std::cell::Cell::new(None) };
    static BEFORE_FINAL_FILES: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    pub(crate) static DURING_BRANCH: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    static DURING_SEALED_INSPECTION: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    pub(crate) static DURING_GRANT: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    static DURING_FAMILY: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

// Keep execution safety separate from the outcome. A later receipt can replace
// a settled result, but can never settle an earlier uncertain launch.
pub(crate) const FINISHED_CHECK: &str = "c.status='finished' AND c.launch_state='finished'
    AND c.finished_at IS NOT NULL AND CASE WHEN json_valid(c.evidence_json) THEN
        json_type(c.evidence_json)='object'
        AND json_extract(c.evidence_json,'$.capture_write_error') IS NULL
        AND coalesce(json_extract(c.evidence_json,'$.observed_stop.reaped'),1)=1
        AND coalesce(json_extract(c.evidence_json,'$.observed_stop.members_quiet'),1)=1
        AND coalesce(json_extract(c.evidence_json,'$.capture_incomplete'),0)=0
        AND coalesce(json_extract(c.evidence_json,'$.descendants_remained_after_kill'),0)=0
    ELSE 0 END";

const ACTIVE_CHECK: &str = "c.status IN ('running','launch_reserved')
    AND c.launch_state NOT IN ('delivery_unknown','cleanup_unknown','capture_failed','proven_nondelivery')
    AND c.finished_at IS NULL";

// Use after selecting the effective receipt. Filtering by this predicate
// before ordering would let an older pass hide incomplete evidence.
pub(crate) fn trip_pass_sql() -> String {
    format!("({FINISHED_CHECK}) AND c.exit_code IS 0 AND c.freshness_state='current' AND c.inputs_hash IS NOT NULL")
}

// Append to a query scoped to one attempt, candidate, revision and check (alias c).
pub(crate) fn effective_run_order() -> String {
    format!(
        "AND NOT (c.status='retry_superseded' AND ({proof}))
             ORDER BY CASE WHEN ({ACTIVE_CHECK}) THEN 1
                           WHEN ({FINISHED_CHECK}) OR (({TERMINAL_REFUSAL}) AND ({proof})) THEN 2
                           ELSE 0 END, c.rowid DESC LIMIT 1",
        proof = crate::recovery::CHECK_UNSPAWNED
    )
}

pub(crate) fn next_trip_check(
    db: &rusqlite::Connection,
    attempt: &str,
    candidate: &str,
) -> Result<Option<String>> {
    Ok(db
        .query_row(
            &format!(
                "SELECT s.check_id FROM trip_selected_checks s JOIN attempts a ON a.id=s.attempt_id
         WHERE a.id=?1 AND s.revision=a.selected_checks_revision AND s.required=1
           AND NOT coalesce((SELECT ({})
               FROM check_runs c WHERE c.attempt_id=a.id AND c.candidate_hash=?2
                 AND c.selected_check_revision=s.revision AND c.check_id=s.check_id {}),0)
         ORDER BY s.check_id LIMIT 1",
                trip_pass_sql(),
                effective_run_order()
            ),
            params![attempt, candidate],
            |r| r.get(0),
        )
        .optional()?)
}

pub(crate) fn restored_trip_pass(
    db: &rusqlite::Connection,
    attempt: &str,
    candidate: &str,
    check: &str,
    run: &str,
) -> Result<bool> {
    Ok(db
        .query_row(
            &format!(
                "SELECT c.id=?4 AND ({}) FROM check_runs c
         JOIN attempts a ON a.id=c.attempt_id AND a.candidate_hash=c.candidate_hash
         JOIN trip_selected_checks s ON s.attempt_id=a.id AND s.revision=a.selected_checks_revision
           AND s.revision=c.selected_check_revision AND s.required=1 AND s.check_id=c.check_id
         WHERE c.attempt_id=?1 AND c.candidate_hash=?2 AND c.check_id=?3 {}",
                trip_pass_sql(),
                effective_run_order()
            ),
            params![attempt, candidate, check, run],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

pub(crate) fn trip_blocker(
    db: &rusqlite::Connection,
    attempt: &str,
    candidate: &str,
    retrying_failure: Option<&str>,
) -> Result<Option<(String, String, String)>> {
    let mut statement = db.prepare(&format!(
        "WITH runs AS (
           SELECT c.id,coalesce(c.check_id,c.suite_name) AS name,c.rowid AS insertion,
             c.selected_check_revision=a.selected_checks_revision AND EXISTS(
                 SELECT 1 FROM trip_selected_checks s WHERE s.attempt_id=a.id
                    AND s.revision=a.selected_checks_revision AND s.required=1
                    AND s.check_id=c.check_id) AS current_revision,
             row_number() OVER (PARTITION BY c.selected_check_revision,c.check_id ORDER BY c.rowid DESC) AS position,
             CASE WHEN ({ACTIVE_CHECK}) THEN 'active'
                  WHEN ({TERMINAL_REFUSAL}) AND ({proof}) THEN 'not_started'
                  WHEN c.status='reconciled_interrupted' THEN 'interrupted'
                  WHEN NOT ({FINISHED_CHECK}) THEN 'uncertain'
                  WHEN ({passed}) THEN 'passed'
                  WHEN c.exit_code IS 0 AND c.freshness_state='current' THEN 'incomplete'
                  ELSE 'finished' END AS outcome
           FROM check_runs c JOIN attempts a ON a.id=c.attempt_id
           WHERE a.id=?1 AND c.candidate_hash=?2
             AND NOT (c.status='retry_superseded' AND ({proof})))
         SELECT name,outcome,id,coalesce(current_revision,0) FROM runs
         WHERE outcome IN ('uncertain','active','interrupted') OR (current_revision AND position=1
           AND (outcome IN ('not_started','incomplete') OR (outcome='finished' AND name IS NOT ?3)))
         ORDER BY CASE outcome WHEN 'uncertain' THEN 0 WHEN 'interrupted' THEN 1 WHEN 'active' THEN 2
                  WHEN 'finished' THEN 3 ELSE 4 END,insertion DESC",
        proof = crate::recovery::CHECK_UNSPAWNED, passed = trip_pass_sql()))?;
    let mut rows = statement.query(params![attempt, candidate, retrying_failure])?;
    let mut interruption = None;
    while let Some(row) = rows.next()? {
        let entry: (String, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
        match entry.1.as_str() {
            "interrupted" => {
                if !verified_interruption(db, attempt, candidate, &entry.2)? {
                    return Ok(Some((entry.0, "uncertain".into(), entry.2)));
                }
                // Match effective_run_order: another row cannot erase an
                // interruption. Only a current selection needs a waiver.
                if row.get::<_, bool>(3)? && interruption.is_none() {
                    interruption = Some(entry);
                }
            }
            "active" | "uncertain" => return Ok(Some(entry)),
            _ => return Ok(interruption.or(Some(entry))),
        }
    }
    Ok(interruption)
}

// The live verifier runs outside the writer. Bind its observation to the
// original check and generation, including the exact recorded descendants.
pub(crate) fn recovery_check_binding(
    db: &rusqlite::Connection,
    attempt: &str,
    recovery: &str,
) -> Result<Option<String>> {
    let identity = db.query_row(
        "SELECT json_array(r.id,c.attempt_id,c.id,c.check_id,c.selected_check_revision,c.candidate_hash,
            c.inputs_hash,c.executable,c.arguments_json,c.cwd,c.check_suite_version,c.launch_state,
            c.launch_boot_identity,c.recovery_root_pid,c.recovery_process_group_id,c.recovery_anchor_json,
            json_extract(c.evidence_json,'$.capture_incomplete'),json_extract(c.evidence_json,'$.capture_settlement'),
            json_extract(r.detail_json,'$.evidence.capture_incomplete'),
            json_extract(r.detail_json,'$.evidence.capture_settlement'),
            (SELECT json_group_array(json_array(p.pid,p.native_start_marker,p.process_group_id,p.parent_pid)
                ORDER BY p.pid,p.native_start_marker) FROM check_processes p WHERE p.check_id=c.id))
         FROM recovery_records r JOIN check_runs c ON c.id=json_extract(r.detail_json,'$.check_id')
           AND c.attempt_id=r.attempt_id
         WHERE r.attempt_id=?1 AND r.id=?2 AND r.session_id IS NULL AND c.check_id IS NOT NULL
           AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings b WHERE b.attempt_id=c.attempt_id
             AND b.family='single_agent') AND NOT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=c.attempt_id)",
        params![attempt, recovery], |row| row.get::<_, String>(0),
    ).optional()?;
    identity.as_ref().map(crate::store::json_hash).transpose()
}

fn verified_interruption(
    db: &rusqlite::Connection,
    attempt: &str,
    candidate: &str,
    run: &str,
) -> Result<bool> {
    // Older confirmations replaced check evidence with the verification.
    // The resolved recovery record still carries the original capture facts.
    let saved = db.query_row(
        "SELECT r.id,c.evidence_json,r.detail_json,c.launch_boot_identity,c.recovery_anchor_json,
            (SELECT count(*) FROM check_processes WHERE check_id=c.id)
         FROM check_runs c JOIN recovery_records r ON r.attempt_id=c.attempt_id
           AND r.session_id IS NULL AND r.state='resolved_quiescent' AND r.resolved_at=c.finished_at
           AND json_extract(r.detail_json,'$.check_id')=c.id AND json_extract(r.detail_json,'$.reconciled_id')=c.id
         JOIN audit_events e ON e.actor_kind='human' AND e.event_code='human.command.applied'
           AND e.entity_kind='attempt' AND e.entity_id=c.attempt_id AND e.created_at=r.resolved_at
           AND json_extract(e.detail_json,'$.state') IN ('recovery_quiescence_confirmed','recovery_identity_confirmed_more_pending')
         JOIN operation_receipts o ON o.operation_id=e.operation_id AND o.result_json=e.detail_json
           AND o.created_at=e.created_at
         WHERE c.id=?3 AND c.attempt_id=?1 AND c.candidate_hash=?2 AND c.status='reconciled_interrupted'
           AND json_valid(c.evidence_json) AND NOT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=c.attempt_id)
           AND NOT EXISTS(SELECT 1 FROM recovery_records pending WHERE pending.attempt_id=c.attempt_id
              AND pending.state='attention_required' AND json_extract(pending.detail_json,'$.check_id')=c.id)
           AND (json_type(c.evidence_json,'$.confirmation') IS NULL OR
             (json_extract(c.evidence_json,'$.confirmation.operation_id')=e.operation_id
              AND json_extract(c.evidence_json,'$.confirmation.recovery_id')=r.id))",
        params![attempt, candidate, run], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?,
            r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?,
            r.get::<_, i64>(5)?)),
    ).optional()?;
    let Some((id, raw, record, boot, anchor, count)) = saved else {
        return Ok(false);
    };
    let evidence: serde_json::Value = serde_json::from_str(&raw)?;
    let record: serde_json::Value = serde_json::from_str(&record)?;
    let verified = &evidence["verification"];
    if verified["attempt_id"] != attempt
        || record["verification"] != *verified
        || record.get("check_confirmation") != evidence.get("confirmation")
        || record["human_annotation"] != evidence["human_annotation"]
        || evidence["human_annotation"]
            .as_str()
            .is_none_or(|note| note.trim().is_empty())
    {
        return Ok(false);
    }
    if let Some(binding) = evidence.get("confirmation") {
        if binding["identity"].as_str().is_none()
            || binding["identity"].as_str() != recovery_check_binding(db, attempt, &id)?.as_deref()
        {
            return Ok(false);
        }
    } else if !evidence.as_object().is_some_and(|fields| fields.len() == 2) {
        // Only the original two-field confirmation may use the legacy proof.
        return Ok(false);
    }
    let Some(checks) = verified["checks"].as_array() else {
        return Ok(false);
    };
    let mut proofs = checks.iter().filter(|item| item["check_id"] == run);
    let Some(check) = proofs.next() else {
        return Ok(false);
    };
    let generation = &check["verification"];
    if proofs.next().is_some()
        || generation["recorded_identities"] != count
        || check.get("capture_settlement").is_none()
    {
        return Ok(false);
    }
    let anchor = anchor
        .as_deref()
        .and_then(|s| serde_json::from_str::<crate::domain::ProcessGenerationAnchor>(s).ok());
    let boot = boot.as_deref();
    let absent = match generation["source"].as_str() {
        Some("operating_system_boot_changed") => anchor
            .as_ref()
            .map(|a| a.boot_identity.as_str())
            .or(boot)
            .is_some_and(|prior| {
                generation["recorded_boot"] == prior
                    && crate::supervisor::boot_identity_proves_reboot(
                        prior,
                        generation["current_boot"].as_str().unwrap_or_default(),
                    )
            }),
        Some(
            "generation_anchor_and_group_absent"
            | "generation_anchor_pid_reused_group_absent"
            | "process_group_leader_generation_replaced",
        ) => anchor.is_some_and(|a| {
            a.process_group_id > 0
                && a.pid == a.process_group_id as u32
                && !a.native_start_marker.trim().is_empty()
                && Some(a.boot_identity.as_str()) == boot
                && generation["anchor_pid"] == a.pid
                && generation["process_group_id"] == a.process_group_id
        }),
        _ => false,
    };
    if !absent {
        return Ok(false);
    }
    let capture = &record["evidence"];
    let incomplete = [capture, &evidence]
        .iter()
        .any(|value| value["capture_incomplete"] == true || value["capture_incomplete"] == 1);
    let source = if evidence.get("confirmation").is_some() {
        if capture.get("capture_settlement").is_some()
            && capture["capture_settlement"] != evidence["capture_settlement"]
        {
            return Ok(false);
        }
        &evidence
    } else {
        capture
    };
    let Ok(settlement) =
        crate::recovery::verify_capture_settlement(run, boot, source, incomplete, generation)
    else {
        return Ok(false);
    };
    Ok(settlement.as_ref().unwrap_or(&serde_json::Value::Null) == &check["capture_settlement"])
}

pub(crate) fn settled_check(
    db: &rusqlite::Connection,
    attempt: &str,
    candidate: &str,
    run: &str,
) -> Result<bool> {
    let settled: bool = db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM check_runs c WHERE c.attempt_id=?1 AND c.candidate_hash=?2
         AND c.id=?3 AND (({FINISHED_CHECK}) OR (c.status!='launch_reserved' AND ({}))))",
            crate::recovery::CHECK_UNSPAWNED
        ),
        params![attempt, candidate, run],
        |r| r.get(0),
    )?;
    Ok(settled || verified_interruption(db, attempt, candidate, run)?)
}

pub(crate) fn project_interruption(
    db: &rusqlite::Connection,
    attempt: &str,
    run: &mut serde_json::Value,
) -> Result<()> {
    if run["status"] == "reconciled_interrupted" {
        let settled = verified_interruption(
            db,
            attempt,
            run["candidate_hash"].as_str().unwrap_or_default(),
            run["id"].as_str().unwrap_or_default(),
        )?;
        run["settled"] = settled.into();
    }
    Ok(())
}

pub(crate) fn trip_checks_passed(
    db: &rusqlite::Connection,
    attempt: &str,
    candidate: &str,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_selected_checks s JOIN attempts a ON a.id=s.attempt_id
         WHERE a.id=?1 AND s.revision=a.selected_checks_revision AND s.required=1)",
        [attempt],
        |r| r.get::<_, bool>(0),
    )? && trip_blocker(db, attempt, candidate, None)?.is_none()
        && next_trip_check(db, attempt, candidate)?.is_none())
}

pub(crate) fn retry_run(
    db: &rusqlite::Connection,
    attempt: &str,
) -> Result<Option<(String, bool)>> {
    let candidate: Option<String> = db
        .query_row(
            "SELECT candidate_hash FROM attempts WHERE id=?1 AND phase='checks'",
            [attempt],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(candidate) = candidate else {
        return Ok(None);
    };
    let waived = crate::workflow::progression::waived(db, attempt, "checks", &candidate)?;
    Ok(trip_blocker(db, attempt, &candidate, None)?
        .map(|(_, state, id)| (id, !waived && state == "not_started")))
}

pub(crate) fn apply_retry(
    tx: &rusqlite::Transaction<'_>,
    attempt: &str,
    expected: Option<&str>,
) -> Result<()> {
    match (retry_run(tx, attempt)?, expected) {
        (Some((run, true)), Some(expected)) if run == expected => {
            if tx.execute(
                "UPDATE check_runs SET status='retry_superseded' WHERE id=?1
                 AND status IN ('launch_failed','precondition_failed')",
                [run],
            )? != 1
            {
                bail!("Check changed before Retry")
            }
        }
        (None, None) => {}
        _ => bail!("Check evidence changed. Refresh before deciding how to continue."),
    }
    Ok(())
}

fn check_attempt_clear(db: &rusqlite::Connection, attempt: &str) -> Result<bool> {
    if crate::workflow::end::blocks_attempt(db, attempt)? {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
         WHERE a.id=?1 AND t.archived_at IS NULL AND a.id=(
             SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
           AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id AND
             (state IN ('requested','draining') OR (kind IN ('cancel','pause_now','manager_stop','manager_change')
              AND state NOT IN ('rejected','finished','cancelled','superseded'))))
           AND NOT EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=t.id AND intent IS NOT NULL)
           AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE (attempt_id=a.id OR id='database-restore-hold')
              AND state='attention_required'))",
        [attempt], |r| r.get(0),
    )?)
}

// Only an explicit desktop rerun may run alongside another selection's
// permission question. Keep the question in place for its original owner.
#[derive(Clone, Copy)]
pub(crate) enum RerunWindow {
    Running,
    PeerApproval,
}

pub(crate) fn rerun_window(
    db: &rusqlite::Connection,
    bundles: &BundleSet,
    attempt: &str,
    candidate: &str,
    check: &str,
) -> Result<Option<RerunWindow>> {
    if checks_held(db, attempt)?
        || !check_attempt_clear(db, attempt)?
        || !crate::workflow::unsettled_effects(db, attempt)?.is_empty()
        || trip_blocker(db, attempt, candidate, None)?.is_some()
    {
        return Ok(None);
    }
    let state = db.query_row(
        "SELECT a.status,t.attention FROM attempts a JOIN tasks t ON t.id=a.task_id
         WHERE a.id=?1 AND a.phase='checks' AND a.candidate_hash=?2 AND t.lifecycle NOT IN ('cancelled','done')
           AND NOT EXISTS(SELECT 1 FROM sessions x JOIN role_generations g ON g.id=x.role_generation_id
               WHERE g.attempt_id=a.id AND g.role!='manager' AND x.status NOT IN ('exited','launch_failed'))
           AND NOT EXISTS(SELECT 1 FROM check_runs c WHERE c.attempt_id=a.id
               AND c.status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))
           AND (a.status='running' OR NOT EXISTS(SELECT 1 FROM recipe_schedule_fires f
               WHERE f.task_id=t.id AND f.authorization_id IS NOT NULL))",
        params![attempt, candidate], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    ).optional()?;
    let Some((status, attention)) = state else {
        return Ok(None);
    };
    if status == "running" && attention == "none" {
        return Ok(Some(RerunWindow::Running));
    }
    if status != "needs_input" || attention != "needs_input" {
        return Ok(None);
    }
    let Some(peer) = next_trip_check(db, attempt, candidate)? else {
        return Ok(None);
    };
    if peer == check || selected_authorized_on(db, bundles, attempt, &peer)? {
        return Ok(None);
    }
    let exact: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN audit_events e ON e.entity_id=a.id
         WHERE a.id=?1 AND e.created_at>=a.updated_at
           AND e.rowid=(SELECT max(rowid) FROM audit_events WHERE entity_id=a.id
               AND entity_kind='attempt' AND event_code='attempt.attention.changed')
           AND json_extract(e.detail_json,'$.attention')='needs_input'
           AND json_extract(e.detail_json,'$.reason')='check_needs_approval'
           AND json_extract(e.detail_json,'$.candidate')=a.candidate_hash
           AND json_extract(e.detail_json,'$.revision')=a.selected_checks_revision
           AND json_extract(e.detail_json,'$.check_id')=?2
           AND json_extract(e.detail_json,'$.check_run_id') IS NULL)",
        params![attempt, peer],
        |r| r.get(0),
    )?;
    Ok(exact.then_some(RerunWindow::PeerApproval))
}

// A desktop rerun leaves the peer's question open while it owns the
// process. Only its recorded reservation can displace that exact question.
pub(crate) fn rerun_for_approval(
    db: &rusqlite::Connection,
    attempt: &str,
    hold: &str,
    run: &str,
) -> Result<bool> {
    let proof = db.query_row(
        "SELECT e.detail_json,o.request_hash FROM check_runs c JOIN attempts a ON a.id=c.attempt_id
         JOIN audit_events e ON e.entity_id=c.check_id AND e.entity_kind='operation'
           AND e.event_code='browser.launch.reserved' AND e.actor_kind='human'
         JOIN operation_receipts o ON o.operation_id=e.operation_id
           AND o.actor_key='human_control' AND o.operation_kind='check_run'
         WHERE c.attempt_id=?1 AND c.id=?3 AND c.candidate_hash=a.candidate_hash
           AND c.selected_check_revision=a.selected_checks_revision
           AND json_extract(e.detail_json,'$.operation_kind')='check_run'
           AND json_extract(e.detail_json,'$.authority.peer_approval_hold_id')=?2
           AND json_extract(e.detail_json,'$.authority.check_run_id')=c.id
           AND json_extract(e.detail_json,'$.authority.attempt_id')=a.id
           AND json_extract(e.detail_json,'$.authority.check_id')=c.check_id
           AND json_extract(e.detail_json,'$.authority.candidate_hash')=a.candidate_hash
           AND json_extract(e.detail_json,'$.authority.selected_revision')=a.selected_checks_revision
           AND json_extract(e.detail_json,'$.authority.inputs_hash')=c.inputs_hash
           AND EXISTS(SELECT 1 FROM check_runs p WHERE p.attempt_id=a.id AND p.check_id=c.check_id
               AND p.candidate_hash=a.candidate_hash AND p.selected_check_revision=a.selected_checks_revision
               AND p.rowid<c.rowid AND p.id=json_extract(e.detail_json,'$.authority.prior_run_id'))",
        params![attempt, hold, run], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    ).optional()?;
    let Some((detail, hash)) = proof else {
        return Ok(false);
    };
    let detail: serde_json::Value = serde_json::from_str(&detail)?;
    Ok(crate::store::json_hash(&serde_json::json!({
        "input_hash":detail["input_hash"], "authority":detail["authority"],
    }))? == hash)
}

struct SelectedCheckBinding {
    observed: Option<CheckObservation>,
    automatic: bool,
    rerun: Option<RerunWindow>,
    schedule_limit: Option<ScheduledCheckLimit>,
    check_id: String,
    selected_revision: i64,
    inputs_hash: String,
    acceptance_coverage: String,
    authority: SelectedCheckAuthority,
    exact_command_hash: String,
    scope_hash: String,
}

#[derive(Clone, PartialEq)]
enum SelectedCheckAuthority {
    Exact(String),
    TaskAccess {
        grant_id: String,
        single_agent: bool,
    },
    Family {
        id: String,
        revision: i64,
        origin_authorization_id: Option<String>,
    },
    /// A `workflow_check_authorizations` row of a Single agent run.
    SingleAgent(String),
}

impl SelectedCheckAuthority {
    fn receipt(&self) -> serde_json::Value {
        match self {
            Self::TaskAccess { grant_id, .. } => serde_json::json!({
                "kind":"task_access", "grant_id":grant_id,
            }),
            Self::Exact(id) => serde_json::json!({
                "kind":"exact",
                "authorization_id":id,
            }),
            Self::SingleAgent(id) => serde_json::json!({
                "kind":"single_agent",
                "authorization_id":id,
            }),
            Self::Family {
                id,
                revision,
                origin_authorization_id,
            } => serde_json::json!({
                "kind":"family",
                "rule_id":id,
                "rule_revision":revision,
                "origin_authorization_id":origin_authorization_id,
            }),
        }
    }

    fn from_trip_receipt(receipt: &serde_json::Value) -> Option<Self> {
        let text = |key: &str| receipt[key].as_str().map(str::to_owned);
        match receipt["kind"].as_str()? {
            "exact" => Some(Self::Exact(text("authorization_id")?)),
            "task_access" => Some(Self::TaskAccess {
                grant_id: text("grant_id")?,
                single_agent: false,
            }),
            "family" => Some(Self::Family {
                id: text("rule_id")?,
                revision: receipt["rule_revision"].as_i64()?,
                origin_authorization_id: text("origin_authorization_id"),
            }),
            _ => None,
        }
    }

    /// The permission this run used, unless a later decision or withdrawal
    /// ended it. A spent approval and an expired grant remain evidence.
    fn trip_run_facts(
        &self,
        db: &rusqlite::Connection,
        attempt: &str,
        run: &str,
        check: &str,
        identity: &SingleAgentCheckIdentity,
    ) -> Result<Option<serde_json::Value>> {
        struct Decision {
            id: String,
            decision: String,
            lifetime: String,
            consumed_at: Option<String>,
            rule: Option<String>,
        }
        let latest = db
            .query_row(
                "SELECT id,decision,lifetime,consumed_at,matching_rule_id FROM trip_check_authorizations
                 WHERE attempt_id=?1 AND check_id=?2 AND selected_revision=?3
                   AND exact_command_hash=?4 AND scope_hash=?5 ORDER BY rowid DESC LIMIT 1",
                params![
                    attempt,
                    check,
                    identity.selected_revision,
                    identity.command_hash,
                    identity.scope_hash
                ],
                |row| {
                    Ok(Decision {
                        id: row.get(0)?,
                        decision: row.get(1)?,
                        lifetime: row.get(2)?,
                        consumed_at: row.get(3)?,
                        rule: row.get(4)?,
                    })
                },
            )
            .optional()?;
        if latest.as_ref().is_some_and(|d| d.decision != "approved") {
            return Ok(None);
        }
        let mut facts = self.receipt();
        let run_grant = check_grant(db, attempt, run)?;
        let current = match self {
            Self::Exact(id) => {
                let Some(used) = latest.as_ref().filter(|d| d.id == *id) else {
                    return Ok(None);
                };
                facts["lifetime"] = used.lifetime.as_str().into();
                facts["consumed_at"] = used.consumed_at.as_deref().into();
                run_grant.is_none()
                    && (used.lifetime == "reusable"
                        || (used.lifetime == "once" && used.consumed_at.is_some()))
            }
            Self::TaskAccess {
                grant_id,
                single_agent: false,
            } => {
                let scope: Option<String> = db
                    .query_row(
                        "SELECT scope_hash FROM task_access_grants
                         WHERE id=?1 AND attempt_id=?2 AND state IN ('active','expired')",
                        params![grant_id, attempt],
                        |row| row.get(0),
                    )
                    .optional()?;
                facts["scope_hash"] = scope.as_deref().into();
                scope.is_some() && latest.is_none() && run_grant.as_ref() == Some(grant_id)
            }
            Self::Family {
                id,
                revision,
                origin_authorization_id: origin,
            } => {
                let rule: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM trip_check_permission_rules r
                     JOIN attempts a ON a.id=?3 JOIN tasks t ON t.id=a.task_id
                     WHERE r.id=?1 AND r.revision=?2 AND r.project_id=t.project_id
                       AND r.source='service_check' AND r.revoked_at IS NULL)",
                    params![id, revision, attempt],
                    |row| row.get(0),
                )?;
                rule && run_grant.is_none()
                    && origin.as_ref().is_none_or(|origin| {
                        latest.as_ref().is_some_and(|d| {
                            d.id == *origin && d.lifetime == "family" && d.rule.as_ref() == Some(id)
                        })
                    })
            }
            Self::TaskAccess { .. } | Self::SingleAgent(_) => false,
        };
        facts["latest_decision_id"] = latest.map(|d| d.id).into();
        Ok(current.then_some(facts))
    }
}

const LOCAL_CHECK_RESERVED: &str = "task_access.local_check_reserved";

fn local_check_facts(
    db: &rusqlite::Connection,
    attempt: &str,
    run: &str,
    authority: &SelectedCheckAuthority,
) -> Result<Option<serde_json::Value>> {
    let saved: Option<(String, String, String, String)> = db
        .query_row(
            "SELECT c.check_id,c.acceptance_coverage_json,
                json_array(c.executable,c.arguments_json,c.cwd,c.suite_name,c.check_suite_version),
                json_object('version',1,'task_id',a.task_id,'attempt_id',a.id,'check_run_id',c.id,
                  'check_id',c.check_id,'workspace_id',w.id,'workspace_owner',o.generation,
                  'workspace_generation',d.generation,'snapshot_id',s.id,'candidate_hash',c.candidate_hash,
                  'selected_revision',c.selected_check_revision,'inputs_hash',c.inputs_hash,
                  'reserved_at',c.created_at)
             FROM check_runs c JOIN attempts a ON a.id=c.attempt_id AND a.candidate_hash=c.candidate_hash
               AND a.selected_checks_revision=c.selected_check_revision
             JOIN workspaces w ON w.attempt_id=a.id AND w.state='ready'
             JOIN task_branch_owners o ON o.attempt_id=a.id AND o.task_id=a.task_id AND o.workspace_id=w.id
             JOIN delivery_workspaces d ON d.workspace_id=w.id
             JOIN snapshots s ON s.attempt_id=a.id AND s.kind='candidate' AND s.complete=1
               AND s.manifest_hash=a.candidate_hash
             WHERE c.id=?1 AND a.id=?2 AND c.check_id IS NOT NULL AND c.inputs_hash IS NOT NULL
             ORDER BY s.rowid DESC LIMIT 1",
            params![run, attempt],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((check, coverage, execution, facts)) = saved else {
        return Ok(None);
    };
    let Some(identity) = trip_check_identity(db, attempt, &check, false)? else {
        return Ok(None);
    };
    if identity.acceptance != coverage {
        return Ok(None);
    }
    let Some(authority) = authority.trip_run_facts(db, attempt, run, &check, &identity)? else {
        return Ok(None);
    };
    let mut facts: serde_json::Value = serde_json::from_str(&facts)?;
    facts["spec_hash"] = crate::store::json_hash(&(
        execution,
        identity.timeout_seconds,
        &identity.relevant_inputs,
    ))?
    .into();
    facts["coverage_hash"] = crate::store::json_hash(&coverage)?.into();
    facts["exact_command_hash"] = identity.command_hash.into();
    facts["scope_hash"] = identity.scope_hash.into();
    facts["authority"] = authority;
    Ok(Some(facts))
}

/// The reservation's own record of its permission, if nothing changed since.
fn local_check_permission(
    db: &rusqlite::Connection,
    attempt: &str,
    run: &str,
) -> Result<Option<serde_json::Value>> {
    let saved: Option<String> = db.query_row(
        "SELECT CASE WHEN count(*)=1 AND min(actor_kind='service' AND entity_kind='attempt'
             AND entity_id=?2)=1 THEN min(detail_json) END
         FROM audit_events WHERE operation_id=?1 AND event_code=?3",
        params![run, attempt, LOCAL_CHECK_RESERVED],
        |row| row.get(0),
    )?;
    let Some(saved) = saved.and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
    else {
        return Ok(None);
    };
    let Some(authority) = SelectedCheckAuthority::from_trip_receipt(&saved["authority"]) else {
        return Ok(None);
    };
    Ok(local_check_facts(db, attempt, run, &authority)?.filter(|current| *current == saved))
}

/// None means at least one required pass has no current proof of who allowed it.
pub(crate) fn local_check_proof(
    db: &rusqlite::Connection,
    attempt: &str,
) -> Result<Option<String>> {
    let mut statement = db.prepare(&format!(
        "SELECT (SELECT CASE WHEN ({}) THEN c.id END FROM check_runs c
            WHERE c.attempt_id=a.id AND c.candidate_hash=a.candidate_hash
              AND c.selected_check_revision=s.revision AND c.check_id=s.check_id {})
         FROM trip_selected_checks s JOIN attempts a ON a.id=s.attempt_id
         WHERE a.id=?1 AND s.revision=a.selected_checks_revision AND s.required=1 ORDER BY s.check_id",
        trip_pass_sql(),
        effective_run_order()
    ))?;
    let runs = statement
        .query_map([attempt], |row| row.get::<_, Option<String>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut proof = Vec::new();
    for run in runs {
        let Some(run) = run else {
            return Ok(None);
        };
        let Some(permission) = local_check_permission(db, attempt, &run)? else {
            return Ok(None);
        };
        proof.push(permission);
    }
    if proof.is_empty() {
        return Ok(None);
    }
    crate::store::json_hash(&proof).map(Some)
}

impl SelectedCheckBinding {
    fn launch_status(&self) -> &'static str {
        match self.rerun {
            Some(RerunWindow::PeerApproval) => "needs_input",
            _ => "running",
        }
    }

    /// Resolve the exact command again so a later denial, a replaced selection
    /// or a revoked task grant wins even during candidate verification.
    fn require_task_access(
        &self,
        connection: &rusqlite::Connection,
        bundles: &BundleSet,
        attempt: &str,
        grant_id: &str,
        single_agent: bool,
    ) -> Result<()> {
        let current = if single_agent {
            let identity = single_agent_check_identity(connection, attempt, &self.check_id)?
                .ok_or_else(|| anyhow!("The task's check selection changed before launch"))?;
            identity.command_hash == self.exact_command_hash
                && identity.scope_hash == self.scope_hash
                && matches!(
                    single_agent_check_authorization(
                        connection,
                        bundles,
                        attempt,
                        &self.check_id,
                        &identity,
                    )?,
                    SingleAgentCheckAuthorization::TaskAccess(id) if id == grant_id
                )
        } else {
            matches!(
                trip_selected_authority_on(
                    connection,
                    bundles,
                    attempt,
                    &self.check_id,
                    Some(self),
                )?,
                Some(SelectedCheckAuthority::TaskAccess { grant_id: id, .. }) if id == grant_id
            )
        };
        if !current {
            bail!("Task access or the selected check changed. Review the task before continuing.")
        }
        Ok(())
    }
}

enum CheckAccess {
    Ordinary,
    Full(String),
    Limited(task_access::LimitedAccess),
    /// Inspected while the attempt waits. It never supplies launch authority.
    Held(task_access::LimitedAccess),
    Withdrawn(String),
    Stale,
}

impl CheckAccess {
    fn inspect(db: &rusqlite::Connection, bundles: &BundleSet, attempt: &str) -> Result<Self> {
        use task_access::LimitedCheck;
        match task_access::LimitedAccess::inspect_check(db, bundles, attempt) {
            Ok(Some(LimitedCheck::Live(access))) => Ok(Self::Limited(access)),
            Ok(Some(LimitedCheck::Held(access))) => Ok(Self::Held(access)),
            Ok(Some(LimitedCheck::Withdrawn(binding))) => Ok(Self::Withdrawn(binding)),
            Ok(None) => {
                Ok(task_access::grant_id_in(db, attempt)?.map_or(Self::Ordinary, Self::Full))
            }
            Err(error)
                if error
                    .downcast_ref::<rusqlite::Error>()
                    .is_some_and(|e| !matches!(e, rusqlite::Error::QueryReturnedNoRows)) =>
            {
                Err(error)
            }
            Err(_) => Ok(Self::Stale),
        }
    }

    fn grant(&self, single: bool, check: &str) -> Option<&str> {
        match self {
            Self::Full(id) => Some(id),
            Self::Limited(access) => access.check_grant(single, check),
            Self::Ordinary | Self::Held(_) | Self::Withdrawn(_) | Self::Stale => None,
        }
    }

    fn covers_run(
        &self,
        db: &rusqlite::Connection,
        attempt: &str,
        run: &str,
        grant: &str,
    ) -> Result<bool> {
        let Self::Limited(access) = self else {
            return Ok(matches!(self, Self::Full(id) if id == grant));
        };
        let selection: Option<(String, bool)> = db
            .query_row(
                "SELECT c.check_id,a.phase='awaiting_checks' FROM check_runs c
             JOIN attempts a ON a.id=c.attempt_id WHERE c.id=?1 AND a.id=?2",
                params![run, attempt],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((check, single)) = selection else {
            return Ok(false);
        };
        if access.check_grant(single, &check) != Some(grant) {
            return Ok(false);
        }
        let Some(row) = selected_identity(db, attempt, &check, !single)? else {
            return Ok(false);
        };
        let decisions = if single {
            "workflow_check_authorizations"
        } else {
            "trip_check_authorizations"
        };
        Ok(db.query_row(
            &format!(
                "SELECT count(*)=1 AND count(*) FILTER (WHERE e.actor_kind='service'
                AND c.candidate_hash=?3 AND c.selected_check_revision=?4
                AND json_extract(e.detail_json,'$.grant_id')=?5
                AND json_extract(e.detail_json,'$.check_run_id')=c.id
                AND json_extract(e.detail_json,'$.check_id')=c.check_id
                AND json_extract(e.detail_json,'$.candidate_hash')=c.candidate_hash
                AND json_extract(e.detail_json,'$.selected_revision')=c.selected_check_revision
                AND json_extract(e.detail_json,'$.exact_command_hash')=?6
                AND json_extract(e.detail_json,'$.scope_hash')=?7
                AND json_extract(e.detail_json,'$.task_access_binding')=?8
                AND NOT EXISTS(SELECT 1 FROM {decisions} d WHERE d.attempt_id=?2
                    AND d.check_id=c.check_id AND d.selected_revision=?4
                    AND d.exact_command_hash=?6 AND d.scope_hash=?7))=1
             FROM check_runs c JOIN audit_events e ON e.operation_id=c.id
             WHERE c.id=?1 AND c.attempt_id=?2 AND e.entity_kind='attempt'
               AND e.entity_id=?2 AND e.event_code='task_access.check_reserved'"
            ),
            params![
                run,
                attempt,
                row.candidate_hash,
                row.selected_revision,
                grant,
                row.command_hash,
                row.scope_hash,
                access.binding()
            ],
            |r| r.get(0),
        )?)
    }
}

/// End fences all checks. Grant withdrawal stops only checks that relied on it.
fn task_check_stop(
    connection: &rusqlite::Connection,
    bundles: &BundleSet,
    attempt: &str,
    run: &str,
) -> Result<Option<&'static str>> {
    if crate::workflow::end::blocks_attempt(connection, attempt)? {
        return Ok(Some(
            if task_access::LimitedAccess::invocation_link(connection, attempt)?.is_some() {
                LIMITED_CHECK_STOP
            } else {
                TASK_CHECK_STOP
            },
        ));
    }
    let Some(grant) = check_grant(connection, attempt, run)? else {
        let lost: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM audit_events WHERE operation_id=?1
             AND entity_kind='attempt' AND entity_id=?2 AND event_code='task_access.check_reserved'
             AND json_type(detail_json,'$.task_access_binding')='text')",
            params![run, attempt],
            |row| row.get(0),
        )?;
        return Ok(lost.then_some(LIMITED_CHECK_STOP));
    };
    let access = CheckAccess::inspect(connection, bundles, attempt)?;
    Ok(
        (!access.covers_run(connection, attempt, run, &grant)?).then_some(match access {
            CheckAccess::Ordinary | CheckAccess::Full(_) => TASK_CHECK_STOP,
            _ => LIMITED_CHECK_STOP,
        }),
    )
}

fn check_grant(
    connection: &rusqlite::Connection,
    attempt: &str,
    run: &str,
) -> Result<Option<String>> {
    Ok(connection.query_row(
        "SELECT json_extract(evidence_json,'$.task_access_grant_id') FROM check_runs
         WHERE id=?1 AND attempt_id=?2 AND json_type(evidence_json,'$.task_access_grant_id') IS NOT NULL",
        params![run,attempt], |row| row.get(0),
    ).optional()?)
}

const TASK_CHECK_STOP: &str =
    "Full access paused, ended or changed. Review the task before running this check again.";
const LIMITED_CHECK_STOP: &str =
    "Check permission paused, ended or changed. Review the task before running this check again.";

// A changed reservation cannot be settled by the previous marker owner.
const MARKER_BINDING: &str = "json_array(rowid,candidate_hash,selected_check_revision,
    inputs_hash,cwd,executable,arguments_json,check_suite_version,acceptance_coverage_json,
    freshness_state,created_at)";

// Only the caller still holding the spawn gate can use this marker. Its
// initial capture flag must still be set and no birth may have been recorded.
const OWNED_SPAWN_MARKER: &str = "
    c.status='launch_reserved' AND c.launch_state='spawning'
    AND c.freshness_state IN ('reserved','unknown')
    AND c.recovery_root_pid IS NULL AND c.recovery_process_group_id IS NULL
    AND c.recovery_anchor_json IS NULL AND c.exit_code IS NULL AND c.finished_at IS NULL
    AND c.elapsed_millis IS NULL AND c.launch_error IS NULL
    AND c.launch_boot_identity IS NOT NULL
    AND (c.check_id IS NULL OR json_extract(c.evidence_json,'$.ownership')='reserved')
    AND json_type(c.evidence_json,'$.capture_incomplete')='true'
    AND NOT EXISTS(SELECT 1 FROM json_each(c.evidence_json)
      WHERE key NOT IN ('suite','ownership','check_authorization_id','task_access_grant_id','capture_incomplete')
         OR (key!='capture_incomplete' AND type!='text')
         OR (key='ownership' AND value!='reserved') OR (key='suite' AND value!=c.suite_name))
    AND NOT EXISTS(SELECT 1 FROM json_each(c.evidence_json) GROUP BY key HAVING count(*)>1)
    AND NOT EXISTS(SELECT 1 FROM check_processes p WHERE p.check_id=c.id)";

pub(crate) struct SelectedCommand<'a> {
    pub(crate) workspace: &'a str,
    pub(crate) kind: &'a str,
    pub(crate) executable: Option<String>,
    pub(crate) arguments: Option<&'a str>,
    pub(crate) shell: Option<String>,
    pub(crate) cwd: &'a str,
    pub(crate) timeout_seconds: i64,
    pub(crate) revision: i64,
    pub(crate) relevant_inputs: &'a str,
}

fn escapes_root(path: &Path) -> bool {
    path.is_absolute()
        || path.components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
}

/// The contained spec of an exact selected command and the hash of its
/// relevant inputs as they are now in the worktree.
pub(crate) fn selected_check_spec(command: &SelectedCommand<'_>) -> Result<(CheckSpec, String)> {
    let cwd_path = PathBuf::from(command.cwd);
    if escapes_root(&cwd_path) {
        bail!("selected check cwd must remain inside the worktree")
    }
    let workspace_path = PathBuf::from(command.workspace);
    let resolved_cwd = crate::trip::contained_path(&workspace_path, command.cwd, true)?;
    if !resolved_cwd.is_dir() {
        bail!("selected check working directory must be a contained directory")
    }
    let inputs: Vec<String> = serde_json::from_str(command.relevant_inputs)?;
    let mut input_hashes = Vec::new();
    let mut input_bytes = 0u64;
    for relative in inputs {
        if escapes_root(Path::new(&relative)) {
            bail!("check relevant input escapes the worktree")
        }
        let path = crate::trip::contained_path(&workspace_path, &relative, true)?;
        let metadata = std::fs::symlink_metadata(&path)
            .with_context(|| format!("inspect check input {relative}"))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            bail!("check relevant input must be a regular non-symlink file: {relative}")
        }
        input_bytes = input_bytes
            .checked_add(metadata.len())
            .context("Check inputs size overflow")?;
        if input_bytes > crate::snapshot::SNAPSHOT_LIMIT {
            bail!("Check inputs exceed 100 MiB")
        }
        let data = crate::snapshot::read_snapshot_file(&path)
            .context("Cannot verify a selected check input within the 10 MiB file limit")?;
        if data.len() as u64 != metadata.len() {
            bail!("Check input changed while reading it")
        }
        input_hashes.push(
            serde_json::json!({"path":relative,"sha256":hex::encode(sha2::Sha256::digest(data))}),
        );
    }
    let inputs_hash = crate::store::json_hash(&input_hashes)?;
    let spec = match command.kind {
        "structured_argv" | "exact_argv" => CheckSpec {
            executable: command
                .executable
                .clone()
                .ok_or_else(|| anyhow!("structured check executable is missing"))?
                .into(),
            arguments: serde_json::from_str(command.arguments.unwrap_or("[]"))?,
            timeout_seconds: command.timeout_seconds as u64,
            suite_version: command.revision,
            cwd: cwd_path,
        },
        "exact_shell" => CheckSpec {
            executable: PathBuf::from("/bin/sh"),
            arguments: vec![
                "-lc".into(),
                command
                    .shell
                    .clone()
                    .ok_or_else(|| anyhow!("exact shell command is missing"))?,
            ],
            timeout_seconds: command.timeout_seconds as u64,
            suite_version: command.revision,
            cwd: cwd_path,
        },
        _ => bail!("unsupported selected check command kind"),
    };
    Ok((spec, inputs_hash))
}

/// One selected check of a Single agent run bound to the run's current
/// frozen candidate, while the result awaits checks or a person.
/// Authorization, reservation and acceptance all derive the hashes here, so a
/// changed command, configuration or candidate never matches an earlier
/// decision.
#[derive(PartialEq)]
pub(crate) struct SingleAgentCheckIdentity {
    pub workspace: String,
    pub candidate_hash: String,
    pub selected_revision: i64,
    pub command_kind: String,
    pub executable: Option<String>,
    pub arguments: Option<String>,
    pub shell: Option<String>,
    pub cwd: String,
    pub timeout_seconds: i64,
    pub acceptance: String,
    pub relevant_inputs: String,
    pub command_hash: String,
    pub scope_hash: String,
}

pub(crate) fn single_agent_check_identity(
    connection: &rusqlite::Connection,
    attempt: &str,
    check_id: &str,
) -> Result<Option<SingleAgentCheckIdentity>> {
    let row = connection
        .query_row(
            "SELECT w.path,a.candidate_hash,r.selected_check_revision,c.command_kind,c.executable,
                    c.arguments_json,c.shell_command,c.cwd,c.timeout_seconds,c.acceptance_rows_json,
                    c.relevant_inputs_json,b.execution_config_hash
             FROM attempts a JOIN workspaces w ON w.attempt_id=a.id AND w.state='ready'
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
               AND b.definition_state='available'
             JOIN workflow_result_bindings r ON r.attempt_id=a.id AND r.state IN ('awaiting_checks','awaiting_review','review_running','review_changes_requested','awaiting_human')
               AND r.candidate_hash=a.candidate_hash
             JOIN workflow_check_selections s ON s.attempt_id=a.id AND s.revision=r.selected_check_revision
               AND s.check_id=?2
             JOIN execution_verification_checks c ON c.id=s.check_id
               AND c.execution_config_revision_id=b.execution_config_revision_id
             WHERE a.id=?1 AND a.phase IN ('awaiting_checks','awaiting_review','review_running','review_changes_requested','awaiting_human')",
            params![attempt, check_id],
            |row| {
                Ok((
                    (row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?),
                    (
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, i64>(8)?,
                    ),
                    (row.get::<_, String>(9)?, row.get::<_, String>(10)?, row.get::<_, Option<String>>(11)?),
                ))
            },
        )
        .optional()?;
    let Some((
        (workspace, candidate_hash, selected_revision),
        (command_kind, executable, arguments, shell, cwd, timeout_seconds),
        (acceptance, relevant_inputs, configuration_hash),
    )) = row
    else {
        return Ok(None);
    };
    let command_hash = crate::store::json_hash(&serde_json::json!({
        "kind": command_kind, "executable": executable, "arguments": arguments,
        "shell": shell, "cwd": cwd, "timeout_seconds": timeout_seconds,
    }))?;
    let scope_hash = crate::store::json_hash(&serde_json::json!({
        "family": "single_agent", "attempt_id": attempt, "candidate_hash": candidate_hash,
        "check_id": check_id, "selected_revision": selected_revision, "cwd": cwd,
        "execution_config_hash": configuration_hash,
    }))?;
    Ok(Some(SingleAgentCheckIdentity {
        workspace,
        candidate_hash,
        selected_revision,
        command_kind,
        executable,
        arguments,
        shell,
        cwd,
        timeout_seconds,
        acceptance,
        relevant_inputs,
        command_hash,
        scope_hash,
    }))
}

fn selected_identity(
    db: &rusqlite::Connection,
    attempt: &str,
    check_id: &str,
    trip: bool,
) -> Result<Option<SingleAgentCheckIdentity>> {
    if trip {
        trip_check_identity(db, attempt, check_id, true)
    } else {
        single_agent_check_identity(db, attempt, check_id)
    }
}

fn trip_check_identity(
    db: &rusqlite::Connection,
    attempt: &str,
    check_id: &str,
    checking: bool,
) -> Result<Option<SingleAgentCheckIdentity>> {
    let Some(mut row) = db
        .query_row(
            "SELECT w.path,a.candidate_hash,a.selected_checks_revision,c.command_kind,c.executable,
                    c.arguments_json,c.shell_command,c.cwd,c.timeout_seconds,c.acceptance_rows_json,c.relevant_inputs_json
             FROM attempts a JOIN workspaces w ON w.attempt_id=a.id AND w.state='ready'
             JOIN trip_selected_checks s ON s.attempt_id=a.id AND s.revision=a.selected_checks_revision AND s.required=1
             JOIN trip_verification_checks c ON c.id=s.check_id AND c.enabled=1
             WHERE a.id=?1 AND (?3=0 OR a.phase='checks') AND s.check_id=?2",
            params![attempt,check_id,checking], |r| Ok(SingleAgentCheckIdentity {
                workspace:r.get(0)?, candidate_hash:r.get(1)?, selected_revision:r.get(2)?,
                command_kind:r.get(3)?, executable:r.get(4)?, arguments:r.get(5)?, shell:r.get(6)?,
                cwd:r.get(7)?, timeout_seconds:r.get(8)?, acceptance:r.get(9)?, relevant_inputs:r.get(10)?,
                command_hash:String::new(), scope_hash:String::new(),
            }))
        .optional()?
    else {
        return Ok(None);
    };
    row.command_hash = crate::store::json_hash(&serde_json::json!({
        "kind":row.command_kind,"executable":row.executable,"arguments":row.arguments,
        "shell":row.shell,"cwd":row.cwd
    }))?;
    row.scope_hash = crate::store::json_hash(&serde_json::json!({
        "attempt_id":attempt,"candidate_hash":row.candidate_hash,"check_id":check_id,
        "selected_revision":row.selected_revision,"cwd":row.cwd
    }))?;
    Ok(Some(row))
}

impl SingleAgentCheckIdentity {
    fn configured_executable(&self) -> Result<&Path> {
        let path = match self.command_kind.as_str() {
            "exact_shell" => "/bin/sh",
            _ => self
                .executable
                .as_deref()
                .context("Missing configured executable")?,
        };
        Ok(Path::new(path))
    }

    fn executable_ready(&self) -> Result<()> {
        executable_ready(self.configured_executable()?)
    }

    fn spec(&self) -> Result<(CheckSpec, String)> {
        selected_check_spec(&SelectedCommand {
            workspace: &self.workspace,
            kind: &self.command_kind,
            executable: self.executable.clone(),
            arguments: self.arguments.as_deref(),
            shell: self.shell.clone(),
            cwd: &self.cwd,
            timeout_seconds: self.timeout_seconds,
            revision: self.selected_revision,
            relevant_inputs: &self.relevant_inputs,
        })
    }
}

impl SelectedCheckBinding {
    fn marker_identity(
        &self,
        db: &rusqlite::Connection,
        attempt: &str,
    ) -> Result<SingleAgentCheckIdentity> {
        let trip = !matches!(
            self.authority,
            SelectedCheckAuthority::SingleAgent(_)
                | SelectedCheckAuthority::TaskAccess {
                    single_agent: true,
                    ..
                }
        );
        let row = selected_identity(db, attempt, &self.check_id, trip)?
            .context("selected check changed before launch")?;
        if row.command_hash != self.exact_command_hash
            || row.scope_hash != self.scope_hash
            || row.selected_revision != self.selected_revision
            || row.acceptance != self.acceptance_coverage
        {
            bail!("selected command, candidate or scope changed before launch")
        }
        Ok(row)
    }

    fn require_marker_authority(
        &self,
        db: &rusqlite::Connection,
        attempt: &str,
        inspection: &CheckInspection,
    ) -> Result<()> {
        let valid = match &self.authority {
            SelectedCheckAuthority::SingleAgent(id) | SelectedCheckAuthority::Exact(id) => {
                let (table, decision, reusable) =
                    if matches!(self.authority, SelectedCheckAuthority::Exact(_)) {
                        ("trip_check_authorizations", "approved", "reusable")
                    } else {
                        ("workflow_check_authorizations", "authorized", "run")
                    };
                db.query_row(&format!("SELECT id=?6 AND decision=?7 AND
                    (lifetime=?8 OR (lifetime='once' AND consumed_at IS NOT NULL)) FROM {table}
                    WHERE attempt_id=?1 AND check_id=?2 AND selected_revision=?3 AND exact_command_hash=?4
                      AND scope_hash=?5 ORDER BY rowid DESC LIMIT 1"),
                    params![attempt,self.check_id,self.selected_revision,self.exact_command_hash,
                            self.scope_hash,id,decision,reusable], |r|r.get::<_,bool>(0)).optional()?.unwrap_or(false)
            }
            SelectedCheckAuthority::Family { id, revision, .. } => {
                inspection.matches_rule(db, attempt, id, *revision)?
            }
            SelectedCheckAuthority::TaskAccess {
                grant_id,
                single_agent,
            } => inspection.access.grant(*single_agent, &self.check_id) == Some(grant_id.as_str()),
        };
        if !valid {
            bail!("check authority changed after reservation")
        }
        Ok(())
    }
}

pub(crate) enum SingleAgentCheckAuthorization {
    Authorized(String),
    TaskAccess(String),
    Denied,
    Missing,
}

#[derive(Debug, thiserror::Error)]
#[error("Could not launch the selected check")]
pub(crate) struct CheckLaunchError(pub String);

#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
pub(crate) struct CheckWorkspaceRetired {
    reason: String,
    reservation: String,
}

impl CheckWorkspaceRetired {
    pub(crate) fn matches_trip_refusal(
        &self,
        db: &rusqlite::Transaction<'_>,
        bundles: &BundleSet,
        attempt: &str,
        candidate: &str,
        check: &str,
        run: &str,
        expected: &CheckObservation,
    ) -> Result<bool> {
        if crate::workflow::attempt_family(db, attempt)? != crate::domain::WorkflowFamily::Trip
            || crate::workflow::attempt_checkout_problem(db, attempt)?.as_ref()
                != Some(&self.reason)
            || !check_attempt_clear(db, attempt)?
            || !expected.same_obligation(&CheckObservation::read(db, bundles, attempt, true)?)
        {
            return Ok(false);
        }
        // trip_blocker requires terminal refusal and unspawned evidence for this revision.
        if !matches!(
            trip_blocker(db, attempt, candidate, None)?,
            Some((id, status, current)) if id == check && status == "not_started" && current == run
        ) {
            return Ok(false);
        }
        Ok(db.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM check_runs c
             WHERE c.id=?1 AND c.attempt_id=?2 AND c.check_id=?3 AND c.suite_name=c.check_id
               AND c.status='launch_failed' AND c.launch_error=?4 AND {MARKER_BINDING}=?5
               AND json_extract(c.evidence_json,'$.error')=c.launch_error
               AND json_extract(c.evidence_json,'$.ownership')='reserved')"
            ),
            params![run, attempt, check, self.reason, self.reservation],
            |row| row.get(0),
        )?)
    }
}

pub(crate) struct SingleAgentCheckRun {
    pub id: String,
    pub status: String,
    pub passed: Option<bool>,
}

impl SingleAgentCheckRun {
    pub fn uncertain(&self) -> bool {
        matches!(
            self.status.as_str(),
            "launch_ambiguous" | "recovery_required"
        )
    }

    pub fn pending(&self) -> bool {
        matches!(self.status.as_str(), "launch_reserved" | "running")
    }
}
// End and superseded retries can prove quiescence but grant no new authority.
pub(crate) const TERMINAL_REFUSAL: &str = "
    c.status IN ('precondition_failed','launch_failed')
    AND c.launch_state='proven_nondelivery' AND c.finished_at IS NOT NULL
    AND NOT EXISTS(SELECT 1 FROM task_end_attempts e WHERE e.attempt_id=c.attempt_id)";
// Reservations and decisions are inserted serially. Use insertion order
// within each table, since the wall clock can move backwards between writes.
pub(crate) fn single_agent_check_run(
    db: &rusqlite::Connection,
    attempt: &str,
    check: &str,
    identity: &SingleAgentCheckIdentity,
) -> Result<Option<SingleAgentCheckRun>> {
    Ok(db
        .query_row(
            &format!(
                "SELECT c.id,c.status,c.exit_code,c.freshness_state,c.selected_check_revision,
                    ({TERMINAL_REFUSAL}) AND ({}),
                    ({FINISHED_CHECK}),c.inputs_hash IS NOT NULL
             FROM check_runs c WHERE c.attempt_id=?1 AND c.candidate_hash=?2 AND c.check_id=?3
             ORDER BY c.rowid DESC LIMIT 1",
                crate::recovery::CHECK_UNSPAWNED
            ),
            params![attempt, identity.candidate_hash, check],
            |r| {
                let raw: String = r.get(1)?;
                let (status, passed) = match raw.as_str() {
                    "launch_reserved" | "running" | "launch_ambiguous" => (raw, None),
                    "finished" if r.get::<_, bool>(6)? => {
                        // A new selection needs its own result. Never look past
                        // this run for an older pass or refusal.
                        if r.get::<_, Option<i64>>(4)? != Some(identity.selected_revision) {
                            return Ok(None);
                        }
                        let passed = r.get::<_, Option<i64>>(2)? == Some(0)
                            && r.get::<_, String>(3)? == "current";
                        // The process settled, but completion needs a receipt
                        // for the inputs even when the selected list was empty.
                        if passed && !r.get::<_, bool>(7)? {
                            ("unavailable".into(), None)
                        } else {
                            (raw, Some(passed))
                        }
                    }
                    _ if r.get::<_, bool>(5)? => ("not_started".into(), None),
                    _ => ("recovery_required".into(), None),
                };
                Ok(Some(SingleAgentCheckRun {
                    id: r.get(0)?,
                    status,
                    passed,
                }))
            },
        )
        .optional()?
        .flatten())
}

// Bind a retry sheet to the refusal or failed run the person reviewed and
// the latest decision for it. Keep the original command and candidate scope
// on the stored authorization and acceptance receipt.
pub(crate) fn single_agent_decision_scope(
    db: &rusqlite::Connection,
    attempt: &str,
    check: &str,
    identity: &SingleAgentCheckIdentity,
    latest: Option<&SingleAgentCheckRun>,
) -> Result<String> {
    let retry = latest.filter(|run| run.status == "not_started" || run.passed == Some(false));
    let scope = if let Some(run) = retry {
        let decision = latest_check_decision(db, attempt, check, identity)?.map(|row| row.id);
        crate::store::json_hash(&(&run.status, &identity.scope_hash, &run.id, decision))?
    } else {
        identity.scope_hash.clone()
    };
    match task_access::withdrawal_binding(db, attempt)? {
        Some(withdrawal) => crate::store::json_hash(&(scope, withdrawal)),
        None => Ok(scope),
    }
}

pub(crate) struct CheckDecision {
    pub id: String,
    decision: String,
    lifetime: String,
    consumed: bool,
}

pub(crate) fn latest_check_decision(
    db: &rusqlite::Connection,
    attempt: &str,
    check: &str,
    identity: &SingleAgentCheckIdentity,
) -> Result<Option<CheckDecision>> {
    Ok(db
        .query_row(
            "SELECT id,decision,lifetime,consumed_at IS NOT NULL FROM workflow_check_authorizations
         WHERE attempt_id=?1 AND check_id=?2 AND selected_revision=?3
           AND exact_command_hash=?4 AND scope_hash=?5
         ORDER BY rowid DESC LIMIT 1",
            params![
                attempt,
                check,
                identity.selected_revision,
                identity.command_hash,
                identity.scope_hash
            ],
            |row| {
                Ok(CheckDecision {
                    id: row.get(0)?,
                    decision: row.get(1)?,
                    lifetime: row.get(2)?,
                    consumed: row.get(3)?,
                })
            },
        )
        .optional()?)
}

pub(crate) fn single_agent_check_clear(
    db: &rusqlite::Connection,
    attempt: &str,
    own_run: Option<&str>,
) -> Result<bool> {
    if crate::workflow::end::blocks_attempt(db, attempt)? {
        return Ok(false);
    }
    Ok(db.query_row(&format!(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
           JOIN workflow_result_bindings b ON b.attempt_id=a.id AND b.candidate_hash=a.candidate_hash
           JOIN snapshots s ON s.id=b.snapshot_id AND s.attempt_id=a.id AND s.complete=1
             AND s.manifest_hash=b.candidate_hash AND s.kind='candidate'
           WHERE a.id=?1 AND a.phase='awaiting_checks' AND b.state='awaiting_checks'
             AND t.archived_at IS NULL AND t.lifecycle IN ('in_progress','awaiting_review')
             AND ((a.status='running' AND t.attention='none')
               OR (a.status='needs_input' AND t.attention='needs_input'))
             AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
             AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id AND
                (state IN ('requested','draining') OR (kind IN ('cancel','pause_now','manager_stop','manager_change')
                 AND state NOT IN ('rejected','finished','cancelled','superseded'))))
             AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required')
             AND NOT EXISTS(SELECT 1 FROM check_runs c WHERE c.attempt_id=a.id AND c.id IS NOT ?2 AND (
               c.status IN ('launch_reserved','running','launch_ambiguous','recovery_required',
                       'reconciled_interrupted','reconciled_cancelled')
               OR c.launch_state IN ('spawning','capture_failed','cleanup_unknown')
               OR (c.status='finished' AND NOT ({FINISHED_CHECK}))
               OR (c.status='finished' AND c.exit_code=0 AND c.freshness_state='current'
                 AND c.inputs_hash IS NULL AND c.candidate_hash=b.candidate_hash
                 AND c.selected_check_revision=b.selected_check_revision
                 AND EXISTS(SELECT 1 FROM workflow_check_selections sel WHERE sel.attempt_id=a.id
                   AND sel.revision=b.selected_check_revision AND sel.check_id=c.check_id)
                 AND NOT EXISTS(SELECT 1 FROM check_runs newer WHERE newer.attempt_id=a.id
                   AND newer.candidate_hash=b.candidate_hash AND newer.check_id=c.check_id
                   AND newer.rowid>c.rowid))
               OR COALESCE(json_extract(c.evidence_json,'$.capture_incomplete'),0)!=0
               OR (c.status IN ('precondition_failed','launch_failed') AND NOT (({TERMINAL_REFUSAL}) AND ({}))))))",
        crate::recovery::CHECK_UNSPAWNED
    ), params![attempt, own_run], |r| r.get(0))?)
}

pub(crate) fn require_local_check(
    executable: Option<&str>,
    arguments: Option<&str>,
    shell: Option<&str>,
) -> Result<()> {
    let arguments: Vec<String> = serde_json::from_str(arguments.unwrap_or("[]"))?;
    crate::permissions::validate_check_command(executable, &arguments, shell)
}

impl SingleAgentCheckIdentity {
    pub(crate) fn require_local(&self) -> Result<()> {
        require_local_check(
            self.executable.as_deref(),
            self.arguments.as_deref(),
            self.shell.as_deref(),
        )
    }
}

/// The latest human decision for this exact check identity. A later denial
/// replaces an earlier authorization; a consumed one-time authorization no
/// longer authorizes another run.
pub(crate) fn single_agent_check_authorization(
    connection: &rusqlite::Connection,
    bundles: &BundleSet,
    attempt: &str,
    check_id: &str,
    identity: &SingleAgentCheckIdentity,
) -> Result<SingleAgentCheckAuthorization> {
    single_agent_authorization(connection, bundles, attempt, check_id, identity, true)
}

// The writer only validates an exact human decision. Grant inspection follows
// the live repository and must stay on the independent preparation reader.
fn single_agent_authorization(
    connection: &rusqlite::Connection,
    bundles: &BundleSet,
    attempt: &str,
    check_id: &str,
    identity: &SingleAgentCheckIdentity,
    inspect_grant: bool,
) -> Result<SingleAgentCheckAuthorization> {
    if identity.require_local().is_err() {
        return Ok(SingleAgentCheckAuthorization::Denied);
    }
    let run = single_agent_check_run(connection, attempt, check_id, identity)?;
    if run
        .as_ref()
        .is_some_and(|run| run.uncertain() || run.status == "unavailable")
    {
        return Ok(SingleAgentCheckAuthorization::Missing);
    }
    let latest = latest_check_decision(connection, attempt, check_id, identity)?;
    let Some(grant) = latest else {
        // Task permission is never a substitute for a decision about a retry.
        if !inspect_grant
            || run
                .as_ref()
                .is_some_and(|run| run.status == "not_started" || run.passed == Some(false))
        {
            return Ok(SingleAgentCheckAuthorization::Missing);
        }
        return Ok(CheckAccess::inspect(connection, bundles, attempt)?
            .grant(true, check_id)
            .map_or(SingleAgentCheckAuthorization::Missing, |id| {
                SingleAgentCheckAuthorization::TaskAccess(id.to_owned())
            }));
    };
    if grant.decision == "denied" {
        return Ok(SingleAgentCheckAuthorization::Denied);
    }
    let refused = run.as_ref().is_some_and(|run| run.status == "not_started");
    let usable = match grant.lifetime.as_str() {
        "once" => !grant.consumed,
        "run" => !refused,
        _ => false,
    };
    if grant.decision != "authorized" || !usable {
        return Ok(SingleAgentCheckAuthorization::Missing);
    }
    if !task_access::exact_decision_current(connection, attempt, &grant.id)? {
        return Ok(SingleAgentCheckAuthorization::Missing);
    }
    // The decision and its human audit commit together. A clock comparison
    // cannot establish which refusal or failure the person reviewed.
    if let Some(run) = run.filter(|run| refused || run.passed == Some(false)) {
        let field = if refused {
            "$.detail.refused_run_id"
        } else {
            "$.detail.failed_run_id"
        };
        let reviewed: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM audit_events
             WHERE entity_kind='check_authorization' AND entity_id=?1
               AND actor_kind='human' AND event_code='workflow.command.applied'
               AND json_extract(detail_json,'$.state')='authorized'
               AND json_extract(detail_json,'$.detail.attempt_id')=?2
               AND json_extract(detail_json,'$.detail.check_id')=?3
               AND json_extract(detail_json,?4)=?5)",
            params![grant.id, attempt, check_id, field, run.id],
            |row| row.get(0),
        )?;
        if !reviewed {
            return Ok(SingleAgentCheckAuthorization::Missing);
        }
    }
    Ok(SingleAgentCheckAuthorization::Authorized(grant.id))
}

#[derive(Clone)]
pub struct CheckService {
    store: Store,
    supervisor: Supervisor,
    root: PathBuf,
    pending_children: Arc<Mutex<Vec<Child>>>,
    pending_captures: Arc<Mutex<VecDeque<PendingCapture>>>,
}

struct PendingCapture {
    check_id: String,
    stdout: Option<PipeCapture<ChildStdout>>,
    stderr: Option<PipeCapture<ChildStderr>>,
    completion_error: Option<String>,
    unpersisted_processes: Vec<ProcessInfo>,
}
#[derive(Clone, Debug)]
struct ProcessInfo {
    pid: u32,
    ppid: u32,
    pgid: i32,
    start: String,
}
#[derive(Debug, thiserror::Error)]
#[error("persist check process observations")]
struct CheckObservationWriteFailed {
    #[source]
    source: anyhow::Error,
    processes: Vec<ProcessInfo>,
}

struct Captured {
    text: String,
    truncated: bool,
}

enum BrowserCheckRun {
    Started(serde_json::Value),
    Existing(serde_json::Value),
}

#[derive(Clone, Copy)]
struct CheckLaunchReceipt<'a> {
    rerun: Option<(&'a str, i64)>,
    launch: BrowserLaunchReceipt<'a>,
    attempt_id: &'a str,
    expected_candidate_hash: Option<&'a str>,
}

impl CheckLaunchReceipt<'_> {
    fn record_refusal(self, store: &Store, candidate: &str, run: &str) -> Result<bool> {
        let receipt = self.launch;
        let mut connection = store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(pending) = browser_launch_receipt_in(
            &tx,
            receipt.operation_id,
            receipt.operation_kind,
            receipt.input_hash,
        )?
        else {
            return Ok(false);
        };
        if pending["state"] != "reserved"
            || pending["entity_id"] != receipt.entity_id
            || pending["input_hash"] != receipt.input_hash
        {
            return Ok(false);
        }
        // Only the caller that observed the refusal can settle the exact
        // launch. A reserved receipt found during replay proves nothing.
        let proof = tx.query_row(
            &format!("SELECT c.launch_error,e.detail_json,o.request_hash
             FROM check_runs c JOIN audit_events e ON e.operation_id=?1
             JOIN operation_receipts o ON o.operation_id=e.operation_id
              AND o.actor_key='human_control' AND o.operation_kind='check_run'
             WHERE c.id=?2 AND c.attempt_id=?3 AND c.check_id=?4 AND c.candidate_hash=?5
               AND e.event_code='browser.launch.reserved' AND e.entity_id=c.check_id
               AND json_extract(e.detail_json,'$.operation_kind')='check_run'
               AND json_extract(e.detail_json,'$.input_hash')=?6
               AND json_extract(e.detail_json,'$.authority.check_run_id')=c.id
               AND json_extract(e.detail_json,'$.authority.attempt_id')=c.attempt_id
               AND json_extract(e.detail_json,'$.authority.check_id')=c.check_id
               AND json_extract(e.detail_json,'$.authority.candidate_hash')=c.candidate_hash
               AND json_extract(e.detail_json,'$.authority.selected_revision')=c.selected_check_revision
               AND json_extract(e.detail_json,'$.authority.inputs_hash')=c.inputs_hash
               AND c.launch_error=json_extract(c.evidence_json,'$.error')
               AND ({TERMINAL_REFUSAL}) AND ({})", crate::recovery::CHECK_UNSPAWNED),
            params![receipt.operation_id, run, self.attempt_id, receipt.entity_id, candidate, receipt.input_hash],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
        ).optional()?;
        let Some((reason, detail, hash)) = proof else {
            return Ok(false);
        };
        let detail: serde_json::Value = serde_json::from_str(&detail)?;
        if crate::store::json_hash(&serde_json::json!({
            "input_hash":receipt.input_hash, "authority":detail["authority"],
        }))? != hash
        {
            return Ok(false);
        }
        if let Some((prior, revision)) = self.rerun {
            if detail["authority"]["prior_run_id"] != prior
                || detail["authority"]["selected_revision"] != revision
                || prior == run
            {
                return Ok(false);
            }
        }
        let result = serde_json::json!({
            "state":"rejected", "operation_id":receipt.operation_id, "reason":reason,
            "attempt_id":self.attempt_id, "candidate_hash":candidate, "check_id":run,
            "selected_check_id":receipt.entity_id, "proven_nondelivery":true,
            "prior_run_id":self.rerun.map(|r| r.0), "selected_revision":self.rerun.map(|r| r.1),
        });
        let saved = tx.execute(
            "UPDATE operation_receipts SET result_json=?1 WHERE operation_id=?2
             AND actor_key='human_control' AND operation_kind='check_run' AND request_hash=?3",
            params![result.to_string(), receipt.operation_id, hash],
        )?;
        tx.commit()?;
        Ok(saved == 1)
    }

    fn finalize_started(
        self,
        store: &Store,
        result: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let result = self.bind_success(store, result)?;
        store.finalize_browser_launch_receipt(
            self.launch.operation_id,
            self.launch.operation_kind,
            self.launch.input_hash,
            Some(result.clone()),
            None,
        )?;
        Ok(result)
    }

    fn bind_success(
        self,
        store: &Store,
        mut result: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let Some(candidate) = self.expected_candidate_hash else {
            return Ok(result);
        };
        let run_id = result["check_id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| anyhow!("The check receipt has no run ID"))?;
        let receipt = self.launch;
        // Older native results lack operation and selection IDs. The reservation binds both.
        let bound: bool = store.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM audit_events
             WHERE operation_id=?1 AND event_code='browser.launch.reserved'
               AND json_extract(detail_json,'$.operation_kind')='check_run'
               AND json_extract(detail_json,'$.input_hash')=?2
               AND json_extract(detail_json,'$.authority.check_run_id')=?3
               AND json_extract(detail_json,'$.authority.check_id')=?4
               AND json_extract(detail_json,'$.authority.attempt_id')=?5
               AND json_extract(detail_json,'$.authority.candidate_hash')=?6
               AND (?7 IS NULL OR (json_extract(detail_json,'$.authority.prior_run_id')=?7
                 AND json_extract(detail_json,'$.authority.selected_revision')=?8 AND ?7!=?3)))",
            params![
                receipt.operation_id,
                receipt.input_hash,
                run_id,
                receipt.entity_id,
                self.attempt_id,
                candidate,
                self.rerun.map(|r| r.0),
                self.rerun.map(|r| r.1),
            ],
            |row| row.get(0),
        )?;
        if !bound
            || result["attempt_id"] != self.attempt_id
            || result["candidate_hash"] != candidate
            || result
                .get("operation_id")
                .is_some_and(|id| id.as_str() != Some(receipt.operation_id))
            || result
                .get("selected_check_id")
                .is_some_and(|id| id.as_str() != Some(receipt.entity_id))
        {
            bail!("The check result does not match its reservation")
        }
        result["operation_id"] = receipt.operation_id.into();
        result["selected_check_id"] = receipt.entity_id.into();
        if let Some((prior, revision)) = self.rerun {
            if result.get("prior_run_id").is_some_and(|id| id != prior)
                || result
                    .get("selected_revision")
                    .is_some_and(|rev| rev != revision)
            {
                bail!("The check result does not match the reviewed run")
            }
            result["prior_run_id"] = prior.into();
            result["selected_revision"] = revision.into();
        }
        Ok(result)
    }

    fn require_candidate(self, connection: &rusqlite::Connection, attempt: &str) -> Result<()> {
        if let Some(expected) = self.expected_candidate_hash {
            let current: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND candidate_hash=?2)",
                params![attempt, expected],
                |row| row.get(0),
            )?;
            if !current {
                bail!("The check candidate changed. Refresh and review the candidate again.")
            }
        }
        Ok(())
    }
}

// Bind the expensive content read to the names the child will use. Recheck
// the metadata of each distinct component at the marker and again at handoff.
// This catches both replacement and in-place edits during lock acquisition
// without hashing files or running Git under the writer.
#[derive(Clone, PartialEq)]
struct CheckPath {
    device: u64,
    inode: u64,
    mode: u32,
    owner: u32,
    links: u64,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl CheckPath {
    fn read(path: &Path, directory: bool) -> Result<Self> {
        let m = std::fs::symlink_metadata(path)
            .context("Cannot confirm the selected check input or working directory")?;
        if (directory && !m.is_dir()) || (!directory && !m.is_file()) {
            bail!("Check input or working directory changed before launch")
        }
        Ok(Self::stamp(&m))
    }

    fn stamp(m: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: m.dev(),
            inode: m.ino(),
            mode: m.mode(),
            owner: m.uid(),
            links: m.nlink(),
            length: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }

    fn from_stat(m: FileStat) -> Self {
        Self {
            device: m.st_dev as u64,
            inode: m.st_ino,
            mode: u32::from(m.st_mode),
            owner: m.st_uid,
            links: u64::from(m.st_nlink),
            length: m.st_size as u64,
            modified: (m.st_mtime, m.st_mtime_nsec),
            changed: (m.st_ctime, m.st_ctime_nsec),
        }
    }

    fn at(parent: &Dir, name: &std::ffi::OsStr) -> Result<Option<Self>> {
        match fstatat(Some(parent.as_raw_fd()), name, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(stat) => Ok(Some(Self::from_stat(stat))),
            Err(nix::errno::Errno::ENOENT) => Ok(None),
            Err(error) => Err(error).context("Cannot inspect the candidate directory"),
        }
    }
}

const CHECK_DIRECTORY: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_DIRECTORY)
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_CLOEXEC)
    .union(OFlag::O_NONBLOCK);

fn candidate_directory(path: &Path) -> Result<Dir> {
    let mut dir = Dir::open("/", CHECK_DIRECTORY, Mode::empty())?;
    #[cfg(target_os = "macos")]
    if path.starts_with("/var") || path.starts_with("/tmp") || path.starts_with("/etc") {
        dir = Dir::openat(
            Some(dir.as_raw_fd()),
            "private",
            CHECK_DIRECTORY,
            Mode::empty(),
        )?;
    }
    for part in path.strip_prefix("/")?.components() {
        let std::path::Component::Normal(name) = part else {
            bail!("Invalid candidate directory")
        };
        dir = Dir::openat(Some(dir.as_raw_fd()), name, CHECK_DIRECTORY, Mode::empty())?;
    }
    Ok(dir)
}

// Git reads the last core.excludesFile, or the XDG ignore file if unset.
// Ask the same Git as snapshot_paths to expand paths and follow includes.
// Keep only file names, never arbitrary configuration values or ignore text.
fn git_ignore_sources(root: &Path) -> Result<BTreeSet<PathBuf>> {
    let home = std::env::var_os("HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|base| base.join(".config")))
        .context("Cannot locate Git's default ignore rules")?;
    let git_home = root.join(xdg).join("git");
    let mut sources = BTreeSet::from([git_home.join("config")]);
    if let Some(home) = home {
        sources.insert(root.join(home).join(".gitconfig"));
    }
    let mut git = crate::workspace::read_only_git_command(root)?;
    git.args([
        "config",
        "--includes",
        "--show-origin",
        "--null",
        "--path",
        "--get-regexp",
        r"^(core\.excludesfile|include\.path|includeif\..*\.path)$",
    ]);
    let output = crate::workspace::reservation::bounded_status(&mut git, 1024 * 1024)?;
    let mut excludes = git_home.join("ignore");
    match output.status.code() {
        Some(1) if output.stdout.is_empty() => {}
        Some(0) if output.stdout.ends_with(&[0]) => {
            let mut fields = std::str::from_utf8(&output.stdout)?.split_terminator('\0');
            while let Some(origin) = fields.next() {
                let origin = origin
                    .strip_prefix("file:")
                    .filter(|name| !name.is_empty())
                    .context("Cannot locate the source of Git ignore settings")?;
                let origin = root.join(origin);
                let (key, value) = fields
                    .next()
                    .and_then(|entry| entry.split_once('\n'))
                    .filter(|(_, value)| !value.is_empty())
                    .context("Cannot resolve Git ignore settings")?;
                if key == "core.excludesfile" {
                    excludes = root.join(value);
                } else if key == "include.path"
                    || (key.starts_with("includeif.") && key.ends_with(".path"))
                {
                    // A missing include can appear after Git has read its parent.
                    let parent = origin
                        .parent()
                        .context("Invalid Git configuration source")?;
                    sources.insert(parent.join(value));
                } else {
                    bail!("Cannot identify the Git ignore setting")
                }
                sources.insert(origin);
            }
        }
        _ => bail!("Cannot confirm Git ignore settings for this check"),
    }
    sources.insert(excludes);
    Ok(sources)
}

// Config and ignore files may be outside the worktree. Observe missing
// files too, without following a link introduced in any component.
fn ignore_source_stamp(path: &Path) -> Result<Option<CheckPath>> {
    let parent = path.parent().context("Missing Git settings folder")?;
    let name = path.file_name().context("Missing Git settings file name")?;
    let dir = match candidate_directory(parent) {
        Ok(dir) => dir,
        Err(error)
            if error.downcast_ref::<nix::errno::Errno>() == Some(&nix::errno::Errno::ENOENT) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error).context("Cannot verify the Git settings folder"),
    };
    let stamp = CheckPath::at(&dir, name)?;
    if let Some(file) = &stamp {
        let kind = file.mode & u32::from(libc::S_IFMT);
        let disabled = path == Path::new("/dev/null") && kind == u32::from(libc::S_IFCHR);
        if kind != u32::from(libc::S_IFREG) && !disabled {
            bail!("Cannot safely verify a Git ignore or configuration file")
        }
    }
    Ok(stamp)
}

// Ask Git about the directory itself. An ignored child says nothing about
// whether its parent can acquire eligible files. Tracked paths are bound
// separately even when a later ignore rule covers their parent.
fn ignored_directories(
    root: &Path,
    paths: &[PathBuf],
    deadline: Instant,
) -> Result<std::collections::HashSet<PathBuf>> {
    let mut ignored = std::collections::HashSet::new();
    for batch in paths.chunks(64) {
        if Instant::now() >= deadline {
            bail!("Candidate directory inspection timed out")
        }
        let mut git = crate::workspace::read_only_git_command(root)?;
        git.args([
            "-c",
            "core.quotePath=false",
            "check-ignore",
            "--no-index",
            "--",
        ])
        .args(batch);
        let output = crate::workspace::reservation::bounded_status(&mut git, 1024 * 1024)?;
        if !matches!(output.status.code(), Some(0 | 1)) {
            bail!("Cannot verify Git ignore rules for the candidate")
        }
        for line in std::str::from_utf8(&output.stdout)?.lines() {
            let path = Path::new(line);
            if !batch.iter().any(|item| item == path) || !ignored.insert(path.to_owned()) {
                bail!("Cannot identify an ignored candidate directory")
            }
        }
    }
    Ok(ignored)
}

// The selected command may run any script in the candidate, including a
// script absent from relevant_inputs. Bind the entire manifest before the
// content comparison. Missing leaves and directory/file transitions matter
// too. Never follow a symlink to inspect a deleted descendant.
#[derive(Default)]
struct CandidateFiles {
    names: std::collections::BTreeMap<PathBuf, Option<CheckPath>>,
    ignore_sources: std::collections::BTreeMap<PathBuf, Option<CheckPath>>,
    directories: Vec<(PathBuf, u64, u64)>,
    // Group names by parent so the final pass opens each directory only once.
    checkout: std::collections::BTreeMap<PathBuf, CandidateDirectory>,
}

struct CandidateDirectory {
    stamp: CheckPath,
    entries: std::collections::BTreeMap<std::ffi::OsString, Option<CheckPath>>,
}

impl CandidateDirectory {
    fn open(&self, path: &Path) -> Result<Dir> {
        let dir = candidate_directory(path).context("Candidate directory changed before launch")?;
        if CheckPath::from_stat(fstat(dir.as_raw_fd())?) != self.stamp {
            bail!("Frozen candidate directory changed before launch")
        }
        Ok(dir)
    }

    fn bind(&mut self, dir: &Dir, name: &std::ffi::OsStr) -> Result<Option<CheckPath>> {
        use std::collections::btree_map::Entry;
        let stamp = match self.entries.entry(name.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(CheckPath::at(dir, name)?),
        };
        Ok(stamp.clone())
    }
}

impl CandidateFiles {
    fn observe(path: &Path) -> Result<Option<CheckPath>> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(Some(CheckPath::stamp(&meta))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).context("Cannot confirm a frozen candidate path"),
        }
    }

    fn bind(&mut self, path: &Path) -> Result<Option<&CheckPath>> {
        use std::collections::btree_map::Entry;
        let stamp = match self.names.entry(path.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(Self::observe(path)?),
        };
        Ok(stamp.as_ref())
    }

    fn capture(
        db: &rusqlite::Connection,
        attempt: &str,
        root: &Path,
        manifest: &SnapshotManifest,
    ) -> Result<Self> {
        let mut files = Self::default();
        files.checkout.insert(
            root.to_owned(),
            CandidateDirectory {
                stamp: CheckPath::read(root, true)?,
                entries: Default::default(),
            },
        );
        files.bind_checkout(db, attempt, root, Some(manifest))?;
        files.bind_membership(db, attempt, root)?;
        let mut last_parent: Option<(PathBuf, Dir)> = None;
        for entry in &manifest.entries {
            let relative = Path::new(&entry.path);
            if entry.path.is_empty()
                || relative
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
            {
                bail!("Invalid frozen candidate path")
            }
            let mut path = root.to_owned();
            let mut parts = relative.components().peekable();
            while let Some(part) = parts.next() {
                let child = path.join(part);
                // The traversal already pinned eligible parent directories.
                // Only tracked exceptions need a new walk through ignored ones.
                if parts.peek().is_some() && files.checkout.contains_key(&child) {
                    path = child;
                    continue;
                }
                let parent = files
                    .checkout
                    .get_mut(&path)
                    .context("Missing candidate parent")?;
                if last_parent.as_ref().is_none_or(|(name, _)| name != &path) {
                    last_parent = Some((path.clone(), parent.open(&path)?));
                }
                let (_, directory) = last_parent
                    .as_ref()
                    .context("Missing candidate directory")?;
                let stamp = parent.bind(directory, part.as_os_str())?;
                path = child;
                let kind = stamp.as_ref().map(|m| m.mode & u32::from(libc::S_IFMT));
                if parts.peek().is_some() {
                    if kind != Some(u32::from(libc::S_IFDIR)) {
                        if entry.deleted {
                            break;
                        }
                        bail!("Frozen candidate directory changed before launch")
                    }
                    files
                        .checkout
                        .entry(path.clone())
                        .or_insert(CandidateDirectory {
                            stamp: stamp.context("Missing candidate folder")?,
                            entries: Default::default(),
                        });
                } else if !entry.deleted {
                    let leaf = stamp.context("Frozen candidate disappeared before launch")?;
                    let matches = match entry.kind.as_str() {
                        "file" => {
                            kind == Some(u32::from(libc::S_IFREG)) && leaf.length == entry.bytes
                        }
                        "symlink" => kind == Some(u32::from(libc::S_IFLNK)),
                        _ => false,
                    };
                    if leaf.mode != entry.mode || !matches {
                        bail!("Frozen candidate entry changed before launch")
                    }
                }
            }
        }
        files.verify()?;
        Ok(files)
    }

    fn bind_membership(
        &mut self,
        db: &rusqlite::Connection,
        attempt: &str,
        root: &Path,
    ) -> Result<()> {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let deadline = Instant::now() + Duration::from_secs(30);
        let private = crate::workspace::setup::exclusions(db, attempt)?;
        let mut level = vec![PathBuf::new()];
        let mut seen = 0;
        while !level.is_empty() {
            let mut next = Vec::new();
            for relative in level {
                let path = root.join(&relative);
                let parent = self
                    .checkout
                    .get_mut(&path)
                    .context("Missing candidate directory")?;
                let mut dir = parent.open(&path)?;
                parent.bind(&dir, OsStr::new(".gitignore"))?;
                let fd = dir.as_raw_fd();
                for entry in dir.iter() {
                    seen += 1;
                    if seen > 250_000 || Instant::now() >= deadline {
                        bail!("Could not inspect the candidate directory within the check limit")
                    }
                    let entry = entry?;
                    let name = entry.file_name();
                    if matches!(name.to_bytes(), b"." | b".." | b".git") {
                        continue;
                    }
                    let stat = fstatat(Some(fd), name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
                    if stat.st_mode & libc::S_IFMT != libc::S_IFDIR {
                        continue;
                    }
                    let child = relative.join(OsStr::from_bytes(name.to_bytes()));
                    let text = child
                        .to_str()
                        .context("Cannot identify a candidate directory")?;
                    if text.starts_with(':')
                        || private
                            .paths
                            .iter()
                            .any(|item| item.eq_ignore_ascii_case(text))
                        || text.contains(['\n', '\r', '\t', '"', '\\'])
                    {
                        bail!("Cannot safely verify a candidate directory")
                    }
                    private.check(text.as_bytes())?;
                    self.checkout.insert(
                        root.join(&child),
                        CandidateDirectory {
                            stamp: CheckPath::from_stat(stat),
                            entries: Default::default(),
                        },
                    );
                    next.push(child);
                }
            }
            let ignored = ignored_directories(root, &next, deadline)?;
            for child in &ignored {
                self.checkout.remove(&root.join(child));
            }
            next.retain(|path| !ignored.contains(path));
            if Instant::now() >= deadline {
                bail!("Candidate directory inspection timed out")
            }
            level = next;
        }
        Ok(())
    }

    fn bind_checkout(
        &mut self,
        db: &rusqlite::Connection,
        attempt: &str,
        root: &Path,
        manifest: Option<&SnapshotManifest>,
    ) -> Result<()> {
        let pointer = root.join(".git");
        self.bind(&pointer)?
            .context("Missing checkout registration")?;
        let repo = crate::workspace::inspect_for_registration(root)?;
        if repo.root != root
            || manifest.is_some_and(|m| {
                repo.identity != m.repository_identity || repo.head != m.candidate_head
            })
        {
            bail!("Candidate checkout changed before launch")
        }
        let common = &repo.common_directory;
        let admin = if pointer == *common {
            pointer
        } else {
            let admin = crate::workspace::linked_admin(root, common)?;
            self.bind(&admin)?
                .context("Missing checkout administration")?;
            for name in [
                "commondir",
                "gitdir",
                "agentpane-owner",
                "agentpane-attached",
                "agentpane-transfer",
            ] {
                self.bind(&admin.join(name))?;
            }
            admin
        };
        for name in [
            "HEAD",
            "HEAD.lock",
            "index",
            "index.lock",
            "agentpane-review",
        ] {
            self.bind(&admin.join(name))?;
        }
        for name in ["packed-refs", "packed-refs.lock"] {
            self.bind(&common.join(name))?;
        }
        self.bind_ignore_sources(root, common, &admin)?;
        if let Some(branch) = &repo.branch {
            if Path::new(branch)
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
            {
                bail!("Cannot confirm the candidate branch")
            }
            for base in ["refs/heads", "logs/refs/heads"] {
                let reference = common.join(base).join(branch);
                self.bind(&reference)?;
                let mut lock = reference.into_os_string();
                lock.push(".lock");
                self.bind(Path::new(&lock))?;
            }
        }
        if crate::workspace::branch::managed(db, attempt)? {
            self.bind_ownership(db, attempt, root, common)?;
            for name in ["config.worktree", "info/attributes", "info/grafts", "hooks"] {
                self.bind(&common.join(name))?;
            }
            let hooks = common.join("hooks");
            if hooks.try_exists()? {
                for (index, entry) in std::fs::read_dir(hooks)?.enumerate() {
                    if index >= 96 {
                        bail!("Too many Git hooks to verify.")
                    }
                    self.bind(&entry?.path())?;
                }
            }
            let freeze: Option<String> = db.query_row(
                "SELECT freeze_id FROM local_review_rounds WHERE attempt_id=?1 ORDER BY rowid DESC LIMIT 1",
                [attempt], |r| r.get(0),
            ).optional()?;
            if let Some(id) = freeze {
                let dir = admin.join(format!("agentpane-review-{}", uuid::Uuid::parse_str(&id)?));
                self.bind(&dir)?;
                self.bind(&dir.join("record"))?;
            }
            crate::delivery::round::check_marker(db, attempt, &admin)?;
            if !crate::workspace::index_matches_base(root, &repo.head)? {
                bail!("The managed checkout index changed before launch")
            }
        }
        Ok(())
    }

    fn bind_ignore_sources(&mut self, root: &Path, common: &Path, admin: &Path) -> Result<()> {
        let mut paths = BTreeSet::from([
            common.join("config"),
            common.join("info/exclude"),
            admin.join("config.worktree"),
        ]);
        let mut git = crate::workspace::read_only_git_command(root)?;
        git.args(["var", "GIT_CONFIG_SYSTEM"]);
        let output = crate::workspace::reservation::bounded_status(&mut git, 16 * 1024)?;
        if output.status.success() {
            let system = std::str::from_utf8(&output.stdout)?
                .strip_suffix('\n')
                .filter(|s| s.starts_with('/') && !s.contains('\n'))
                .context("Cannot locate the system Git settings")?;
            paths.insert(PathBuf::from(system));
        } else if matches!(output.status.code(), Some(1 | 129)) && output.stdout.is_empty() {
            // Older Apple Git predates GIT_CONFIG_SYSTEM. Cover both
            // conventional system locations, even if neither exists yet.
            let mut git = crate::workspace::read_only_git_command(root)?;
            git.arg("--exec-path");
            let exec = crate::workspace::reservation::bounded_status(&mut git, 16 * 1024)?;
            let directory = std::str::from_utf8(&exec.stdout)?
                .strip_suffix('\n')
                .filter(|s| exec.status.success() && s.starts_with('/') && !s.contains('\n'))
                .context("Cannot locate the Git installation")?;
            let directory = Path::new(directory);
            let prefix = directory
                .ancestors()
                .nth(2)
                .filter(|_| {
                    directory.ends_with("libexec/git-core") || directory.ends_with("lib/git-core")
                })
                .context("Cannot confirm the system Git settings location")?;
            paths.insert(prefix.join("etc/gitconfig"));
            paths.insert(PathBuf::from("/etc/gitconfig"));
        } else {
            bail!("Cannot confirm the system Git settings for this check")
        }
        let sources = git_ignore_sources(root)?;
        for path in paths.union(&sources) {
            self.ignore_sources
                .insert(path.clone(), ignore_source_stamp(path)?);
        }
        if sources != git_ignore_sources(root)? {
            bail!("Git ignore settings changed during preparation")
        }
        Ok(())
    }

    fn bind_ownership(
        &mut self,
        db: &rusqlite::Connection,
        attempt: &str,
        root: &Path,
        common: &Path,
    ) -> Result<()> {
        // Match the directory identities in delivery::generation and the
        // project registration without depending on unrelated sibling writes.
        let source: String = db.query_row(
            "SELECT p.repository_path FROM projects p JOIN tasks t ON t.project_id=p.id
             JOIN attempts a ON a.task_id=t.id WHERE a.id=?1",
            [attempt],
            |r| r.get(0),
        )?;
        let database = Path::new(db.path().context("Missing workspace database")?);
        for path in [database, root, common] {
            let parent = path.parent().context("Missing checkout parent")?;
            self.bind_directory(parent)?;
            if path != common {
                self.bind_directory(parent.parent().context("Missing checkout ancestor")?)?;
            }
        }
        self.bind_directory(common)?;
        self.bind_directory(Path::new(&source))?;
        let source_pointer = Path::new(&source).join(".git");
        if source_pointer != common {
            self.bind(&source_pointer)?
                .context("Missing project registration")?;
        }

        // An existing sibling can claim the branch with an in-place HEAD
        // change. Capture the list and its ownership inputs before the live
        // branch check. Do no enumeration in the marker transaction.
        self.bind(&common.join("HEAD"))?;
        let registrations = common.join("worktrees");
        self.bind(&registrations)?
            .context("Missing worktree registrations")?;
        for entry in std::fs::read_dir(registrations)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                bail!("Cannot verify a worktree registration")
            }
            self.bind_directory(&entry.path())?;
            for name in ["HEAD", "gitdir"] {
                self.bind(&entry.path().join(name))?
                    .context("Incomplete worktree registration")?;
            }
        }
        Ok(())
    }

    fn bind_directory(&mut self, path: &Path) -> Result<()> {
        let stamp = CheckPath::read(path, true)?;
        self.directories
            .push((path.to_owned(), stamp.device, stamp.inode));
        Ok(())
    }

    fn verify(&self) -> Result<()> {
        // Only compare known names here. Bound the lock-held metadata pass
        // independently of the earlier Git enumeration and byte comparison.
        let start = Instant::now();
        for (path, directory) in &self.checkout {
            let dir = directory.open(path)?;
            for (name, expected) in &directory.entries {
                if CheckPath::at(&dir, name)? != *expected {
                    bail!("Frozen candidate or checkout changed before launch")
                }
                if start.elapsed() > Duration::from_millis(200) {
                    bail!("Could not confirm the frozen candidate in time. Review and retry the check.")
                }
            }
            if start.elapsed() > Duration::from_millis(200) {
                bail!("Could not confirm the frozen candidate in time. Review and retry the check.")
            }
        }
        for (path, device, inode) in &self.directories {
            let now = CheckPath::read(path, true)?;
            if (now.device, now.inode) != (*device, *inode) {
                bail!("Checkout identity changed before launch")
            }
            if start.elapsed() > Duration::from_millis(200) {
                bail!("Could not confirm the frozen candidate in time. Review and retry the check.")
            }
        }
        for (path, expected) in &self.names {
            if Self::observe(path)? != *expected {
                bail!("Frozen candidate or checkout changed before launch")
            }
            if start.elapsed() > Duration::from_millis(200) {
                bail!("Could not confirm the frozen candidate in time. Review and retry the check.")
            }
        }
        for (path, expected) in &self.ignore_sources {
            if ignore_source_stamp(path)? != *expected {
                bail!("Git ignore settings changed before launch")
            }
            if start.elapsed() > Duration::from_millis(200) {
                bail!("Could not confirm the frozen candidate in time. Review and retry the check.")
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct CheckPaths(std::collections::BTreeMap<PathBuf, (bool, CheckPath)>);

impl CheckPaths {
    fn capture(
        db: &rusqlite::Connection,
        attempt: &str,
        trip: bool,
        selection: Option<&SingleAgentCheckIdentity>,
    ) -> Result<Self> {
        // Use the same read snapshot as inspect(). Capture these stamps
        // first so a replacement cannot inherit the previous file's hash.
        let (policy, inventory, commands, workspace): (String, Option<String>, Option<i64>, String) = db.query_row(
            "SELECT w.policy_json,s.inventory_json,json_array_length(q.review_json,'$.commands'),w.path
             FROM workspaces w JOIN attempts a ON a.id=w.attempt_id
             LEFT JOIN task_workspace_plans q ON q.task_id=a.task_id
             LEFT JOIN workspace_setup_runs s ON s.workspace_id=w.id AND s.state='ready'
             WHERE w.attempt_id=?1 AND w.state='ready'",
            [attempt],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let mut inputs: Vec<String> = selection
            .map(|s| serde_json::from_str(&s.relevant_inputs))
            .transpose()?
            .unwrap_or_default();
        if trip {
            let policy: serde_json::Value = serde_json::from_str(&policy)?;
            let files = policy["files"]
                .as_object()
                .context("Missing verified check policy")?;
            inputs.extend(files.keys().cloned());
        }
        if let Some(raw) = inventory {
            let inventory: serde_json::Value = serde_json::from_str(&raw)?;
            let files = inventory["files"]
                .as_array()
                .context("Missing private setup inventory")?;
            for file in files {
                let path = file["path"]
                    .as_str()
                    .context("Missing private setup path")?;
                inputs.push(path.to_owned());
            }
            if !files.is_empty() {
                inputs.push(".gitignore".into());
            }
            if commands.context("Missing workspace setup review")? > 0 {
                inputs.push("setup.sh".into());
            }
        }
        let root = Path::new(&workspace);
        let mut paths = Self::default();
        paths
            .0
            .insert(root.to_owned(), (true, CheckPath::read(root, true)?));
        for (relative, directory) in selection
            .into_iter()
            .map(|s| (&s.cwd, true))
            .chain(inputs.iter().map(|input| (input, false)))
        {
            if escapes_root(Path::new(relative)) {
                bail!("Check input or working directory escapes the workspace")
            }
            let mut path = root.to_owned();
            let mut parts = Path::new(relative).components().peekable();
            while let Some(part) = parts.next() {
                if part == std::path::Component::CurDir {
                    continue;
                }
                path.push(part.as_os_str());
                let is_dir = directory || parts.peek().is_some();
                if let Some((prior_dir, _)) = paths.0.get(&path) {
                    if *prior_dir != is_dir {
                        bail!("Check inputs conflict with a workspace directory")
                    }
                } else {
                    paths
                        .0
                        .insert(path.clone(), (is_dir, CheckPath::read(&path, is_dir)?));
                }
            }
        }
        Ok(paths)
    }

    fn verify(&self) -> Result<()> {
        let start = Instant::now();
        for (path, (directory, expected)) in &self.0 {
            if CheckPath::read(path, *directory)? != *expected
                || start.elapsed() > Duration::from_millis(200)
            {
                bail!("Check input or working directory changed before launch")
            }
        }
        Ok(())
    }
}

// Compare only evidence for this attempt. Other projects may commit while the
// read transaction verifies Git, private setup inputs and the worktree policy.
#[derive(Clone, PartialEq)]
struct CheckWorkspace {
    records: String,
    setup: Option<String>,
    access: Option<String>,
    trip: bool,
}

impl CheckWorkspace {
    fn binding(
        db: &rusqlite::Connection,
        bundles: &BundleSet,
        attempt: &str,
        trip: bool,
    ) -> Result<Self> {
        let records = db.query_row(
            "SELECT json_array(a.id,a.task_id,a.parent_attempt_id,a.status,a.phase,a.base_revision,
                    a.candidate_hash,a.selected_checks_revision,a.configuration_revision,a.configuration_hash,
                    a.plan_hash,a.scope_hash,a.workflow_hash,a.structured_plan_id,a.final_repair_round,
                    p.id,p.repository_identity,p.repository_path,p.base_revision,p.internal_purpose,
                    registered.version,registered.branch,registered.checkout_json,starting.selected_tip,
                    w.id,w.state,w.path,w.repository_identity,w.base_revision,w.worktree_head,w.policy_json,
                    (SELECT json_array(s.id,s.attempt_id,s.workspace_id,s.kind,s.complete,s.manifest_hash,
                        s.workspace_hash,s.snapshot_base,s.original_base,s.candidate_head,origin.task_id)
                     FROM snapshots s JOIN attempts origin ON origin.id=s.attempt_id
                     WHERE s.id=json_extract(w.policy_json,'$.baseline_snapshot_id')),
                    o.task_id,o.workspace_id,o.parent,o.branch,o.generation,o.head,o.state,
                    ps.active_config_revision_id,ps.setup_operation_id,ps.manifest_hash,ps.readiness,
                    ps.workflow_id,ps.package_version,ps.upstream_source_hash,ps.overlay_hash,
                    (SELECT json_group_array(json_array(id,state,repository_identity,separate_workspace)
                        ORDER BY id) FROM claims WHERE attempt_id=a.id),
                    (SELECT json_array(r.freeze_id,r.proof,r.snapshot_id,r.candidate_hash,r.commit_oid,r.tree,
                        EXISTS(SELECT 1 FROM sealed_local_candidates c WHERE c.attempt_id=a.id
                          AND c.snapshot_id=r.snapshot_id AND c.candidate_hash=a.candidate_hash))
                     FROM local_review_rounds r WHERE r.attempt_id=a.id ORDER BY r.rowid DESC LIMIT 1),
                    (SELECT json_group_array(json_array(id,workspace_id,complete,manifest_hash,
                        workspace_hash,snapshot_base,original_base,candidate_head)
                        ORDER BY id) FROM snapshots WHERE attempt_id=a.id AND kind='candidate'
                        AND manifest_hash=a.candidate_hash))
             FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             LEFT JOIN project_starting_branches registered ON registered.project_id=p.id
             LEFT JOIN task_starting_branches starting ON starting.task_id=t.id
             LEFT JOIN workspaces w ON w.attempt_id=a.id
             LEFT JOIN task_branch_owners o ON o.attempt_id=a.id
             LEFT JOIN trip_project_state ps ON ps.project_id=p.id
             WHERE a.id=?1 AND NOT EXISTS (
                SELECT 1 FROM workspace_cleanup WHERE task_id=t.id AND intent IS NOT NULL)",
            [attempt], |row| row.get(0),
        ).context("Check workspace is unavailable or retiring")?;
        use task_access::LimitedCheck;
        let access = match task_access::LimitedAccess::saved_check(db, bundles, attempt) {
            Ok(Some(LimitedCheck::Live(access) | LimitedCheck::Held(access))) => {
                Some(access.binding().to_owned())
            }
            Ok(Some(LimitedCheck::Withdrawn(binding))) => Some(binding),
            Ok(None) => task_access::check_access_binding(db, attempt)?,
            Err(_) => None,
        };
        Ok(Self {
            records,
            setup: crate::workspace::reservation::check_binding(db, attempt)?,
            access,
            trip,
        })
    }

    fn inspect(&self, db: &rusqlite::Connection, attempt: &str) -> Result<()> {
        if self.trip {
            crate::trip::require_attempt_ready(db, attempt, None)?;
        }
        crate::workspace::setup::require_ready(db, attempt)
    }

    fn revalidate(
        &self,
        db: &rusqlite::Connection,
        bundles: &BundleSet,
        attempt: &str,
    ) -> Result<()> {
        if Self::binding(db, bundles, attempt, self.trip)? != *self {
            bail!("Check workspace, setup or candidate changed during preparation")
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("The selected check changed before reservation. Refresh to see the current decision.")]
pub(crate) struct CheckChanged;

#[derive(Debug, thiserror::Error)]
#[error("The selected check files could not be verified before reservation.")]
pub(crate) struct CheckFilesUnavailable;

#[derive(Debug, thiserror::Error)]
#[error(
    "Restore the configured executable {0} and its execute permission. The check has not started."
)]
pub(crate) struct MissingCheckExecutable(String);

fn before_reservation(error: anyhow::Error) -> anyhow::Error {
    if crate::coordinator::shared_infrastructure_failure(&error) || error.is::<CheckChanged>() {
        return error;
    }
    let message = error.to_string();
    error.context(CheckFilesUnavailable).context(message)
}

// Immutable database identities, taken on the same snapshot as classification.
// Keep consumption and the latest run separate: reservation itself changes both.
#[derive(Clone, PartialEq)]
pub(crate) struct CheckObservation {
    workspace: CheckWorkspace,
    selection: String,
    authority: String,
    progress: String,
    inputs: Option<Result<String, String>>,
    held: bool,
    pub(crate) waived: bool,
    missing_executable: Option<String>,
}

impl CheckObservation {
    pub(crate) fn read(
        db: &rusqlite::Connection,
        bundles: &BundleSet,
        attempt: &str,
        trip: bool,
    ) -> Result<Self> {
        let workspace = CheckWorkspace::binding(db, bundles, attempt, trip)?;
        let (candidate, selection, authority, progress): (Option<String>, String, String, String) =
            db.query_row(
                &format!("SELECT a.candidate_hash,json_array(t.id,t.version,t.lifecycle,t.attention,t.archived_at,
                    a.phase,a.status,a.setup_operation_id,b.family,b.definition_id,b.definition_state,
                    CASE WHEN ?2 AND a.status='needs_input' THEN (
                       SELECT json_array(e.id,e.created_at,e.detail_json,a.updated_at)
                       FROM audit_events e WHERE e.entity_kind='attempt' AND e.entity_id=a.id
                         AND e.event_code='attempt.attention.changed' ORDER BY e.rowid DESC LIMIT 1) END,
                    b.definition_hash,b.scope_hash,b.selection_hash,b.execution_config_revision_id,b.execution_config_hash,
                    r.id,r.role_result_id,r.snapshot_id,r.candidate_hash,r.selected_check_revision,r.state,
                    r.role_generation_id,r.session_id,r.transcript_epoch,r.criteria_hash,r.evidence_hash,r.profile_binding_hash,
                    (SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1),
                    (SELECT json_array(id,state,result_snapshot_id) FROM freeze_intents
                       WHERE attempt_id=a.id AND kind='candidate' ORDER BY rowid DESC LIMIT 1),
                    (SELECT json_group_array(json_array(s.rowid,s.created_at,s.check_id,s.required,s.selected_by_generation_id,
                       c.config_revision_id,c.enabled,c.command_kind,c.executable,c.arguments_json,c.shell_command,
                       c.cwd,c.timeout_seconds,c.relevant_inputs_json,c.acceptance_rows_json,c.check_key) ORDER BY s.check_id)
                     FROM trip_selected_checks s LEFT JOIN trip_verification_checks c ON c.id=s.check_id
                     WHERE s.attempt_id=a.id AND s.revision=a.selected_checks_revision),
                    (SELECT json_group_array(json_array(s.rowid,s.created_at,s.check_id,c.execution_config_revision_id,
                       c.command_kind,c.executable,c.arguments_json,c.shell_command,c.cwd,c.timeout_seconds,
                       c.relevant_inputs_json,c.acceptance_rows_json,c.check_key) ORDER BY s.check_id)
                     FROM workflow_check_selections s LEFT JOIN execution_verification_checks c ON c.id=s.check_id
                     WHERE s.attempt_id=a.id AND s.revision=r.selected_check_revision)),
                 json_array(g.id,g.state,g.task_id,g.ready_version,g.scope_hash,g.folder,g.reserved_attempt,
                    (SELECT json_group_array(json_array(id,kind,state) ORDER BY id) FROM controls
                     WHERE attempt_id=a.id AND state NOT IN ('finished','cancelled','superseded','rejected')),
                    (SELECT json_group_array(id ORDER BY id) FROM recovery_records
                     WHERE (attempt_id=a.id OR id='database-restore-hold') AND state='attention_required'),
                    (SELECT json_group_array(json_array(s.id,s.status,s.transcript_epoch) ORDER BY s.id)
                       FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
                       WHERE rg.attempt_id=a.id AND rg.role!='manager' AND s.status NOT IN ('exited','launch_failed')),
                    (SELECT json_group_array(json_array(id,revision,registered_root,repository_identity,
                        executable_kind,executable_value,created_at,rowid,revoked_at) ORDER BY id)
                     FROM trip_check_permission_rules rule WHERE project_id=t.project_id AND source='service_check'
                        AND ?2 AND EXISTS(SELECT 1 FROM trip_check_authorizations issued
                            JOIN attempts origin ON origin.id=issued.attempt_id
                            JOIN tasks owner ON owner.id=origin.task_id
                            WHERE issued.matching_rule_id=rule.id AND issued.decision='approved'
                              AND issued.lifetime='family' AND owner.project_id=rule.project_id)),
                    (SELECT json_group_array(json_array(id,check_id,exact_command_hash,scope_hash,
                        decision,lifetime,matching_rule_id,created_at,rowid) ORDER BY rowid)
                     FROM trip_check_authorizations WHERE attempt_id=a.id
                       AND selected_revision=a.selected_checks_revision),
                    (SELECT json_group_array(json_array(id,check_id,exact_command_hash,scope_hash,
                        decision,lifetime,rowid) ORDER BY rowid)
                     FROM workflow_check_authorizations WHERE attempt_id=a.id
                       AND selected_revision=r.selected_check_revision)),
                 json_array(
                    (SELECT json_group_array(json_array(id,consumed_at) ORDER BY rowid)
                     FROM trip_check_authorizations WHERE attempt_id=a.id AND selected_revision=a.selected_checks_revision),
                    (SELECT json_group_array(json_array(id,consumed_at) ORDER BY rowid)
                     FROM workflow_check_authorizations WHERE attempt_id=a.id AND selected_revision=r.selected_check_revision),
                    (SELECT json_group_array(json_array(c.id,c.check_id,c.selected_check_revision,c.status,
                        c.exit_code,c.launch_state,c.finished_at,c.freshness_state,c.inputs_hash,c.rowid,
                        c.launch_boot_identity,c.launch_error,c.recovery_root_pid,c.recovery_process_group_id,
                        c.recovery_anchor_json,c.elapsed_millis,c.executable,c.arguments_json,c.cwd,c.check_suite_version,
                        c.acceptance_coverage_json,c.suite_name,
                        CASE WHEN NOT json_valid(c.evidence_json) OR c.status IN
                            ('launch_reserved','precondition_failed','launch_failed','retry_superseded')
                            THEN c.evidence_json ELSE json_array(json_extract(c.evidence_json,'$.capture_incomplete'),
                                json_extract(c.evidence_json,'$.descendants_remained_after_kill'),
                                json_extract(c.evidence_json,'$.observed_stop.reaped'),
                                json_extract(c.evidence_json,'$.observed_stop.members_quiet'),
                                json_extract(c.evidence_json,'$.capture_write_error')) END,
                        EXISTS(SELECT 1 FROM check_processes p WHERE p.check_id=c.id)) ORDER BY c.rowid)
                     FROM check_runs c WHERE c.attempt_id=a.id AND c.candidate_hash=a.candidate_hash
                       AND (NOT ({FINISHED_CHECK}) OR c.rowid IN (
                         SELECT max(last.rowid) FROM check_runs last WHERE last.attempt_id=a.id
                           AND last.candidate_hash=a.candidate_hash
                         GROUP BY last.check_id,last.selected_check_revision))))
                 FROM attempts a JOIN tasks t ON t.id=a.task_id
                 LEFT JOIN workflow_run_bindings b ON b.attempt_id=a.id
                 LEFT JOIN workflow_result_bindings r ON r.attempt_id=a.id AND r.state='awaiting_checks'
                 LEFT JOIN task_access_grants g ON g.attempt_id=a.id WHERE a.id=?1"),
                params![attempt, trip], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
            )?;
        let waived = trip
            && crate::workflow::progression::waived(
                db,
                attempt,
                "checks",
                candidate.as_deref().unwrap_or_default(),
            )?;
        Ok(Self {
            workspace,
            selection,
            authority,
            progress,
            inputs: None,
            missing_executable: None,
            held: checks_held(db, attempt)?,
            waived,
        })
    }

    pub(crate) fn bind_inputs(
        &mut self,
        db: &rusqlite::Connection,
        attempt: &str,
        check: &str,
    ) -> Result<()> {
        if let Some(identity) = selected_identity(db, attempt, check, self.workspace.trip)? {
            if let Err(error) = identity.executable_ready() {
                if !error.is::<CheckFilesUnavailable>() {
                    return Err(error);
                }
                self.missing_executable = Some(error.to_string());
            } else if !serde_json::from_str::<Vec<String>>(&identity.relevant_inputs)?.is_empty() {
                // Retain an unavailable file as part of this classification.
                // Recheck it against the same obligation before publishing a wait.
                self.inputs = Some(
                    identity
                        .spec()
                        .map(|(_, hash)| hash)
                        .map_err(|error| format!("{error:#}")),
                );
            }
        }
        Ok(())
    }
    pub(crate) fn unavailable_message(&self) -> Option<&str> {
        self.missing_executable.as_deref()
    }

    pub(crate) fn inspect_inputs(
        &self,
        db: &rusqlite::Connection,
        store: &Store,
        attempt: &str,
        check: &str,
    ) -> Result<CheckInspection> {
        let row =
            selected_identity(db, attempt, check, self.workspace.trip)?.context(CheckChanged)?;
        row.executable_ready()?;
        if !serde_json::from_str::<Vec<String>>(&row.relevant_inputs)?.is_empty() {
            row.spec()?;
        }
        let files = CheckInspection::prepare(
            db,
            &store.compatibility_bundles,
            attempt,
            &self.workspace,
            Some(&row),
            None,
        )?;
        crate::delivery::round::live(store, attempt)?;
        files.verify()?;
        Ok(files)
    }

    pub(crate) fn files_unavailable(
        &self,
        store: &Store,
        attempt: &str,
        check: &str,
    ) -> Result<bool> {
        let mut reader = store.admission_connection()?;
        let read = reader.transaction()?;
        if !self.current(&read, &store.compatibility_bundles, attempt)? {
            return Ok(false);
        }
        match self.inspect_inputs(&read, store, attempt, check) {
            Ok(_) => Ok(false),
            Err(error) if error.is::<CheckChanged>() => Ok(false),
            Err(error) if crate::coordinator::shared_infrastructure_failure(&error) => Err(error),
            Err(_) => Ok(true),
        }
    }

    // The hold itself changes task version, status and attention. Bind the
    // remaining authority and run evidence across just that transition.
    pub(crate) fn single_input_binding(
        &self,
        db: &rusqlite::Connection,
        attempt: &str,
        check: &str,
    ) -> Result<String> {
        if self.workspace.trip || self.held {
            return Err(CheckChanged.into());
        }
        let row = single_agent_check_identity(db, attempt, check)?.context(CheckChanged)?;
        let result: String = db.query_row(
            "SELECT json_array(id,role_result_id,snapshot_id,role_generation_id,session_id,transcript_epoch)
             FROM workflow_result_bindings WHERE attempt_id=?1 AND state='awaiting_checks'",
            [attempt], |r| r.get(0),
        )?;
        let decision = latest_check_decision(db, attempt, check, &row)?
            .map(|d| (d.id, d.decision, d.lifetime, d.consumed));
        let grant: Option<String> = db.query_row(
            "SELECT json_array(id,state,ready_version,scope_hash,folder) FROM task_access_grants
             WHERE attempt_id=?1", [attempt], |r| r.get(0),
        ).optional()?;
        let run =
            single_agent_check_run(db, attempt, check, &row)?.map(|r| (r.id, r.status, r.passed));
        crate::store::json_hash(&(
            result,
            row.command_hash,
            row.scope_hash,
            row.relevant_inputs,
            row.workspace,
            decision,
            grant,
            run,
        ))
    }

    pub(crate) fn same_obligation(&self, other: &Self) -> bool {
        self.workspace == other.workspace
            && self.selection == other.selection
            && self.authority == other.authority
            && self.held == other.held
            && self.waived == other.waived
    }

    pub(crate) fn current(
        &self,
        db: &rusqlite::Connection,
        bundles: &BundleSet,
        attempt: &str,
    ) -> Result<bool> {
        if self.waived {
            return Ok(false);
        }
        self.current_for_progress(db, bundles, attempt)
    }

    pub(crate) fn current_for_progress(
        &self,
        db: &rusqlite::Connection,
        bundles: &BundleSet,
        attempt: &str,
    ) -> Result<bool> {
        if !check_attempt_clear(db, attempt)? {
            return Ok(false);
        }
        let current = Self::read(db, bundles, attempt, self.workspace.trip)?;
        Ok(self.same_obligation(&current) && self.progress == current.progress)
    }

    pub(crate) fn require_current(
        &self,
        db: &rusqlite::Connection,
        bundles: &BundleSet,
        attempt: &str,
    ) -> Result<()> {
        if !self.current(db, bundles, attempt)? {
            return Err(CheckChanged.into());
        }
        Ok(())
    }
}

// Only prepare on an independent read snapshot. Under the spawn gate the
// caller compares the database binding and these already enumerated names.
pub(crate) struct CheckInspection {
    files: CandidateFiles,
    paths: CheckPaths,
    access: CheckAccess,
    pub(crate) family: Option<crate::permissions::ServiceCheckFamily>,
}

impl CheckInspection {
    pub(crate) fn for_authorization(
        db: &rusqlite::Connection,
        attempt: &str,
        check: &str,
        family: bool,
    ) -> Result<Self> {
        let mut files = CandidateFiles::default();
        let root: Option<String> = db
            .query_row(
                "SELECT path FROM workspaces WHERE attempt_id=?1 AND state='ready'",
                [attempt],
                |r| r.get(0),
            )
            .optional()?;
        let paths = if let Some(root) = root {
            if crate::workspace::branch::managed(db, attempt)? {
                files.bind_checkout(db, attempt, Path::new(&root), None)?;
            }
            CheckPaths::capture(db, attempt, true, None)?
        } else {
            CheckPaths::default()
        };
        let mut inspection = Self {
            files,
            paths,
            access: CheckAccess::Ordinary,
            family: None,
        };
        if family {
            let identity = selected_identity(db, attempt, check, true)?
                .context("The selected check is unavailable for a family decision")?;
            if identity.command_kind != "structured_argv" {
                bail!("exact shell commands remain exact-only and cannot become reusable families")
            }
            inspection.bind_family(db, attempt, &identity)?;
        }
        Ok(inspection)
    }

    fn prepare(
        db: &rusqlite::Connection,
        bundles: &BundleSet,
        attempt: &str,
        workspace: &CheckWorkspace,
        selection: Option<&SingleAgentCheckIdentity>,
        binding: Option<&SelectedCheckBinding>,
    ) -> Result<Self> {
        let mut files = CandidateFiles::default();
        let managed = crate::workspace::branch::managed(db, attempt)?;
        if managed {
            let root: String = db.query_row(
                "SELECT path FROM workspaces WHERE attempt_id=?1",
                [attempt],
                |r| r.get(0),
            )?;
            files.bind_checkout(db, attempt, Path::new(&root), None)?;
            #[cfg(test)]
            if let Some(pause) = DURING_SEALED_INSPECTION.take() {
                pause();
            }
        }
        let paths = if managed
            || selection.is_some()
            || workspace.trip
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM workspaces WHERE attempt_id=?1 AND state='ready')",
                    [attempt],
                    |r| r.get::<_, bool>(0),
                )? {
            CheckPaths::capture(db, attempt, workspace.trip, selection)?
        } else {
            CheckPaths::default()
        };
        if let Some(selection) = selection {
            let executable = selection.configured_executable()?;
            executable_ready(executable)?;
            files
                .bind(executable)?
                .context("Missing check executable")?;
            files
                .bind(&executable.canonicalize()?)?
                .context("Missing resolved check executable")?;
        }
        workspace.inspect(db, attempt)?;
        let access = CheckAccess::inspect(db, bundles, attempt)?;
        match &access {
            CheckAccess::Limited(proof) | CheckAccess::Held(proof) => {
                if workspace.access.as_deref() != Some(proof.binding()) {
                    bail!(LIMITED_CHECK_STOP)
                }
            }
            CheckAccess::Withdrawn(proof) => {
                if workspace.access.as_ref() != Some(proof)
                    || !task_access::can_advance_in(db, bundles, attempt)?
                {
                    bail!(LIMITED_CHECK_STOP)
                }
            }
            CheckAccess::Stale => bail!(LIMITED_CHECK_STOP),
            _ if !task_access::can_advance_in(db, bundles, attempt)? => bail!(TASK_CHECK_STOP),
            _ => {}
        }
        let mut inspected = Self {
            files,
            paths,
            access,
            family: None,
        };
        if let Some(binding) = binding {
            match &binding.authority {
                SelectedCheckAuthority::TaskAccess {
                    grant_id,
                    single_agent,
                } => {
                    binding.require_task_access(db, bundles, attempt, grant_id, *single_agent)?;
                }
                SelectedCheckAuthority::Family { .. } => {
                    let row = selection.context("Missing selected command")?;
                    inspected.bind_family(db, attempt, row)?;
                }
                _ => {}
            }
        }
        inspected.verify()?;
        Ok(inspected)
    }

    fn bind_family(
        &mut self,
        db: &rusqlite::Connection,
        attempt: &str,
        row: &SingleAgentCheckIdentity,
    ) -> Result<()> {
        let root = Path::new(&row.workspace);
        let supplied = root
            .join(&row.cwd)
            .join(row.executable.as_deref().context("Missing executable")?);
        for part in supplied
            .ancestors()
            .take_while(|p| *p != root && p.parent().is_some())
        {
            self.files
                .bind(part)?
                .context("Missing check executable path")?;
        }
        #[cfg(test)]
        if let Some(delay) = DURING_FAMILY.take() {
            delay();
        }
        let resolved = crate::permissions::service_check_family(
            db,
            attempt,
            &row.command_kind,
            row.executable.as_deref(),
            &row.cwd,
        )?;
        let path = if resolved.executable_kind == "project_relative" {
            root.join(&resolved.executable_value)
        } else {
            PathBuf::from(&resolved.executable_value)
        };
        self.files
            .bind(&path)?
            .context("Missing resolved check executable")?;
        if supplied.canonicalize()? != path {
            bail!("Check executable changed during inspection")
        }
        self.family = Some(resolved);
        Ok(())
    }

    fn matches_rule(
        &self,
        db: &rusqlite::Connection,
        attempt: &str,
        id: &str,
        revision: i64,
    ) -> Result<bool> {
        let family = self
            .family
            .as_ref()
            .context("Missing inspected check rule")?;
        Ok(
            crate::permissions::matching_service_check_rule(db, attempt, family)?
                .is_some_and(|(current, rev)| current == id && revision == rev),
        )
    }

    pub(crate) fn verify(&self) -> Result<()> {
        self.paths.verify()?;
        self.files.verify()
    }
}

impl CheckObservation {
    // Only the file-wait release may count task permission while held. This
    // returns no launch authority. Reservation still requires the live grant
    // after the attempt is running again.
    pub(crate) fn file_wait_covered(
        &self,
        db: &rusqlite::Connection,
        bundles: &BundleSet,
        attempt: &str,
        check: &str,
    ) -> Result<bool> {
        if !self.workspace.trip || self.workspace.access.is_none() || self.held || self.waived {
            return Ok(false);
        }
        let Some(row) = selected_identity(db, attempt, check, true)? else {
            return Ok(false);
        };
        // The same precedence as selected_check_authority. Even a spent
        // exact decision prevents falling back to the task grant.
        let eligible: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
             WHERE a.id=?1 AND a.status='needs_input' AND t.attention='needs_input'
               AND NOT EXISTS(SELECT 1 FROM trip_check_authorizations d WHERE d.attempt_id=a.id
                 AND d.check_id=?2 AND d.selected_revision=a.selected_checks_revision
                 AND d.exact_command_hash=?3 AND d.scope_hash=?4))",
            params![attempt, check, row.command_hash, row.scope_hash],
            |r| r.get(0),
        )?;
        if !eligible || row.require_local().is_err() {
            return Ok(false);
        }
        // A limited grant can cover this check without permitting restarts.
        match CheckAccess::inspect(db, bundles, attempt)? {
            CheckAccess::Held(access) => Ok(access.check_grant(false, check).is_some()),
            CheckAccess::Ordinary | CheckAccess::Full(_) => {
                Ok(task_access::restart_allowed_in(db, bundles, attempt, true)? == Some(true))
            }
            _ => Ok(false),
        }
    }

    pub(crate) fn inspect_decision(
        &self,
        db: &rusqlite::Connection,
        bundles: &BundleSet,
        attempt: &str,
        check: Option<&str>,
        covered_file_wait: bool,
    ) -> Result<CheckInspection> {
        let Some(check) = check else {
            return self.inspect(db, bundles, attempt);
        };
        let identity =
            selected_identity(db, attempt, check, true)?.context("Missing check selection")?;
        identity.executable_ready()?;
        let mut inspection =
            CheckInspection::prepare(db, bundles, attempt, &self.workspace, Some(&identity), None)?;
        match trip_selected_authority_on(db, bundles, attempt, check, None)? {
            Some(SelectedCheckAuthority::Family { id, revision, .. }) => {
                inspection.bind_family(db, attempt, &identity)?;
                if !inspection.matches_rule(db, attempt, &id, revision)? {
                    return Err(CheckChanged.into());
                }
            }
            None if covered_file_wait && self.file_wait_covered(db, bundles, attempt, check)? => {}
            None => return Err(CheckChanged.into()),
            _ => {}
        }
        inspection.verify()?;
        Ok(inspection)
    }

    pub(crate) fn inspect(
        &self,
        db: &rusqlite::Connection,
        bundles: &BundleSet,
        attempt: &str,
    ) -> Result<CheckInspection> {
        CheckInspection::prepare(db, bundles, attempt, &self.workspace, None, None)
    }
}

struct CheckHandoff<'a> {
    workspace: &'a CheckWorkspace,
    files: CandidateFiles,
}

#[derive(Clone)]
struct CheckDirectory {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl CheckDirectory {
    fn pin(path: &Path) -> Result<Self> {
        let stamp = CheckPath::read(path, true)?;
        Ok(Self {
            path: path.to_owned(),
            device: stamp.device,
            inode: stamp.inode,
        })
    }

    fn verify(&self) -> Result<()> {
        let stamp = CheckPath::read(&self.path, true)?;
        if self.path.canonicalize()? != self.path
            || (stamp.device, stamp.inode) != (self.device, self.inode)
        {
            bail!("The check output folder changed. Keep it for inspection.")
        }
        Ok(())
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Result<()> {
        self.verify()?;
        crate::config::atomic_write(&self.path.join(name), bytes)
    }
}

enum CheckReservation {
    Reserved {
        workspace: String,
        candidate: String,
        snapshot: String,
        verified: CheckWorkspace,
    },
    Existing(serde_json::Value),
}

struct CheckFolders {
    workspace: String,
    project: PathBuf,
    identity: String,
    checkout: Option<String>,
    private_setup: bool,
}

fn check_folders(db: &rusqlite::Connection, attempt: &str) -> Result<CheckFolders> {
    let (folders, policy): (CheckFolders, String) = db
        .query_row(
            "SELECT w.path,p.repository_path,w.repository_identity,
            EXISTS(SELECT 1 FROM workspace_setup_runs s WHERE s.workspace_id=w.id),
            registered.checkout_json,w.policy_json
             FROM workspaces w
             JOIN attempts a ON a.id=w.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN projects p ON p.id=t.project_id AND p.repository_identity=w.repository_identity
             LEFT JOIN project_starting_branches registered ON registered.project_id=p.id
             WHERE w.attempt_id=?1 AND w.state='ready'",
            [attempt],
            |r| {
                Ok((
                    CheckFolders {
                        workspace: r.get(0)?,
                        project: r.get::<_, String>(1)?.into(),
                        identity: r.get(2)?,
                        private_setup: r.get(3)?,
                        checkout: r.get(4)?,
                    },
                    r.get(5)?,
                ))
            },
        )
        .context("Check workspace or repository changed before launch")?;
    let policy: serde_json::Value = serde_json::from_str(&policy)?;
    if !policy.is_object()
        || crate::workspace::policy_mode(&policy)? != crate::domain::WorkspaceMode::IsolatedWorktree
        || policy
            .get("workspace_ownership")
            .is_some_and(|v| v != "owned_worktree")
        || Path::new(&folders.workspace).file_name() != Some(std::ffi::OsStr::new(attempt))
    {
        bail!("Run this check in the task's own separate workspace.")
    }
    Ok(folders)
}

impl CheckService {
    pub fn new(store: Store, supervisor: Supervisor, artifacts: PathBuf) -> Self {
        Self {
            store,
            supervisor,
            root: artifacts.join("checks"),
            pending_children: Arc::new(Mutex::new(Vec::new())),
            pending_captures: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn run_configured(&self, _attempt: &str, _suite: &str) -> Result<serde_json::Value> {
        bail!("legacy check suites are history and migration inputs only; current TRIP execution requires an authorized selected check_id")
    }

    pub fn run_selected(&self, attempt: &str, check_id: &str) -> Result<serde_json::Value> {
        self.run_selected_inner(attempt, check_id, true, None, None)
            .and_then(browser_check_run_result)
    }

    pub fn run_selected_browser(
        &self,
        operation_id: &str,
        attempt: &str,
        check_id: &str,
    ) -> Result<serde_json::Value> {
        self.run_selected_with_receipt(operation_id, attempt, check_id, None)
    }

    pub(crate) fn run_selected_with_receipt(
        &self,
        operation_id: &str,
        attempt: &str,
        check_id: &str,
        expected_candidate_hash: Option<&str>,
    ) -> Result<serde_json::Value> {
        self.run_selected_request(
            operation_id,
            attempt,
            check_id,
            expected_candidate_hash,
            None,
        )
    }

    pub(crate) fn run_selected_request(
        &self,
        operation_id: &str,
        attempt: &str,
        check_id: &str,
        expected_candidate_hash: Option<&str>,
        rerun: Option<(&str, i64)>,
    ) -> Result<serde_json::Value> {
        let mut input = serde_json::json!({
            "attempt_id":attempt,"check_id":check_id,
        });
        if let Some(hash) = expected_candidate_hash {
            if hash.trim().is_empty() {
                bail!("expected_candidate_hash is required")
            }
            input["expected_candidate_hash"] = hash.into();
        }
        if let Some((prior, revision)) = rerun {
            if prior.trim().is_empty() || revision < 1 || expected_candidate_hash.is_none() {
                bail!("Review the current check result before running it again.")
            }
            input["prior_run_id"] = prior.into();
            input["selected_revision"] = revision.into();
        }
        let request_hash = crate::store::json_hash(&input)?;
        if operation_id.trim().is_empty() {
            bail!("operation_id is required")
        }
        let receipt = BrowserLaunchReceipt {
            operation_id,
            operation_kind: "check_run",
            input_hash: &request_hash,
            entity_id: check_id,
        };
        let request = CheckLaunchReceipt {
            rerun,
            launch: receipt,
            attempt_id: attempt,
            expected_candidate_hash,
        };
        if let Some(existing) =
            self.store
                .browser_launch_receipt(operation_id, "check_run", &request_hash)?
        {
            return self.replay_browser_check_receipt(request, existing);
        }
        match self.run_selected_inner(attempt, check_id, true, None, Some(request)) {
            Ok(BrowserCheckRun::Started(result)) => request.finalize_started(&self.store, result),
            Ok(BrowserCheckRun::Existing(existing)) => {
                self.replay_browser_check_receipt(request, existing)
            }
            Err(error) => {
                match self.store.browser_launch_receipt(
                    receipt.operation_id,
                    receipt.operation_kind,
                    receipt.input_hash,
                )? {
                    Some(existing)
                        if existing.get("state").and_then(serde_json::Value::as_str)
                            == Some("reserved") =>
                    {
                        if let Some(candidate) = expected_candidate_hash {
                            if let Some(run) = error.downcast_ref::<CheckLaunchError>() {
                                if request.record_refusal(&self.store, candidate, &run.0)? {
                                    return Err(CheckedOperationRefused::from_terminal_receipt(
                                        operation_id,
                                        error,
                                    )
                                    .into());
                                }
                            }
                            return Err(error);
                        }
                        self.store.finalize_browser_launch_receipt(
                            receipt.operation_id,
                            receipt.operation_kind,
                            receipt.input_hash,
                            None,
                            Some(format!("{error:#}")),
                        )?;
                        Err(error)
                    }
                    Some(existing) => self.replay_browser_check_receipt(request, existing),
                    None => {
                        self.store.reject_browser_launch_without_reservation(
                            receipt.operation_id,
                            receipt.operation_kind,
                            receipt.input_hash,
                            receipt.entity_id,
                            &format!("{error:#}"),
                        )?;
                        if expected_candidate_hash.is_some() {
                            return self.desktop_preflight_result(request, error);
                        }
                        Err(error)
                    }
                }
            }
        }
    }

    fn desktop_preflight_result(
        &self,
        request: CheckLaunchReceipt<'_>,
        error: anyhow::Error,
    ) -> Result<serde_json::Value> {
        // A concurrent reservation can win the ID before the rejection write.
        let receipt = request.launch;
        let existing = self
            .store
            .browser_launch_receipt(
                receipt.operation_id,
                receipt.operation_kind,
                receipt.input_hash,
            )?
            .ok_or_else(|| anyhow!("check receipt is missing"))?;
        let result = self.replay_browser_check_receipt(request, existing)?;
        if result["state"] == "rejected" && result["proven_nondelivery"] == true {
            return Err(CheckedOperationRefused::from_terminal_receipt(
                receipt.operation_id,
                error,
            )
            .into());
        }
        Ok(result)
    }

    fn replay_browser_check_receipt(
        &self,
        request: CheckLaunchReceipt<'_>,
        mut existing: serde_json::Value,
    ) -> Result<serde_json::Value> {
        if existing["state"].as_str() == Some("rejected") {
            let receipt = request.launch;
            let proven_nondelivery = existing["proven_nondelivery"].as_bool() == Some(true)
                || self.store.lock()?.query_row(
                    "SELECT COALESCE(json_extract(detail_json,'$.authority.preflight_rejected'),0)
                     FROM audit_events WHERE operation_id=?1 AND event_code='browser.launch.reserved'
                       AND json_extract(detail_json,'$.operation_kind')=?2
                       AND json_extract(detail_json,'$.input_hash')=?3
                     ORDER BY rowid DESC LIMIT 1",
                    params![receipt.operation_id, receipt.operation_kind, receipt.input_hash],
                    |row| row.get::<_, bool>(0),
                ).optional()?.unwrap_or(false);
            if let Some((prior, revision)) = request.rerun {
                let candidate = request
                    .expected_candidate_hash
                    .context("Missing reviewed candidate")?;
                if existing
                    .get("attempt_id")
                    .is_some_and(|id| id != request.attempt_id)
                    || existing
                        .get("candidate_hash")
                        .is_some_and(|hash| hash != candidate)
                    || existing
                        .get("selected_check_id")
                        .is_some_and(|id| id != receipt.entity_id)
                    || existing.get("prior_run_id").is_some_and(|id| id != prior)
                    || existing
                        .get("selected_revision")
                        .is_some_and(|rev| rev != revision)
                    || existing["check_id"] == prior
                {
                    bail!("The refusal does not match the reviewed check.")
                }
                existing["attempt_id"] = request.attempt_id.into();
                existing["candidate_hash"] = candidate.into();
                existing["selected_check_id"] = receipt.entity_id.into();
                existing["prior_run_id"] = prior.into();
                existing["selected_revision"] = revision.into();
            }
            existing["operation_id"] = receipt.operation_id.into();
            existing["proven_nondelivery"] = proven_nondelivery.into();
        } else if existing["state"] != "reserved" {
            return request.bind_success(&self.store, existing);
        }
        Ok(existing)
    }

    pub fn run_single_agent_check(
        &self,
        attempt: &str,
        check_id: &str,
    ) -> Result<serde_json::Value> {
        self.run_selected_inner(attempt, check_id, false, None, None)
            .and_then(browser_check_run_result)
    }

    pub(crate) fn run_observed(
        &self,
        attempt: &str,
        check_id: &str,
        expected: &CheckObservation,
    ) -> Result<serde_json::Value> {
        #[cfg(test)]
        if let Some(change) = BEFORE_CHECK_RELOAD.take() {
            change();
        }
        if let Some(message) = expected.unavailable_message() {
            return Err(anyhow::Error::new(CheckFilesUnavailable).context(message.to_owned()));
        }
        if let Some(Err(reason)) = &expected.inputs {
            return Err(anyhow!(reason.clone()).context(CheckFilesUnavailable));
        }
        self.run_selected_inner(
            attempt,
            check_id,
            expected.workspace.trip,
            Some(expected),
            None,
        )
        .and_then(browser_check_run_result)
    }

    fn run_selected_inner(
        &self,
        attempt: &str,
        check_id: &str,
        trip: bool,
        expected: Option<&CheckObservation>,
        browser_receipt: Option<CheckLaunchReceipt<'_>>,
    ) -> Result<BrowserCheckRun> {
        let bundles = &self.store.compatibility_bundles;
        self.store
            .require_execution_unheld("selected check execution")?;
        let (identity, authority, observed, rerun) = {
            let reader = self.store.independent_reader()?;
            let mut connection = reader.lock()?;
            let db = connection.transaction()?;
            if let Some(receipt) = browser_receipt {
                receipt.require_candidate(&db, attempt)?;
            }
            if let Some(observed) = expected {
                observed.require_current(&db, bundles, attempt)?;
            }
            if let Some(reason) = crate::workflow::attempt_checkout_problem(&db, attempt)? {
                return Err(before_reservation(anyhow!(reason)));
            }
            let identity = selected_identity(&db, attempt, check_id, trip)?.context(if trip {
                "selected check is unavailable for the current selection revision"
            } else {
                "the selected check is not current for this run's frozen candidate"
            })?;
            identity.executable_ready()?;
            let authority = if trip {
                crate::trip::require_attempt_ready(&db, attempt, None)
                    .map_err(before_reservation)?;
                identity.require_local()?;
                selected_check_authority(
                    &db,
                    bundles, attempt, check_id, identity.selected_revision, &identity.command_hash,
                    &identity.scope_hash, &identity.command_kind, identity.executable.as_deref(), &identity.cwd,
                )?.ok_or_else(|| {
                    if expected.is_some() {
                        anyhow::Error::new(CheckChanged)
                    } else {
                        anyhow!("selected check is denied or awaiting a service-check permission decision")
                    }
                })?
            } else {
                match single_agent_check_authorization(&db, bundles, attempt, check_id, &identity)?
                {
                    SingleAgentCheckAuthorization::Authorized(id) => {
                        SelectedCheckAuthority::SingleAgent(id)
                    }
                    SingleAgentCheckAuthorization::TaskAccess(grant_id) => {
                        SelectedCheckAuthority::TaskAccess {
                            grant_id,
                            single_agent: true,
                        }
                    }
                    _ if expected.is_some() => return Err(CheckChanged.into()),
                    _ => bail!(
                        "the selected check is not authorized for this exact command and candidate"
                    ),
                }
            };
            let rerun = if browser_receipt.and_then(|r| r.rerun).is_some() {
                Some(
                    rerun_window(&db, bundles, attempt, &identity.candidate_hash, check_id)?
                        .context(
                        "The task or a check is on hold. Refresh before running this check again.",
                    )?,
                )
            } else {
                None
            };
            (
                identity,
                authority,
                CheckObservation::read(&db, bundles, attempt, trip)?,
                rerun,
            )
        };
        crate::delivery::round::live(&self.store, attempt).map_err(before_reservation)?;
        let schedule_limit =
            self.capture_schedule_limit(attempt, identity.timeout_seconds as u64)?;
        let (spec, inputs_hash) = identity.spec().map_err(before_reservation)?;
        if matches!(expected.and_then(|e| e.inputs.as_ref()), Some(Ok(hash)) if *hash != inputs_hash)
        {
            return Err(CheckChanged.into());
        }
        self.run(
            attempt,
            check_id,
            &spec,
            Some(SelectedCheckBinding {
                observed: Some(observed),
                automatic: expected.is_some(),
                rerun,
                schedule_limit,
                check_id: check_id.to_owned(),
                selected_revision: identity.selected_revision,
                inputs_hash,
                acceptance_coverage: identity.acceptance,
                authority,
                exact_command_hash: identity.command_hash,
                scope_hash: identity.scope_hash,
            }),
            browser_receipt.is_some(),
            browser_receipt,
        )
    }
    fn capture_schedule_limit(
        &self,
        attempt: &str,
        timeout: u64,
    ) -> Result<Option<ScheduledCheckLimit>> {
        let connection = self.store.lock()?;
        let scheduled: Option<(String, String, String, String)> = connection
            .query_row(
                "SELECT f.id,f.authorization_id,f.task_id,f.runtime_deadline_utc
             FROM attempts run JOIN recipe_schedule_fires f ON f.task_id=run.task_id
             WHERE run.id=?1 AND f.authorization_id IS NOT NULL",
                [attempt],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((occurrence, grant, task, wall)) = scheduled else {
            return Ok(None);
        };
        let limit = ScheduledCheckLimit {
            monotonic_deadline: self.store.original_schedule_deadline(&occurrence)?,
            wall_deadline: chrono::DateTime::parse_from_rfc3339(&wall)?.with_timezone(&Utc),
            command_deadline: Instant::now()
                .checked_add(Duration::from_secs(timeout))
                .ok_or_else(|| anyhow!("Invalid configured check timeout"))?,
            occurrence,
            grant,
            task,
            attempt: attempt.into(),
        };
        self.require_schedule_check_in(&connection, &limit, true)?;
        Ok(Some(limit))
    }

    fn require_schedule_check_in(
        &self,
        connection: &rusqlite::Connection,
        limit: &ScheduledCheckLimit,
        validate_pins: bool,
    ) -> Result<()> {
        let restore_hold: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold'
             AND state='attention_required')",
            [],
            |row| row.get(0),
        )?;
        if restore_hold {
            bail!("Scheduled check execution is disabled by the database restore hold")
        }
        limit.require_runtime()?;
        let current: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM recipe_schedule_fires f
             JOIN recipe_schedules s ON s.id=f.schedule_id
             JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
             JOIN tasks t ON t.id=f.task_id JOIN projects p ON p.id=t.project_id
             JOIN attempts run ON run.id=?4 AND run.task_id=t.id
             JOIN task_recipe_bindings b ON b.task_id=t.id
             WHERE f.id=?1 AND a.id=?2 AND t.id=?3 AND f.allowance_reserved=1
               AND f.invocations_spent>0 AND julianday(f.runtime_deadline_utc)=julianday(?5)
               AND julianday(?6)>=julianday(f.last_observed_wall_utc)
               AND f.stop_requested_at IS NULL AND f.outcome IN ('running','review_ready','reserved')
               AND s.active_authorization_id=a.id AND s.archived_at IS NULL
               AND ((s.mode='run_authorized_research' AND json_extract(a.scope_json,'$.schema')=1)
                 OR (s.mode='run_authorized_recipe' AND json_extract(a.scope_json,'$.schema')=2))
               AND a.revoked_at IS NULL AND a.restore_invalidated_at IS NULL
               AND b.schedule_id=s.id AND b.scheduled_for_utc=f.scheduled_for_utc
               AND b.recipe_revision_id=f.recipe_revision_id AND s.recipe_revision_id=f.recipe_revision_id
               AND (?7=0 OR (s.paused=0 AND p.queue_paused=0)) AND t.archived_at IS NULL AND t.lifecycle NOT IN ('cancelled','done')
               AND run.status='running'
               AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id IN (
                 SELECT ?4 UNION SELECT parent_attempt_id FROM attempts WHERE id=?4
                 UNION SELECT attempt_id FROM recipe_schedule_fires WHERE id=?1)
                 AND (((c.kind IN ('pause_now','cancel') OR (?7 AND c.kind='pause_after_role')) AND c.state IN ('requested','draining'))
                   OR (c.kind IN ('manager_stop','manager_change') AND c.state NOT IN ('finished','cancelled','superseded','rejected')))))",
            params![limit.occurrence,limit.grant,limit.task,limit.attempt,
                limit.wall_deadline.to_rfc3339(),Utc::now().to_rfc3339(),validate_pins], |row| row.get(0),
        )?;
        if !current
            || !crate::recipes::schedule_attempt_member_in(
                connection,
                &limit.occurrence,
                &limit.attempt,
            )?
        {
            bail!("Scheduled check authority stopped or changed; reconcile this occurrence")
        }
        if validate_pins {
            if self.store.original_schedule_deadline(&limit.occurrence)? != limit.monotonic_deadline
            {
                bail!("The original scheduled runtime clock changed; reconcile without replay")
            }
            if Instant::now() >= limit.command_deadline {
                bail!("The configured check timeout ended during preparation")
            }
            let binding = crate::recipes::schedule_authority_in(
                connection,
                &self.store.compatibility_bundles,
                &limit.occurrence,
                &limit.task,
                Some(&limit.attempt),
                false,
                Utc::now(),
            )?;
            if binding.authorization_id != limit.grant {
                bail!("Scheduled check grant changed")
            }
        }
        limit.require_runtime()
    }

    #[allow(clippy::too_many_arguments)]
    fn signal_owned_scheduled_check(
        &self,
        id: &str,
        limit: &ScheduledCheckLimit,
        root: u32,
        start: &str,
        pgid: i32,
        live: &[ProcessInfo],
        inspection_deadline: Instant,
    ) -> Result<()> {
        let boot = crate::supervisor::system_boot_identity()?;
        let mut connection = self.store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let held: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_records
            WHERE id='database-restore-hold' AND state='attention_required')",
            [],
            |row| row.get(0),
        )?;
        if held {
            bail!("Restored check bindings cannot authorize signals")
        }
        let anchor_text: String = tx.query_row(
            "SELECT c.recovery_anchor_json FROM check_runs c
             JOIN attempts run ON run.id=c.attempt_id
             JOIN recipe_schedule_fires f ON f.task_id=run.task_id
             JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
             WHERE c.id=?1 AND c.attempt_id=?2 AND c.status='running'
               AND f.id=?3 AND a.id=?4 AND a.restore_invalidated_at IS NULL
               AND c.launch_boot_identity=?5",
            params![id, limit.attempt, limit.occurrence, limit.grant, boot],
            |row| row.get(0),
        )?;
        let anchor: crate::domain::ProcessGenerationAnchor = serde_json::from_str(&anchor_text)?;
        if anchor.pid != root
            || anchor.process_group_id != pgid
            || anchor.boot_identity != boot
            || !same_process_start(&anchor.native_start_marker, start)
            || !crate::recipes::schedule_attempt_member_in(&tx, &limit.occurrence, &limit.attempt)?
        {
            bail!("Scheduled check process ownership changed before signalling")
        }
        let targets: Vec<_> = live
            .iter()
            .map(|process| {
                serde_json::json!({
                    "pid":process.pid,"start_marker":process.start,"process_group":process.pgid
                })
            })
            .collect();
        tx.execute("UPDATE check_runs SET evidence_json=json_set(evidence_json,
            '$.schedule_stop_target',COALESCE(json_extract(evidence_json,'$.schedule_stop_target'),json(?2))) WHERE id=?1", params![id,serde_json::json!({
                "occurrence_id":limit.occurrence,"authorization_id":limit.grant,
                "attempt_id":limit.attempt,"check_run_id":id,"anchor":anchor,"targets":targets
            }).to_string()])?;
        tx.commit()?;
        // Keep Store serialization through adjacent PID checks and signals; restore cannot replace this binding.
        let mut signal_error = None;
        for process in live {
            if Instant::now() >= inspection_deadline {
                bail!("scheduled check process signalling inspection deadline elapsed")
            }
            let current: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM check_runs c JOIN attempts run ON run.id=c.attempt_id
                 JOIN recipe_schedule_fires f ON f.task_id=run.task_id
                 JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
                 WHERE c.id=?1 AND c.attempt_id=?2 AND c.status='running' AND c.recovery_anchor_json=?3
                   AND f.id=?4 AND a.id=?5 AND a.restore_invalidated_at IS NULL
                   AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required'))",
                params![id,limit.attempt,anchor_text,limit.occurrence,limit.grant], |row| row.get(0),
            )?;
            if !current {
                bail!("Scheduled check binding changed before signalling")
            }
            if let Err(error) = self.signal_processes(
                std::slice::from_ref(process),
                libc::SIGKILL,
                inspection_deadline,
            ) {
                signal_error.get_or_insert(error);
            }
        }
        signal_error.map_or(Ok(()), Err)
    }

    pub fn selected_authorized(&self, attempt: &str, check_id: &str) -> Result<bool> {
        if crate::database::hold_active(&self.store)? {
            return Ok(false);
        }
        let reader = self.store.independent_reader()?;
        let connection = reader.lock()?;
        selected_authorized_on(
            &connection,
            &self.store.compatibility_bundles,
            attempt,
            check_id,
        )
    }

    fn run(
        &self,
        attempt: &str,
        suite: &str,
        spec: &CheckSpec,
        selected: Option<SelectedCheckBinding>,
        background: bool,
        browser_receipt: Option<CheckLaunchReceipt<'_>>,
    ) -> Result<BrowserCheckRun> {
        let schedule_limit = selected
            .as_ref()
            .and_then(|value| value.schedule_limit.clone());
        validate_spec(spec)?;
        if let crate::supervisor::ProcessInventory::Unavailable(error) =
            self.supervisor.reconcile_inventory()?
        {
            return Err(error.context("no check was started"));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let reservation = self.reserve(
            attempt,
            suite,
            spec,
            &id,
            selected.as_ref(),
            browser_receipt,
        )?;
        let (workspace, candidate, snapshot, verified) = match reservation {
            CheckReservation::Reserved {
                workspace,
                candidate,
                snapshot,
                verified,
            } => (workspace, candidate, snapshot, verified),
            CheckReservation::Existing(existing) => return Ok(BrowserCheckRun::Existing(existing)),
        };
        let refusal = |status: &str, error: anyhow::Error| -> Result<BrowserCheckRun> {
            self.finish_unspawned(&id, status, &format!("{error:#}"))?;
            if verified.trip && selected.is_some() {
                let message = error.to_string();
                return Err(error.context(CheckLaunchError(id.clone())).context(message));
            }
            if selected.is_some() {
                return Err(error.context(CheckLaunchError(id.clone())));
            }
            Err(error)
        };
        let prepared = self
            .candidate_for_launch(attempt, &snapshot, &workspace, &candidate)
            .and_then(|files| {
                let reader = self.store.independent_reader()?;
                crate::delivery::round::require(&*reader.lock()?, attempt)?;
                Ok(CheckHandoff {
                    workspace: &verified,
                    files,
                })
            });
        let mut handoff = match prepared {
            Ok(handoff) => handoff,
            Err(error) => return refusal("precondition_failed", error),
        };
        let check_root = match self.check_directory(attempt, &workspace, &id) {
            Ok(path) => path,
            Err(error) => return refusal("launch_failed", error),
        };
        let execution_cwd = match crate::trip::contained_path(
            Path::new(&workspace),
            spec.cwd.to_string_lossy().as_ref(),
            true,
        ) {
            Ok(path) => path,
            Err(error) => return refusal("precondition_failed", error),
        };
        if !execution_cwd.is_dir() {
            return refusal(
                "precondition_failed",
                anyhow!("selected check working directory is no longer a contained directory"),
            );
        }
        let mut command = match self.check_command(
            attempt,
            &workspace,
            &spec.executable,
            &check_root.path,
            &mut handoff.files,
        ) {
            Ok(command) => command,
            Err(error) => return refusal("precondition_failed", error),
        };
        command
            .args(&spec.arguments)
            .current_dir(execution_cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, pgid, boot_identity) = match self.spawn_bound_check(
            handoff,
            &id,
            suite,
            &mut command,
            schedule_limit.as_ref(),
            selected.as_ref(),
        ) {
            Ok(spawned) => spawned,
            Err(error) => return refusal("launch_failed", error),
        };
        let root = child.id();
        let start = match self.start_marker(root, Instant::now() + PROCESS_INSPECTION_TIMEOUT) {
            Ok(start) => start,
            Err(error) => {
                return self
                    .fail_spawned(
                        &id,
                        attempt,
                        child,
                        root,
                        pgid,
                        None,
                        error,
                        schedule_limit.as_ref(),
                    )
                    .map(BrowserCheckRun::Started)
            }
        };
        let anchor = crate::domain::ProcessGenerationAnchor {
            pid: root,
            process_group_id: pgid,
            native_start_marker: start.clone(),
            boot_identity: boot_identity.clone(),
        };
        let anchor_recorded = (|| -> Result<usize> {
            let connection = self.store.lock()?;
            Ok(connection.execute(
                "UPDATE check_runs SET recovery_root_pid=?1,recovery_process_group_id=?2,recovery_anchor_json=?3 WHERE id=?4",
                params![i64::from(root),pgid,serde_json::to_string(&anchor)?,id],
            )?)
        })();
        match anchor_recorded {
            Ok(1) => {}
            Ok(_) => {
                return self
                    .fail_spawned(
                        &id,
                        attempt,
                        child,
                        root,
                        pgid,
                        Some(&start),
                        anyhow!("check disappeared before its generation anchor was durable"),
                        schedule_limit.as_ref(),
                    )
                    .map(BrowserCheckRun::Started)
            }
            Err(error) => {
                return self
                    .fail_spawned(
                        &id,
                        attempt,
                        child,
                        root,
                        pgid,
                        Some(&start),
                        error,
                        schedule_limit.as_ref(),
                    )
                    .map(BrowserCheckRun::Started)
            }
        }
        if let Err(error) = self.record_process(&id, root, &start, pgid, std::process::id()) {
            return self
                .fail_spawned(
                    &id,
                    attempt,
                    child,
                    root,
                    pgid,
                    Some(&start),
                    error,
                    schedule_limit.as_ref(),
                )
                .map(BrowserCheckRun::Started);
        }
        let running_recorded = match (|| -> Result<usize> {
            let connection = self.store.lock()?;
            Ok(connection.execute("UPDATE check_runs SET status='running',launch_state='started' WHERE id=?1 AND status='launch_reserved'",params![id])?)
        })() {
            Ok(changed) => changed,
            Err(error) => {
                return self
                    .fail_spawned(
                        &id,
                        attempt,
                        child,
                        root,
                        pgid,
                        Some(&start),
                        error,
                        schedule_limit.as_ref(),
                    )
                    .map(BrowserCheckRun::Started)
            }
        };
        if running_recorded != 1 {
            return self
                .fail_spawned(
                    &id,
                    attempt,
                    child,
                    root,
                    pgid,
                    Some(&start),
                    anyhow!("check launch reservation became stale after spawn"),
                    schedule_limit.as_ref(),
                )
                .map(BrowserCheckRun::Started);
        }
        if child.stdout.is_none() || child.stderr.is_none() {
            return self
                .fail_spawned(
                    &id,
                    attempt,
                    child,
                    root,
                    pgid,
                    Some(&start),
                    anyhow!("check output pipe missing"),
                    schedule_limit.as_ref(),
                )
                .map(BrowserCheckRun::Started);
        }
        // Both pipes remain owned by Child until every fallible launch step has
        // completed, so failure cleanup can retain them together.
        let stdout = child.stdout.take().context("check stdout pipe missing")?;
        let stderr = child.stderr.take().context("check stderr pipe missing")?;
        if background {
            let service = self.clone();
            let worker_id = id.clone();
            let worker_attempt = attempt.to_owned();
            let worker_suite = suite.to_owned();
            let worker_spec = spec.clone();
            let worker_workspace = workspace.clone();
            let worker_candidate = candidate.clone();
            let worker_snapshot = snapshot.clone();
            let worker_root = check_root.clone();
            let worker_start = start.clone();
            let cleanup_limit = schedule_limit.clone();
            let (transfer, owned_child) = std::sync::mpsc::channel();
            #[cfg(test)]
            let finished = BACKGROUND_FINISHED.take();
            #[cfg(test)]
            let resume = BEFORE_BACKGROUND_COMPLETION.take();
            let worker = std::thread::Builder::new()
                .name(format!("check-{id}"))
                .spawn(move || {
                    let Ok((child, stdout, stderr)) = owned_child.recv() else {
                        return;
                    };
                    #[cfg(test)]
                    if let Some(resume) = resume {
                        let _ = resume.recv_timeout(Duration::from_secs(15));
                    }
                    if let Err(error) = service.complete_running_check(
                        worker_id.clone(),
                        worker_attempt,
                        worker_suite,
                        worker_spec,
                        schedule_limit,
                        worker_workspace,
                        worker_candidate,
                        worker_snapshot,
                        worker_root,
                        root,
                        worker_start,
                        pgid,
                        child,
                        stdout,
                        stderr,
                        || service.process_inventory(),
                    ) {
                        tracing::error!(check_id = %worker_id, %error, "check completion failed");
                    }
                    #[cfg(test)]
                    if let Some(sender) = finished {
                        let _ = sender.send(());
                    }
                });
            let failed = match worker {
                Ok(_) => transfer.send((child, stdout, stderr)).err().map(|error| {
                    (
                        error.0,
                        anyhow!("check completion worker ended before taking ownership"),
                    )
                }),
                Err(error) => Some((
                    (child, stdout, stderr),
                    anyhow!(error).context("start check completion worker"),
                )),
            };
            if let Some(((child, stdout, stderr), error)) = failed {
                return self
                    .fail_spawned_retaining(
                        &id,
                        attempt,
                        child,
                        root,
                        pgid,
                        Some(&start),
                        error,
                        PendingCapture {
                            check_id: id.clone(),
                            stdout: Some(PipeCapture::new(stdout, 0)),
                            stderr: Some(PipeCapture::new(stderr, 0)),
                            completion_error: None,
                            unpersisted_processes: Vec::new(),
                        },
                        cleanup_limit.as_ref(),
                        &HashMap::new(),
                        || self.process_inventory(),
                    )
                    .map(BrowserCheckRun::Started);
            }
            return Ok(BrowserCheckRun::Started(running_check_result(
                &id, attempt, &candidate,
            )));
        }
        self.complete_running_check(
            id,
            attempt.to_owned(),
            suite.to_owned(),
            spec.clone(),
            schedule_limit,
            workspace,
            candidate,
            snapshot,
            check_root,
            root,
            start,
            pgid,
            child,
            stdout,
            stderr,
            || self.process_inventory(),
        )
        .map(BrowserCheckRun::Started)
    }

    #[allow(clippy::too_many_arguments)]
    fn complete_running_check(
        &self,
        id: String,
        attempt: String,
        suite: String,
        spec: CheckSpec,
        schedule_limit: Option<ScheduledCheckLimit>,
        workspace: String,
        candidate: String,
        snapshot: String,
        check_root: CheckDirectory,
        root: u32,
        start: String,
        pgid: i32,
        child: Child,
        stdout: ChildStdout,
        stderr: ChildStderr,
        inventory: impl FnMut() -> Result<Vec<ProcessInfo>>,
    ) -> Result<serde_json::Value> {
        self.complete_running_check_with_cleanup_inventory(
            id,
            attempt,
            suite,
            spec,
            schedule_limit,
            workspace,
            candidate,
            snapshot,
            check_root,
            root,
            start,
            pgid,
            child,
            stdout,
            stderr,
            inventory,
            || self.process_inventory(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn complete_running_check_with_cleanup_inventory(
        &self,
        id: String,
        attempt: String,
        suite: String,
        spec: CheckSpec,
        schedule_limit: Option<ScheduledCheckLimit>,
        workspace: String,
        candidate: String,
        snapshot: String,
        check_root: CheckDirectory,
        root: u32,
        start: String,
        pgid: i32,
        mut child: Child,
        stdout: ChildStdout,
        stderr: ChildStderr,
        mut inventory: impl FnMut() -> Result<Vec<ProcessInfo>>,
        mut cleanup_inventory: impl FnMut() -> Result<Vec<ProcessInfo>>,
    ) -> Result<serde_json::Value> {
        let execution_started = Instant::now();
        let mut stdout = PipeCapture::new(stdout, 512 * 1024);
        let mut stderr = PipeCapture::new(stderr, 512 * 1024);
        let mut known = HashMap::from([(root, start.clone())]);
        let deadline = schedule_limit.as_ref().map_or(
            execution_started + Duration::from_secs(spec.timeout_seconds),
            |limit| limit.command_deadline.min(limit.monotonic_deadline),
        );
        let mut stopped_reason = None;
        let mut task_stop = None;
        let mut next_inventory = execution_started;
        let mut recorded = HashMap::new();
        let execution = (|| -> Result<_> {
            let reader = self.store.independent_reader()?;
            loop {
                stdout.read_available()?;
                stderr.read_available()?;
                if Instant::now() >= next_inventory {
                    let observed = inventory()?;
                    observe_descendants(pgid, &mut known, &observed);
                    self.record_new_members(&id, &known, &observed, &mut recorded)?;
                    task_stop = task_check_stop(
                        &*reader.lock()?,
                        &self.store.compatibility_bundles,
                        &attempt,
                        &id,
                    )?;
                    if task_stop.is_some() {
                        break Ok((child.try_wait()?, false));
                    }
                    next_inventory = Instant::now() + Duration::from_millis(100);
                }
                if let Some(limit) = &schedule_limit {
                    let connection = self.store.lock()?;
                    if let Err(error) = self.require_schedule_check_in(&connection, limit, false) {
                        stopped_reason = Some(format!("{error:#}"));
                        break Ok((child.try_wait()?, false));
                    }
                }
                if schedule_limit.is_none() {
                    if let Some(status) = child.try_wait()? {
                        break Ok((Some(status), false));
                    }
                }
                if Instant::now() >= deadline {
                    break Ok((child.try_wait()?, true));
                }
                if let Some(status) = child.try_wait()? {
                    break Ok((Some(status), false));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })();
        let (mut status, timed_out) = match execution {
            Ok(value) => value,
            Err(error) => {
                return self.fail_spawned_retaining(
                    &id,
                    &attempt,
                    child,
                    root,
                    pgid,
                    Some(&start),
                    error,
                    PendingCapture {
                        check_id: id.clone(),
                        stdout: Some(stdout),
                        stderr: Some(stderr),
                        completion_error: None,
                        unpersisted_processes: Vec::new(),
                    },
                    schedule_limit.as_ref(),
                    &known,
                    &mut cleanup_inventory,
                )
            }
        };
        let cleanup = (|| -> Result<_> {
            // This observation window grants no execution grace; live owned processes are killed immediately.
            let cleanup_deadline = Instant::now() + Duration::from_secs(3);
            let mut next_inventory = Instant::now();
            let mut unsettled = true;
            loop {
                stdout.read_available()?;
                stderr.read_available()?;
                if status.is_none() {
                    status = child.try_wait()?;
                }
                if Instant::now() < next_inventory {
                    if !unsettled && stdout.eof && stderr.eof {
                        break Ok((false, false));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                let observed = inventory()?;
                next_inventory = Instant::now() + Duration::from_millis(100);
                observe_descendants(pgid, &mut known, &observed);
                self.record_new_members(&id, &known, &observed, &mut recorded)?;
                let live = live_known(&known, &observed);
                unsettled = status.is_none() || !live.is_empty();
                if !unsettled && stdout.eof && stderr.eof {
                    break Ok((false, false));
                }
                if let Some(limit) = &schedule_limit {
                    self.signal_owned_scheduled_check(
                        &id,
                        limit,
                        root,
                        &start,
                        pgid,
                        &live,
                        cleanup_deadline,
                    )?;
                } else {
                    self.signal_processes(&live, libc::SIGKILL, cleanup_deadline)?;
                }
                if Instant::now() >= cleanup_deadline {
                    break Ok((unsettled, !stdout.eof || !stderr.eof));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })();
        let (descendants_remain, capture_incomplete) = match cleanup {
            Ok(value) => value,
            Err(error) => {
                return self.fail_spawned_retaining(
                    &id,
                    &attempt,
                    child,
                    root,
                    pgid,
                    Some(&start),
                    error,
                    PendingCapture {
                        check_id: id.clone(),
                        stdout: Some(stdout),
                        stderr: Some(stderr),
                        completion_error: None,
                        unpersisted_processes: Vec::new(),
                    },
                    schedule_limit.as_ref(),
                    &known,
                    &mut cleanup_inventory,
                )
            }
        };
        if status.is_none() {
            self.retain_child(child);
        }
        if crate::workspace::setup::has_private_files(&*self.store.lock()?, &attempt)? {
            stdout.discard_output();
            stderr.discard_output();
        }
        let stdout_output = stdout.captured();
        let stderr_output = stderr.captured();
        let mut capture = PendingCapture {
            check_id: id.clone(),
            stdout: Some(stdout),
            stderr: Some(stderr),
            completion_error: None,
            unpersisted_processes: Vec::new(),
        };
        let completion = (|| -> Result<serde_json::Value> {
            if !capture_incomplete {
                self.persist_capture_settlement(&id)?;
            }
            let recovery_required = descendants_remain || capture_incomplete;
            let capture_write = check_root
                .write("stdout.log", stdout_output.text.as_bytes())
                .and_then(|_| check_root.write("stderr.log", stderr_output.text.as_bytes()));
            let capture_write_error = capture_write.err().map(|error| format!("{error:#}"));
            if !recovery_required {
                if let Some(error) = &capture_write_error {
                    return self.finish_capture_failed(&id, anyhow!(error.clone()));
                }
            }
            if let Some(limit) = &schedule_limit {
                let connection = self.store.lock()?;
                if let Err(error) = self.require_schedule_check_in(&connection, limit, false) {
                    stopped_reason.get_or_insert_with(|| format!("{error:#}"));
                }
            }
            let candidate_validation = if recovery_required {
                Err(anyhow!("check cleanup has not established quiescence"))
            } else if let Some(reason) = task_stop {
                Err(anyhow!(reason))
            } else if stopped_reason.is_some() {
                Err(anyhow!(
                    "Scheduled check stopped before candidate freshness could be established"
                ))
            } else {
                self.verify_candidate(&snapshot, &workspace, &candidate)
            };
            let candidate_unchanged = candidate_validation.is_ok();
            let mut evidence = serde_json::json!({
                "suite":suite,"timed_out":timed_out,"schedule_stop_reason":stopped_reason,"process_group_id":pgid,
                "tracked_processes":known.len(),"descendants_remained_after_kill":descendants_remain,
                "observed_stop":{"check_id":id,"pid":root,"native_start_marker":start,
                    "reaped":status.is_some(),"members_quiet":!descendants_remain},
                "capture_incomplete":capture_incomplete,"capture_write_error":capture_write_error,
                "candidate_unchanged":candidate_unchanged,
                "candidate_validation_error":candidate_validation.err().map(|error| format!("{error:#}")),
                "stdout":stdout_output.text,"stderr":stderr_output.text,
                "output_truncated":stdout_output.truncated||stderr_output.truncated,
            });
            let exit_code = status.and_then(|status| status.code());
            if let Some(reason) = task_stop {
                evidence["task_access_stop_reason"] = reason.into();
            }
            let persisted = if timed_out
                || stopped_reason.is_some()
                || recovery_required
                || !candidate_unchanged
            {
                None
            } else {
                exit_code
            };
            let persisted = self.persist_completion(
                &id,
                &attempt,
                persisted,
                recovery_required,
                &mut evidence,
                execution_started.elapsed(),
                schedule_limit.as_ref(),
            )?;
            Ok(serde_json::json!({
                "check_id":id,"attempt_id":attempt,"candidate_hash":candidate,
                "exit_code":exit_code,"timed_out":evidence["timed_out"],
                "passed":persisted==Some(0),"recovery_required":recovery_required,
                "evidence":evidence,
            }))
        })();
        if capture_incomplete || completion.is_err() {
            capture.completion_error = completion.as_ref().err().map(|error| format!("{error:#}"));
            self.retain_capture(capture);
        }
        completion
    }

    fn persist_completion(
        &self,
        id: &str,
        attempt: &str,
        exit_code: Option<i32>,
        recovery_required: bool,
        evidence: &mut serde_json::Value,
        elapsed: Duration,
        schedule_limit: Option<&ScheduledCheckLimit>,
    ) -> Result<Option<i32>> {
        let bundles = &self.store.compatibility_bundles;
        let mut connection = self.store.admission_connection()?;
        let read = connection.transaction()?;
        let stopped = task_check_stop(&read, bundles, attempt, id)?;
        let grant = check_grant(&read, attempt, id)?;
        let prepared = if grant.is_some() && stopped.is_none() {
            let workspace = CheckWorkspace::binding(&read, bundles, attempt, false)?;
            let inspection =
                CheckInspection::prepare(&read, bundles, attempt, &workspace, None, None)?;
            Some((workspace, inspection))
        } else {
            None
        };
        read.commit()?;
        let _gate = self.store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut exit_code = if recovery_required { None } else { exit_code };
        let limited = prepared
            .as_ref()
            .is_some_and(|(_, inspection)| matches!(inspection.access, CheckAccess::Limited(_)));
        if stopped.is_some()
            || crate::workflow::end::blocks_attempt(&tx, attempt)?
            || check_grant(&tx, attempt, id)? != grant
            || (!limited
                && grant
                    .as_deref()
                    .is_some_and(|g| task_access::recheck_grant_in(&tx, attempt, g).is_err()))
            || prepared.is_some_and(|(workspace, inspection)| {
                workspace.revalidate(&tx, bundles, attempt).is_err()
                    || !grant.as_deref().is_some_and(|g| {
                        inspection
                            .access
                            .covers_run(&tx, attempt, id, g)
                            .unwrap_or(false)
                    })
                    || inspection.verify().is_err()
            })
        {
            evidence["task_access_stop_reason"] = stopped
                .unwrap_or(if limited {
                    LIMITED_CHECK_STOP
                } else {
                    TASK_CHECK_STOP
                })
                .into();
            exit_code = None;
        }
        if let Some(limit) = schedule_limit {
            if let Err(error) = self.require_schedule_check_in(&tx, limit, false) {
                evidence["schedule_stop_reason"] = format!("{error:#}").into();
                exit_code = None;
            }
            if Instant::now() >= limit.command_deadline {
                evidence["timed_out"] = true.into();
                exit_code = None;
            }
        }
        let now = Utc::now().to_rfc3339();
        let changed = tx.execute(
            "UPDATE check_runs SET status=CASE WHEN ?1 THEN 'recovery_required' ELSE 'finished' END,
                launch_state=CASE WHEN ?1 THEN 'cleanup_unknown' ELSE 'finished' END,
                exit_code=?2,evidence_json=json_patch(evidence_json,?3),finished_at=CASE WHEN ?1 THEN NULL ELSE ?4 END,
                elapsed_millis=?5,freshness_state=CASE WHEN ?2=0 THEN 'current' ELSE 'failed' END
             WHERE id=?6 AND status='running' AND attempt_id=?7
               AND json_extract(evidence_json,'$.task_access_grant_id') IS ?8",
            params![recovery_required, if recovery_required { None } else { exit_code }, evidence.to_string(),
                now, elapsed.as_millis() as i64, id, attempt, grant],
        )?;
        if changed != 1 {
            bail!("check completion lost its running reservation")
        }
        if recovery_required {
            record_check_recovery(
                &tx,
                attempt,
                &now,
                serde_json::json!({
                    "kind":"configured_check_cleanup_unknown", "check_id":id,
                    "reason":"Check cleanup could not confirm that its processes and output writers stopped",
                    "evidence":evidence,
                }),
            )?;
        }
        crate::scheduler::run_controls::settle_places(&tx)?;
        tx.commit()?;
        Ok(exit_code)
    }

    fn reserve(
        &self,
        attempt: &str,
        suite: &str,
        spec: &CheckSpec,
        id: &str,
        selected: Option<&SelectedCheckBinding>,
        browser_receipt: Option<CheckLaunchReceipt<'_>>,
    ) -> Result<CheckReservation> {
        let bundles = &self.store.compatibility_bundles;
        let mut connection = self.store.admission_connection()?;
        // Replay and reject stale selections before touching a workspace that
        // may have since been retired. Repeat both checks under the writer.
        if let Some(request) = browser_receipt {
            let read = connection.transaction()?;
            let receipt = request.launch;
            if let Some(existing) = browser_launch_receipt_in(
                &read,
                receipt.operation_id,
                receipt.operation_kind,
                receipt.input_hash,
            )? {
                return Ok(CheckReservation::Existing(existing));
            }
            request.require_candidate(&read, attempt)?;
        }
        let single_agent = selected.is_some_and(|value| {
            matches!(
                value.authority,
                SelectedCheckAuthority::SingleAgent(_)
                    | SelectedCheckAuthority::TaskAccess {
                        single_agent: true,
                        ..
                    }
            )
        });
        let read = connection.transaction()?;
        let observed = CheckObservation::read(&read, bundles, attempt, !single_agent)?;
        if let Some(expected) = selected.and_then(|s| s.observed.as_ref()) {
            expected.require_current(&read, bundles, attempt)?;
        }
        let verified = observed.workspace.clone();
        let folders = check_folders(&read, attempt).map_err(before_reservation)?;
        self.check_storage(&folders).map_err(before_reservation)?;
        let workspace = folders.workspace;
        let identity = selected
            .map(|s| s.marker_identity(&read, attempt))
            .transpose()?;
        let inspection = CheckInspection::prepare(
            &read,
            bundles,
            attempt,
            &verified,
            identity.as_ref(),
            selected,
        )
        .map_err(before_reservation)?;
        if let Some((identity, binding)) = identity.as_ref().zip(selected) {
            if identity.spec().map_err(before_reservation)?.1 != binding.inputs_hash {
                return Err(CheckChanged.into());
            }
        }
        read.commit()?;
        let cwd = crate::trip::contained_path(
            Path::new(&workspace),
            spec.cwd.to_string_lossy().as_ref(),
            true,
        )
        .map_err(before_reservation)?;
        if !cwd.is_dir() {
            return Err(before_reservation(anyhow!(
                "selected check working directory does not exist"
            )));
        }
        #[cfg(test)]
        if let Some(change) = BEFORE_CHECK_RESERVE.take() {
            change();
        }
        if selected.is_some() {
            executable_ready(&spec.executable)?;
        }
        let _gate = self.store.lock()?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(request) = browser_receipt {
            let receipt = request.launch;
            if let Some(existing) = browser_launch_receipt_in(
                &tx,
                receipt.operation_id,
                receipt.operation_kind,
                receipt.input_hash,
            )? {
                return Ok(CheckReservation::Existing(existing));
            }
            request.require_candidate(&tx, attempt)?;
        }
        self.store.cleanup.running()?;
        observed.require_current(&tx, bundles, attempt)?;
        if let Some(reason) = crate::workflow::attempt_checkout_problem(&tx, attempt)? {
            return Err(before_reservation(anyhow!(reason)));
        }
        if let Err(error) = inspection.verify() {
            if let Some(io) = error.downcast_ref::<std::io::Error>() {
                if io.kind() != std::io::ErrorKind::NotFound {
                    return Err(error);
                }
            }
            return Err(CheckChanged.into());
        }
        if crate::workflow::end::blocks_attempt(&tx, attempt)? {
            bail!("End prevents reserving checks")
        }
        if checks_held(&tx, attempt)? {
            return Err(ChecksHeld.into());
        }
        if let Some(limit) = selected.and_then(|value| value.schedule_limit.as_ref()) {
            self.require_schedule_check_in(&tx, limit, true)?;
        } else {
            let scheduled: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts run
                JOIN recipe_schedule_fires f ON f.task_id=run.task_id WHERE run.id=?1
                AND f.authorization_id IS NOT NULL)",
                [attempt],
                |row| row.get(0),
            )?;
            if scheduled {
                bail!("Scheduled check has no captured original execution bound")
            }
        }
        let phase = if single_agent {
            "awaiting_checks"
        } else {
            "checks"
        };
        let row:(String,String,String,bool,bool)=tx.query_row(
            "SELECT w.path,a.candidate_hash,s.id,
                EXISTS(SELECT 1 FROM sessions x JOIN role_generations rg ON rg.id=x.role_generation_id
                    WHERE rg.attempt_id=a.id AND rg.role!='manager' AND x.status NOT IN ('exited','launch_failed')),
                EXISTS(SELECT 1 FROM check_runs cr WHERE cr.attempt_id=a.id
                    AND cr.status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))
             FROM attempts a JOIN workspaces w ON w.attempt_id=a.id
             JOIN snapshots s ON s.attempt_id=a.id AND s.kind='candidate' AND s.manifest_hash=a.candidate_hash
             WHERE a.id=?1 AND a.phase=?2 AND a.status=?4 AND w.state='ready' AND s.complete=1
               AND (?2!='awaiting_checks' OR EXISTS(SELECT 1 FROM workflow_result_bindings r
                    WHERE r.attempt_id=a.id AND r.state='awaiting_checks' AND r.snapshot_id=s.id))
               AND (NOT ?3 OR EXISTS(SELECT 1 FROM sealed_local_candidates seal
                    WHERE seal.attempt_id=a.id AND seal.candidate_hash=a.candidate_hash AND seal.snapshot_id=s.id))
             ORDER BY s.rowid DESC LIMIT 1",
            params![attempt,phase,selected.and_then(|s| s.observed.as_ref()).is_some()
                && crate::workspace::branch::managed(&tx, attempt)?,
                selected.map_or("running", SelectedCheckBinding::launch_status)],
            |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?))
        ).optional()?.ok_or_else(||anyhow!("running checks phase, workspace, or exact frozen candidate is unavailable"))?;
        if row.3 || row.4 {
            return Err(CheckChanged.into());
        }
        if !single_agent {
            crate::trip::require_attempt_ready_state(&tx, attempt, None)?;
        }
        if let Some(binding) = selected {
            let current = binding.marker_identity(&tx, attempt)?;
            if identity.as_ref() != Some(&current)
                || current.candidate_hash != row.1
                || row.0 != workspace
            {
                return Err(CheckChanged.into());
            }
            if single_agent {
                if !single_agent_check_clear(&tx, attempt, None)?
                    || single_agent_check_run(&tx, attempt, &binding.check_id, &current)?
                        .is_some_and(|run| run.status != "not_started" && run.passed != Some(false))
                {
                    return Err(CheckChanged.into());
                }
                // Exact decisions need the run-bound retry audit. Task access
                // was inspected before the gate and cannot authorize retries.
                if let SelectedCheckAuthority::SingleAgent(id) = &binding.authority {
                    if !matches!(single_agent_authorization(
                        &tx,
                        bundles,
                        attempt,
                        &binding.check_id,
                        &current,
                        false,
                    )?,
                        SingleAgentCheckAuthorization::Authorized(actual) if actual == *id)
                    {
                        return Err(CheckChanged.into());
                    }
                }
            } else {
                let explicit_once = match &binding.authority {
                    SelectedCheckAuthority::Exact(id) if !binding.automatic => tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM trip_check_authorizations WHERE id=?1
                         AND decision='approved' AND lifetime='once' AND consumed_at IS NULL)",
                        [id],
                        |r| r.get::<_, bool>(0),
                    )?,
                    _ => false,
                };
                let prior = tx.query_row(&format!(
                    "SELECT c.id,c.inputs_hash,({}),c.suite_name=c.check_id
                       AND c.check_suite_version=?4 AND c.executable=?5 AND c.arguments_json=?6
                       AND c.cwd=?7 AND c.acceptance_coverage_json=?8
                     FROM check_runs c WHERE c.attempt_id=?1 AND c.candidate_hash=?2 AND c.check_id=?3
                       AND c.selected_check_revision=?4 {}", trip_pass_sql(), effective_run_order()),
                    params![attempt, row.1, binding.check_id, binding.selected_revision,
                        spec.executable.to_str(), serde_json::to_string(&spec.arguments)?, cwd.to_str(),
                        binding.acceptance_coverage],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, bool>(2)?, r.get::<_, bool>(3)?)),
                ).optional()?;
                let retry = match (browser_receipt.and_then(|r| r.rerun), prior) {
                    (Some((reviewed, revision)), Some((previous, Some(inputs), true, true)))
                        if previous == reviewed
                            && inputs == binding.inputs_hash
                            && revision == binding.selected_revision
                            && !binding.automatic
                            && binding.rerun.is_some()
                            && crate::workflow::unsettled_effects(&tx, attempt)?.is_empty()
                            && matches!(
                                binding.authority,
                                SelectedCheckAuthority::Exact(_)
                                    | SelectedCheckAuthority::Family { .. }
                            ) =>
                    {
                        None
                    }
                    (None, None) => None,
                    (None, Some((_, _, false, _))) if explicit_once => {
                        Some(binding.check_id.as_str())
                    }
                    _ => return Err(CheckChanged.into()),
                };
                if trip_blocker(&tx, attempt, &row.1, retry)?.is_some() {
                    return Err(CheckChanged.into());
                }
            }
        }
        let mut evidence = serde_json::json!({"suite":suite,"ownership":"reserved"});
        if let Some(SelectedCheckAuthority::SingleAgent(authorization)) =
            selected.map(|s| &s.authority)
        {
            // Acceptance can verify the permission actually used, even if
            // the clock changed between the decision and this reservation.
            evidence["check_authorization_id"] = serde_json::json!(authorization);
        }
        tx.execute(
            "INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,
               evidence_json,created_at,suite_name,check_suite_version,launch_state,check_id,
               selected_check_revision,inputs_hash,acceptance_coverage_json,freshness_state)
             VALUES(?1,?2,?3,?4,?5,?6,'launch_reserved',?7,?8,?9,?10,'reserved',?11,?12,?13,?14,'reserved')",
            params![id, attempt, row.1, spec.executable.to_string_lossy(), serde_json::to_string(&spec.arguments)?,
                cwd.to_string_lossy(), evidence.to_string(), Utc::now().to_rfc3339(), suite, spec.suite_version,
                selected.map(|s| s.check_id.as_str()), selected.map(|s| s.selected_revision),
                selected.map(|s| s.inputs_hash.as_str()), selected.map(|s| s.acceptance_coverage.as_str()).unwrap_or("[]")],
        )?;
        if let Some(selected) = selected {
            if !single_agent {
                let current_scope = crate::store::json_hash(&serde_json::json!({
                    "attempt_id":attempt,"candidate_hash":row.1,"check_id":selected.check_id,
                    "selected_revision":selected.selected_revision,"cwd":spec.cwd.to_string_lossy()
                }))?;
                if current_scope != selected.scope_hash {
                    bail!("selected check candidate or working-directory scope changed before reservation")
                }
            }
            match &selected.authority {
                SelectedCheckAuthority::TaskAccess {
                    grant_id,
                    single_agent,
                } => {
                    let mut detail = serde_json::json!({
                        "grant_id":grant_id,"check_run_id":id,"check_id":selected.check_id,
                        "candidate_hash":row.1,"selected_revision":selected.selected_revision,
                        "exact_command_hash":selected.exact_command_hash,"scope_hash":selected.scope_hash
                    });
                    if let CheckAccess::Limited(access) = &inspection.access {
                        if access.check_grant(*single_agent, &selected.check_id)
                            != Some(grant_id.as_str())
                        {
                            return Err(CheckChanged.into());
                        }
                        detail["task_access_binding"] = access.binding().into();
                    }
                    tx.execute(
                        "UPDATE check_runs SET evidence_json=json_set(evidence_json,'$.task_access_grant_id',?1) WHERE id=?2",
                        params![grant_id, id],
                    )?;
                    tx.execute(
                        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                         VALUES(?1,?2,'service','task_access.check_reserved','attempt',?3,?4,?5)",
                        params![uuid::Uuid::new_v4().to_string(),id,attempt,detail.to_string(),Utc::now().to_rfc3339()],
                    )?;
                }
                SelectedCheckAuthority::SingleAgent(authorization_id) => {
                    let changed = tx.execute(
                        "UPDATE workflow_check_authorizations SET consumed_at=CASE WHEN lifetime='once' THEN ?1 ELSE consumed_at END
                         WHERE id=?2 AND attempt_id=?3 AND check_id=?4 AND selected_revision=?5
                           AND exact_command_hash=?6 AND scope_hash=?7 AND decision='authorized'
                           AND (lifetime='run' OR consumed_at IS NULL)
                           AND id=(SELECT latest.id FROM workflow_check_authorizations latest
                             WHERE latest.attempt_id=?3 AND latest.check_id=?4 AND latest.selected_revision=?5
                               AND latest.exact_command_hash=?6 AND latest.scope_hash=?7
                             ORDER BY latest.rowid DESC LIMIT 1)",
                        params![Utc::now().to_rfc3339(),authorization_id,attempt,selected.check_id,
                            selected.selected_revision,selected.exact_command_hash,selected.scope_hash],
                    )?;
                    if changed != 1 {
                        bail!("the selected check's authorization changed or was used before reservation")
                    }
                }
                SelectedCheckAuthority::Exact(authorization_id) => {
                    let changed=tx.execute(
                        "UPDATE trip_check_authorizations SET consumed_at=CASE WHEN lifetime='once' THEN ?1 ELSE consumed_at END
                         WHERE id=?2 AND attempt_id=?3 AND check_id=?4 AND selected_revision=?5
                           AND exact_command_hash=?6 AND scope_hash=?7 AND decision='approved'
                           AND (lifetime='reusable' OR (lifetime='once' AND consumed_at IS NULL))
                           AND id=(SELECT latest.id FROM trip_check_authorizations latest
                             WHERE latest.attempt_id=trip_check_authorizations.attempt_id
                               AND latest.check_id=trip_check_authorizations.check_id
                               AND latest.selected_revision=trip_check_authorizations.selected_revision
                               AND latest.exact_command_hash=trip_check_authorizations.exact_command_hash
                               AND latest.scope_hash=trip_check_authorizations.scope_hash
                             ORDER BY latest.rowid DESC LIMIT 1)",
                        params![Utc::now().to_rfc3339(),authorization_id,attempt,selected.check_id,
                            selected.selected_revision,selected.exact_command_hash,selected.scope_hash],
                    )?;
                    if changed != 1 {
                        bail!("selected check authorization was consumed concurrently")
                    }
                }
                SelectedCheckAuthority::Family {
                    id,
                    revision,
                    origin_authorization_id,
                } => {
                    if let Some(authorization_id) = origin_authorization_id {
                        let origin_current: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM trip_check_authorizations authorization
                             WHERE authorization.id=?1 AND authorization.attempt_id=?2
                               AND authorization.check_id=?3 AND authorization.selected_revision=?4
                               AND authorization.exact_command_hash=?5 AND authorization.scope_hash=?6
                               AND authorization.decision='approved' AND authorization.lifetime='family'
                               AND authorization.matching_rule_id=?7
                               AND authorization.id=(SELECT latest.id FROM trip_check_authorizations latest
                                 WHERE latest.attempt_id=authorization.attempt_id
                                   AND latest.check_id=authorization.check_id
                                   AND latest.selected_revision=authorization.selected_revision
                                   AND latest.exact_command_hash=authorization.exact_command_hash
                                   AND latest.scope_hash=authorization.scope_hash
                                 ORDER BY latest.rowid DESC LIMIT 1))",
                            params![authorization_id,attempt,selected.check_id,selected.selected_revision,
                                selected.exact_command_hash,selected.scope_hash,id],
                            |row| row.get(0),
                        )?;
                        if !origin_current {
                            bail!("family-origin selected check authorization changed before reservation")
                        }
                    }
                    let denied: bool = tx.query_row(
                        "SELECT COALESCE((SELECT decision='denied' FROM trip_check_authorizations
                         WHERE attempt_id=?1 AND check_id=?2 AND selected_revision=?3
                           AND exact_command_hash=?4 AND scope_hash=?5
                         ORDER BY rowid DESC LIMIT 1),0)",
                        params![
                            attempt,
                            selected.check_id,
                            selected.selected_revision,
                            selected.exact_command_hash,
                            selected.scope_hash
                        ],
                        |row| row.get(0),
                    )?;
                    if denied {
                        bail!("selected check was denied before reservation")
                    }
                    if !inspection.matches_rule(&tx, attempt, id, *revision)? {
                        return Err(CheckChanged.into());
                    }
                    if tx.execute("UPDATE trip_check_permission_rules SET use_count=use_count+1,last_used_at=?1
                        WHERE id=?2 AND revision=?3 AND revoked_at IS NULL",params![Utc::now().to_rfc3339(),id,revision])? != 1 {
                        bail!("service-check permission rule was revoked before reservation")
                    }
                }
            }
            if !single_agent && task_access::LocalResult::reserved(&tx, attempt)? {
                if let Some(facts) = local_check_facts(&tx, attempt, id, &selected.authority)? {
                    tx.execute(
                        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                         VALUES(?1,?2,'service',?3,'attempt',?4,?5,?6)",
                        params![uuid::Uuid::new_v4().to_string(),id,LOCAL_CHECK_RESERVED,attempt,
                            facts.to_string(),Utc::now().to_rfc3339()],
                    )?;
                }
            }
        }
        if let Some(request) = browser_receipt {
            let selected_authority = selected.map(|selected| selected.authority.receipt());
            let mut authority = serde_json::json!({
                "attempt_id":attempt,
                "check_run_id":id,
                "prior_run_id":request.rerun.map(|r| r.0),
                "check_id":selected.map(|selected| selected.check_id.as_str()),
                "candidate_hash":&row.1,
                "snapshot_id":&row.2,
                "workspace":&row.0,
                "suite":suite,
                "selected_revision":selected.map(|selected| selected.selected_revision),
                "inputs_hash":selected.map(|selected| selected.inputs_hash.as_str()),
                "command_hash":selected.map(|selected| selected.exact_command_hash.as_str()),
                "scope_hash":selected.map(|selected| selected.scope_hash.as_str()),
                "selected_authority":selected_authority,
                "spec":spec,
            });
            if matches!(
                selected.and_then(|s| s.rerun),
                Some(RerunWindow::PeerApproval)
            ) {
                let hold = crate::coordinator::current_attention_hold(&tx, attempt, "needs_input")?
                    .filter(|hold| hold.reason == "check_needs_approval")
                    .context(CheckChanged)?;
                authority["peer_approval_hold_id"] = hold.event_id.into();
            }
            match reserve_browser_launch_receipt_in(
                &tx,
                request.launch,
                authority,
                &Utc::now().to_rfc3339(),
            )? {
                BrowserLaunchReservation::Reserved => {}
                BrowserLaunchReservation::Existing(existing) => {
                    return Ok(CheckReservation::Existing(existing));
                }
            }
        }
        tx.commit()?;
        Ok(CheckReservation::Reserved {
            workspace: row.0,
            candidate: row.1,
            snapshot: row.2,
            verified,
        })
    }

    fn candidate_for_launch(
        &self,
        attempt: &str,
        snapshot: &str,
        workspace: &str,
        hash: &str,
    ) -> Result<CandidateFiles> {
        let reader = self.store.independent_reader()?;
        let files = {
            let mut connection = reader.lock()?;
            let db = connection.transaction()?;
            if let Some(reason) = crate::workflow::attempt_checkout_problem(&db, attempt)? {
                bail!("{reason}")
            }
            let raw: String = db.query_row(
                "SELECT s.manifest_json FROM snapshots s JOIN attempts a ON a.id=s.attempt_id
                 JOIN workspaces w ON w.attempt_id=a.id AND w.path=?3 AND w.state='ready'
                 WHERE s.id=?1 AND a.id=?2 AND s.kind='candidate' AND s.complete=1
                   AND s.manifest_hash=?4 AND a.candidate_hash=s.manifest_hash
                   AND (s.workspace_id IS NULL OR s.workspace_id=w.id)
                   AND (s.workspace_hash IS NULL OR s.workspace_hash=s.manifest_hash)",
                params![snapshot, attempt, workspace, hash],
                |r| r.get(0),
            )?;
            let expected: SnapshotManifest = serde_json::from_str(&raw)?;
            if crate::store::json_hash(&expected)? != hash {
                bail!("Frozen candidate manifest changed before launch")
            }
            CandidateFiles::capture(&db, attempt, Path::new(workspace), &expected)?
        };
        self.verify_candidate(snapshot, workspace, hash)?;
        files.verify()?;
        Ok(files)
    }

    fn check_storage(&self, folders: &CheckFolders) -> Result<PathBuf> {
        let workspace = Path::new(&folders.workspace);
        crate::workspace::require_isolated_worktree(&folders.project, workspace)?;
        let checks = crate::workspace::isolated_path(&folders.project, &self.root)?;
        let common = Path::new(
            folders
                .identity
                .strip_prefix("git:")
                .context("The check needs a registered Git project.")?,
        );
        if let Some(expected) = &folders.checkout {
            let current = crate::workspace::checkout_identity_at(&folders.project, common)?;
            if current.to_string() != *expected {
                bail!("The registered project folder changed. Review Project settings.")
            }
        }
        let artifacts = self
            .root
            .parent()
            .context("Missing check storage.")?
            .canonicalize()?;
        if crate::workspace::isolated_path(common, &checks)? != checks
            || crate::workspace::isolated_path(common, workspace)? != workspace
            || checks != artifacts.join("checks")
            || workspace.parent() != Some(artifacts.join("worktrees").as_path())
        {
            bail!("The task workspace or check folder moved. Check the data folder.")
        }
        Ok(checks)
    }

    fn check_directory(
        &self,
        attempt: &str,
        workspace: &str,
        name: &str,
    ) -> Result<CheckDirectory> {
        let folders = check_folders(&*self.store.lock()?, attempt)?;
        if folders.workspace != workspace {
            return Err(CheckChanged.into());
        }
        let checks = self.check_storage(&folders)?;
        std::fs::create_dir_all(&checks)?;
        let path = checks.join(name);
        std::fs::create_dir(&path)?;
        let directory = CheckDirectory::pin(&path)?;
        directory.verify()?;
        Ok(directory)
    }

    fn verify_candidate(&self, snapshot: &str, workspace: &str, hash: &str) -> Result<()> {
        let reader = self.store.independent_reader()?;
        let (manifest, attempt) = {
            let connection = reader.lock()?;
            connection.query_row(
                "SELECT manifest_json,attempt_id FROM snapshots WHERE id=?1 AND manifest_hash=?2",
                params![snapshot, hash],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )?
        };
        let expected: SnapshotManifest = serde_json::from_str(&manifest)?;
        let name = format!("verify-{}", uuid::Uuid::new_v4());
        let temp = self.check_directory(&attempt, workspace, &name)?;
        let (mut observed, _) =
            crate::snapshot::capture_task(&self.store, &attempt, Path::new(workspace), &temp.path)?;
        let binding = crate::review::bind_checkout_delta(&reader, &attempt, &mut observed);
        temp.verify()?;
        std::fs::remove_dir_all(&temp.path)?;
        let observed_hash = binding?;
        if observed_hash != hash || serde_json::to_vec(&observed)? != serde_json::to_vec(&expected)?
        {
            bail!("workspace bytes drifted from exact frozen candidate")
        }
        Ok(())
    }
    fn check_command(
        &self,
        attempt: &str,
        workspace: &str,
        executable: &Path,
        check_root: &Path,
        files: &mut CandidateFiles,
    ) -> Result<Command> {
        let folders = check_folders(&*self.store.lock()?, attempt)?;
        if folders.workspace != workspace
            || check_root.parent() != Some(self.check_storage(&folders)?.as_path())
        {
            return Err(CheckChanged.into());
        }
        files.bind_directory(&folders.project)?;
        files.bind_directory(check_root)?;
        let mut command = if folders.private_setup {
            let mut command =
                crate::workspace::setup::check_command(Path::new(workspace), executable)?;
            configure_check_environment(&mut command, true);
            command
        } else {
            let command = local_check_command(
                Path::new(workspace),
                executable,
                &folders.identity,
                &folders.project,
                check_root,
            )?;
            files.bind_directory(&check_root.join("tmp"))?;
            command
        };
        crate::delivery::close_inherited_descriptors(&mut command)?;
        Ok(command)
    }

    // The low-level process tests seed their own reserved row.
    #[cfg(test)]
    fn spawn_reserved_check(
        &self,
        id: &str,
        suite: &str,
        command: &mut Command,
        schedule_limit: Option<&ScheduledCheckLimit>,
        selected: Option<&SelectedCheckBinding>,
    ) -> Result<(Child, i32, String)> {
        let reader = self.store.admission_connection()?;
        let attempt: String =
            reader.query_row("SELECT attempt_id FROM check_runs WHERE id=?1", [id], |r| {
                r.get(0)
            })?;
        let trip = selected.is_some_and(|binding| {
            !matches!(
                binding.authority,
                SelectedCheckAuthority::SingleAgent(_)
                    | SelectedCheckAuthority::TaskAccess {
                        single_agent: true,
                        ..
                    }
            )
        });
        let verified =
            CheckWorkspace::binding(&reader, &self.store.compatibility_bundles, &attempt, trip)?;
        let handoff = CheckHandoff {
            workspace: &verified,
            files: CandidateFiles::default(),
        };
        self.spawn_bound_check(handoff, id, suite, command, schedule_limit, selected)
    }

    fn spawn_bound_check(
        &self,
        handoff: CheckHandoff<'_>,
        id: &str,
        suite: &str,
        command: &mut Command,
        schedule_limit: Option<&ScheduledCheckLimit>,
        selected: Option<&SelectedCheckBinding>,
    ) -> Result<(Child, i32, String)> {
        let bundles = &self.store.compatibility_bundles;
        let CheckHandoff {
            workspace: verified,
            files,
        } = handoff;
        let boot_identity = crate::supervisor::system_boot_identity()?;
        let mut admission = self.store.admission_connection()?;
        if let Some(limit) = schedule_limit {
            limit.require_runtime()?;
        }
        let (attempt, reservation): (String, String) = admission.query_row(
            &format!(
                "SELECT attempt_id,{MARKER_BINDING} FROM check_runs WHERE id=?1 AND check_id IS ?2"
            ),
            params![id, selected.map(|binding| &binding.check_id)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let read = admission.transaction()?;
        verified.revalidate(&read, bundles, &attempt)?;
        let selection = selected
            .map(|binding| binding.marker_identity(&read, &attempt))
            .transpose()?;
        let inspection = CheckInspection::prepare(
            &read,
            bundles,
            &attempt,
            verified,
            selection.as_ref(),
            selected,
        )?;
        let observed = CheckObservation::read(&read, bundles, &attempt, verified.trip)?;
        if selected
            .and_then(|s| s.observed.as_ref())
            .is_some_and(|prior| !prior.same_obligation(&observed))
        {
            bail!("Selected check changed after reservation")
        }
        let reviewed = selected
            .zip(selection)
            .map(|(binding, row)| -> Result<_> {
                let (spec, inputs) = row.spec()?;
                let cwd = crate::trip::contained_path(Path::new(&row.workspace), &row.cwd, true)?;
                if inputs != binding.inputs_hash || command.get_current_dir() != Some(cwd.as_path())
                {
                    bail!("check inputs or workspace changed before launch")
                }
                let arguments = serde_json::to_string(&spec.arguments)?;
                Ok((row, spec.executable, arguments, spec.suite_version))
            })
            .transpose()?;
        inspection.verify()?;
        read.commit()?;
        // Drop the inspection snapshot before taking the spawn gate.
        #[cfg(test)]
        if let Some(commit) = BEFORE_MARKER.take() {
            commit();
        }
        if let Some((_, executable, _, _)) = &reviewed {
            executable_ready(executable).map_err(|error| anyhow!(error.to_string()))?;
        }
        files.verify()?;
        let connection = self.store.lock()?;
        let tx = admission.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        self.store.cleanup.running()?;
        if let Some(limit) = schedule_limit {
            self.require_schedule_check_in(&tx, limit, true)?;
        }
        if crate::workflow::end::blocks_attempt(&tx, &attempt)? {
            bail!("End prevents launching a check for this task")
        }
        if let Some(reason) = crate::workflow::attempt_checkout_problem(&tx, &attempt)? {
            return Err(CheckWorkspaceRetired {
                reason,
                reservation,
            }
            .into());
        }
        // For a selection, observed.current below already compares the
        // workspace, grant and policy together with the exact reservation.
        if selected.is_none() {
            verified.revalidate(&tx, bundles, &attempt)?;
        }
        if verified.trip {
            crate::trip::require_attempt_ready_state(&tx, &attempt, None)?;
        }
        if checks_held(&tx, &attempt)? {
            return Err(ChecksHeld.into());
        }
        if let Some(binding) = selected {
            if !observed.current(&tx, bundles, &attempt)? {
                bail!("Selected check or workspace changed during preparation")
            }
            let current = binding.marker_identity(&tx, &attempt)?;
            let (prepared, executable, arguments, suite_version) = reviewed
                .as_ref()
                .context("Missing selected command preparation")?;
            let (grant, authorization) = match &binding.authority {
                SelectedCheckAuthority::TaskAccess { grant_id, .. } => (Some(grant_id), None),
                SelectedCheckAuthority::SingleAgent(id) => (None, Some(id)),
                _ => (None, None),
            };
            if &current != prepared || !tx.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM check_runs c JOIN attempts a ON a.id=c.attempt_id
                 JOIN snapshots s ON s.attempt_id=a.id AND s.kind='candidate' AND s.manifest_hash=a.candidate_hash
                 WHERE c.id=?1 AND c.check_id=?2 AND c.candidate_hash=a.candidate_hash AND a.status=?12
                 AND s.complete=1 AND a.phase IN ('checks','awaiting_checks')
                 AND c.selected_check_revision=?3 AND c.inputs_hash=?4
                 AND c.cwd=?5 AND c.executable=?6 AND c.arguments_json=?7 AND c.check_suite_version=?8
                 AND c.acceptance_coverage_json=?9 AND c.status='launch_reserved' AND ({})
                 AND json_extract(c.evidence_json,'$.ownership')='reserved'
                 AND json_extract(c.evidence_json,'$.task_access_grant_id') IS ?10
                 AND json_extract(c.evidence_json,'$.check_authorization_id') IS ?11
                 AND NOT EXISTS(SELECT 1 FROM check_runs rival WHERE rival.attempt_id=a.id
                     AND rival.id!=c.id AND rival.status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))
                 AND c.id=(SELECT last.id FROM check_runs last WHERE last.attempt_id=a.id
                    AND last.check_id=c.check_id AND last.candidate_hash=a.candidate_hash ORDER BY last.rowid DESC LIMIT 1)
                 AND NOT EXISTS(SELECT 1 FROM sessions x JOIN role_generations g ON g.id=x.role_generation_id
                   WHERE g.attempt_id=a.id AND g.role!='manager' AND x.status NOT IN ('exited','launch_failed')))",
                    crate::recovery::CHECK_UNSPAWNED),
                params![id, binding.check_id, binding.selected_revision, binding.inputs_hash,
                    command.get_current_dir().and_then(Path::to_str), executable.to_str(), arguments,
                    suite_version, binding.acceptance_coverage, grant, authorization, binding.launch_status()],
                |r| r.get::<_, bool>(0),
            )? {
                bail!("check reservation changed before launch")
            }
            binding.require_marker_authority(&tx, &attempt, &inspection)?;
            if !verified.trip && !single_agent_check_clear(&tx, &attempt, Some(id))? {
                bail!("Single agent check ownership changed before launch")
            }
        }
        if let Some(binding) = selected.filter(|binding| {
            matches!(
                &binding.authority,
                SelectedCheckAuthority::TaskAccess {
                    single_agent: true,
                    ..
                }
            )
        }) {
            // Single agent acceptance and history both verify the exact
            // authorization at reservation. Bind it to this run only.
            tx.execute(
                        "INSERT INTO workflow_check_authorizations(id,attempt_id,check_id,selected_revision,
                           exact_command_hash,scope_hash,decision,lifetime,created_at,consumed_at)
                         SELECT id,attempt_id,check_id,selected_check_revision,?1,?2,'authorized','once',created_at,?3
                         FROM check_runs WHERE id=?4",
                        params![binding.exact_command_hash,binding.scope_hash,Utc::now().to_rfc3339(),id],
                    )?;
        }
        files.verify()?;
        inspection.verify()?;
        let (marker, marker_binding): (String, String) = tx
            .query_row(
                &format!(
                    "UPDATE check_runs AS c SET launch_state='spawning',launch_boot_identity=?1,
                evidence_json=json_set(evidence_json,'$.capture_incomplete',json('true'))
             WHERE c.id=?2 AND c.status='launch_reserved' AND ({})
               AND c.attempt_id=?3 AND c.suite_name=?4 AND c.check_id IS ?5
             RETURNING evidence_json,{MARKER_BINDING}",
                    crate::recovery::CHECK_UNSPAWNED
                ),
                params![
                    boot_identity,
                    id,
                    attempt,
                    suite,
                    selected.map(|s| &s.check_id)
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .context("check lost its pre-spawn reservation")?;
        let marked = CheckObservation::read(&tx, bundles, &attempt, verified.trip)?;
        if !observed.same_obligation(&marked)
            && !matches!(
                selected.map(|b| &b.authority),
                Some(SelectedCheckAuthority::TaskAccess {
                    single_agent: true,
                    ..
                })
            )
        {
            bail!("Selected check changed while marking launch")
        }
        tx.commit()?;
        #[cfg(test)]
        if let Some(change) = AFTER_MARKER.take() {
            change();
        }
        // A crash or write failure after spawn must leave output ownership
        // unresolved until positive EOF evidence has been saved.
        let check_schedule = |limit: &ScheduledCheckLimit| -> Result<()> {
            self.require_schedule_check_in(&connection, limit, true)?;
            let selected = selected
                .ok_or_else(|| anyhow!("Scheduled checks require exact selected authority"))?;
            let SelectedCheckAuthority::SingleAgent(authorization) = &selected.authority else {
                bail!("Scheduled checks require your approval for this specific run")
            };
            let current =
                single_agent_check_identity(&connection, &limit.attempt, &selected.check_id)?
                    .ok_or_else(|| anyhow!("Scheduled check selection changed before spawn"))?;
            let authorized: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM workflow_check_authorizations auth
                 WHERE auth.id=?1 AND auth.attempt_id=?2 AND auth.check_id=?3 AND auth.decision='authorized'
                   AND auth.selected_revision=?4 AND auth.exact_command_hash=?5 AND auth.scope_hash=?6
                   AND auth.id=(SELECT latest.id FROM workflow_check_authorizations latest
                     WHERE latest.attempt_id=auth.attempt_id AND latest.check_id=auth.check_id
                       AND latest.selected_revision=auth.selected_revision
                       AND latest.exact_command_hash=auth.exact_command_hash AND latest.scope_hash=auth.scope_hash
                     ORDER BY latest.rowid DESC LIMIT 1))",
                params![authorization,limit.attempt,selected.check_id,selected.selected_revision,
                    selected.exact_command_hash,selected.scope_hash], |row| row.get(0),
            )?;
            if !authorized
                || current.selected_revision != selected.selected_revision
                || current.command_hash != selected.exact_command_hash
                || current.scope_hash != selected.scope_hash
            {
                bail!("The scheduled check command, candidate, or your authorization changed before launch")
            }
            limit.require_runtime()?;
            if Instant::now() >= limit.command_deadline {
                bail!("The configured check timeout ended before spawn")
            }
            Ok(())
        };
        let record_refusal = |error: anyhow::Error| -> Result<anyhow::Error> {
            let message = format!("{error:#}");
            connection.execute(
                &format!("UPDATE check_runs AS c SET status='launch_failed',launch_state='proven_nondelivery',
                    launch_boot_identity=NULL,launch_error=?3,finished_at=?4,
                    evidence_json=json_set(json_remove(c.evidence_json,'$.capture_incomplete'),
                        '$.delivery','proven_nondelivery','$.error',?3)
                  WHERE c.id=?1 AND c.launch_boot_identity=?2 AND c.evidence_json=?5
                    AND c.attempt_id=?6 AND c.suite_name=?7 AND c.check_id IS ?8
                    AND {MARKER_BINDING}=?9 AND {OWNED_SPAWN_MARKER}"),
                params![id, boot_identity, message, Utc::now().to_rfc3339(), marker,
                    attempt, suite, selected.map(|s| &s.check_id), marker_binding],
            )?;
            Ok(error)
        };
        if let Err(error) = self.store.cleanup.running()
            .and_then(|_| schedule_limit.map_or(Ok(()), check_schedule))
            .and_then(|_| {
                if let Some(binding) = selected {
                    let current = binding.marker_identity(&connection, &attempt)?;
                    if !marked.current(&connection, bundles, &attempt)?
                        || (!verified.trip && !single_agent_check_clear(&connection, &attempt, Some(id))?)
                        || checks_held(&connection, &attempt)?
                        || crate::workflow::end::blocks_attempt(&connection, &attempt)?
                        || !connection.query_row(
                            &format!("SELECT EXISTS(SELECT 1 FROM check_runs c JOIN attempts a ON a.id=c.attempt_id
                             WHERE c.id=?1 AND c.attempt_id=?2 AND c.check_id=?3 AND c.candidate_hash=a.candidate_hash
                               AND c.selected_check_revision=?4 AND c.launch_boot_identity=?5
                               AND c.evidence_json=?6 AND a.status=?7 AND {OWNED_SPAWN_MARKER})"),
                            params![id, attempt, binding.check_id, current.selected_revision, boot_identity, marker,
                                binding.launch_status()],
                            |r| r.get::<_, bool>(0),
                        )?
                    {
                        bail!("Selected check ownership changed before launch")
                    }
                    binding.require_marker_authority(&connection, &attempt, &inspection)?;
                }
                Ok(())
            })
            .and_then(|_| {
                #[cfg(test)]
                if let Some(change) = BEFORE_FINAL_FILES.take() {
                    change();
                }
                files.verify()
            })
            .and_then(|_| inspection.verify())
            .and_then(|_| {
                if let Some((_, executable, _, _)) = &reviewed {
                    executable_ready(executable).map_err(|error| anyhow!(error.to_string()))?;
                    marked.require_current(&connection, bundles, &attempt)?;
                }
                if let Some(reason) =
                    crate::workflow::attempt_checkout_problem(&connection, &attempt)?
                {
                    return Err(CheckWorkspaceRetired { reason, reservation }.into());
                }
                Ok(())
            })
        {
            return Err(record_refusal(error)?);
        }
        #[cfg(test)]
        SPAWN_ATTEMPTS.set(SPAWN_ATTEMPTS.get() + 1);
        match spawn_check_process(command) {
            Ok((child, pgid)) => Ok((child, pgid, boot_identity)),
            Err(io) => {
                // Unix exec reports ENOENT to the parent before the selected
                // program can run. Keep the marker intact for uncertain errors.
                let missing = io.raw_os_error() == Some(libc::ENOENT);
                let error =
                    anyhow::Error::new(io).context(format!("launch configured check {suite}"));
                if missing {
                    return Err(record_refusal(error)?);
                }
                Err(error)
            }
        }
    }

    fn finish_unspawned(&self, id: &str, status: &str, error: &str) -> Result<()> {
        let mut connection = self.store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        let changed = tx.execute(
            &format!(
                "UPDATE check_runs AS c SET status=?1,launch_state='proven_nondelivery',
                    launch_error=?2,evidence_json=json_set(evidence_json,'$.error',?2,'$.delivery','proven_nondelivery'),
                    finished_at=?3 WHERE c.id=?4 AND c.status='launch_reserved' AND ({})",
                crate::recovery::CHECK_UNSPAWNED
            ),
            params![status, error, now, id],
        )?;
        if changed == 0 {
            let attempt: Option<String> = tx.query_row(
                "UPDATE check_runs SET status='recovery_required',launch_state='delivery_unknown'
                 WHERE id=?1 AND status='launch_reserved' AND (launch_state='reserved'
                    OR (launch_state='spawning' AND check_id IS NOT NULL
                        AND NOT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=check_runs.attempt_id)))
                 RETURNING attempt_id",
                [id], |r| r.get(0),
            ).optional()?;
            if let Some(attempt) = attempt {
                record_check_recovery(
                    &tx,
                    &attempt,
                    &now,
                    serde_json::json!({
                        "check_id":id, "observation":"conflicting_launch_evidence",
                        "replacement_allowed":false,
                    }),
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    fn fail_spawned(
        &self,
        id: &str,
        attempt: &str,
        mut child: Child,
        root_pid: u32,
        pgid: i32,
        start: Option<&str>,
        error: anyhow::Error,
        schedule_limit: Option<&ScheduledCheckLimit>,
    ) -> Result<serde_json::Value> {
        let capture = PendingCapture {
            check_id: id.to_owned(),
            stdout: child
                .stdout
                .take()
                .map(|reader| PipeCapture::new(reader, 0)),
            stderr: child
                .stderr
                .take()
                .map(|reader| PipeCapture::new(reader, 0)),
            completion_error: None,
            unpersisted_processes: Vec::new(),
        };
        self.fail_spawned_retaining(
            id,
            attempt,
            child,
            root_pid,
            pgid,
            start,
            error,
            capture,
            schedule_limit,
            &HashMap::new(),
            || self.process_inventory(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn fail_spawned_retaining(
        &self,
        id: &str,
        attempt: &str,
        mut child: Child,
        root_pid: u32,
        pgid: i32,
        start: Option<&str>,
        error: anyhow::Error,
        mut capture: PendingCapture,
        schedule_limit: Option<&ScheduledCheckLimit>,
        known: &HashMap<u32, String>,
        mut inventory: impl FnMut() -> Result<Vec<ProcessInfo>>,
    ) -> Result<serde_json::Value> {
        if let Some(failed) = error.downcast_ref::<CheckObservationWriteFailed>() {
            capture.unpersisted_processes = failed.processes.clone();
        }
        if let Some(limit) = schedule_limit {
            if let Some(start) = start.filter(|_| known.keys().any(|&pid| pid != root_pid)) {
                let cleanup = (|| -> Result<()> {
                    let inventory = inventory()?;
                    let live = live_known(known, &inventory);
                    self.signal_owned_scheduled_check(
                        id,
                        limit,
                        root_pid,
                        start,
                        pgid,
                        &live,
                        Instant::now() + PROCESS_INSPECTION_TIMEOUT,
                    )
                })();
                if let Err(cleanup_error) = cleanup {
                    tracing::warn!(check_id = %id, %cleanup_error, "Could not stop observed scheduled check processes");
                }
            }
            let detail = format!("{error:#}");
            // Lost inspection or durable identity never falls back to an unbound group kill.
            self.retain_child(child);
            capture.completion_error = Some(detail.clone());
            let processes = capture.unpersisted_processes.clone();
            self.retain_capture(capture);
            let mut connection = self.store.lock()?;
            let mut tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = Utc::now().to_rfc3339();
            let persisted = persist_failed_observations(&mut tx, id, &processes, &now);
            tx.execute("UPDATE check_runs SET status='recovery_required',launch_state='cleanup_unknown',
                launch_error=?2,exit_code=NULL,freshness_state='failed',finished_at=NULL,
                evidence_json=CASE WHEN ?3 THEN json_set(evidence_json,'$.capture_incomplete',json('true'))
                                  ELSE evidence_json END WHERE id=?1",
                params![id, detail, persisted.is_err()])?;
            record_check_recovery(
                &tx,
                attempt,
                &now,
                serde_json::json!({
                    "kind":"configured_check_cleanup_unknown","check_id":id,"reason":detail
                }),
            )?;
            tx.commit()?;
            persisted?;
            return Err(error);
        }
        let result = self.fail_spawned_with_inventory(
            id,
            attempt,
            &mut child,
            root_pid,
            pgid,
            start,
            error,
            known,
            &mut capture.unpersisted_processes,
            inventory,
        );
        if !child.try_wait().is_ok_and(|status| status.is_some()) {
            self.retain_child(child);
        }
        capture.completion_error = result.as_ref().err().map(|error| format!("{error:#}"));
        self.retain_capture(capture);
        result
    }

    fn retain_capture(&self, mut capture: PendingCapture) {
        if let Some(stdout) = &mut capture.stdout {
            stdout.discard_output();
        }
        if let Some(stderr) = &mut capture.stderr {
            stderr.discard_output();
        }
        self.pending_captures
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push_back(capture);
    }

    fn retain_child(&self, child: Child) {
        // Durable check ownership is retained separately; this handle lets the
        // service reap a child that exits after the bounded cleanup interval.
        self.pending_children
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(child);
    }

    pub(crate) fn reap_pending_children(&self) -> Result<()> {
        let reaped = {
            let mut children = self
                .pending_children
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            reap_children_with(&mut children, Child::try_wait)
        };
        let settled = self.settle_pending_captures();
        reaped.and(settled)
    }

    fn settle_pending_captures(&self) -> Result<()> {
        let mut captures = self
            .pending_captures
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut first_error = None;
        // Round-robin ownership with bounded nonblocking reads; no drain thread
        // can wait indefinitely for an escaped or idle output writer.
        for _ in 0..captures.len().min(8) {
            let Some(mut capture) = captures.pop_front() else {
                break;
            };
            let observed = (|| -> Result<bool> {
                if let Some(stdout) = &mut capture.stdout {
                    stdout.read_available()?;
                }
                if let Some(stderr) = &mut capture.stderr {
                    stderr.read_available()?;
                }
                Ok(capture.stdout.as_ref().is_some_and(|stdout| stdout.eof)
                    && capture.stderr.as_ref().is_some_and(|stderr| stderr.eof))
            })();
            // A retained reader also owns an abandoned completion. Repair that
            // reservation even when reading fails, but publish EOF only after
            // both readers positively observed it.
            let settled = self
                .persist_retained_capture(&capture, observed.as_ref().is_ok_and(|eof| *eof))
                .and_then(|settled| observed.map(|_| settled));
            match settled {
                Ok(true) => {}
                Ok(false) => captures.push_back(capture),
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                    captures.push_back(capture);
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn persist_capture_settlement(&self, check_id: &str) -> Result<()> {
        let mut connection = self.store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        record_capture_settlement(&tx, check_id)?;
        tx.commit()?;
        Ok(())
    }

    fn persist_retained_capture(&self, capture: &PendingCapture, eof: bool) -> Result<bool> {
        let mut connection = self.store.lock()?;
        let mut tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (status, attempt): (String, String) = tx.query_row(
            "SELECT status,attempt_id FROM check_runs WHERE id=?1",
            params![capture.check_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let recovery_pending = match status.as_str() {
            "launch_reserved" | "running" | "launch_ambiguous" => {
                let now = Utc::now().to_rfc3339();
                let evidence = serde_json::json!({
                    "capture_incomplete":true,
                    "completion_error":capture.completion_error,
                });
                tx.execute(
                    "UPDATE check_runs SET status='recovery_required',launch_state='cleanup_unknown',
                        exit_code=NULL,finished_at=NULL,freshness_state='failed',
                        evidence_json=json_patch(evidence_json,?1) WHERE id=?2",
                    params![evidence.to_string(),capture.check_id],
                )?;
                record_check_recovery(
                    &tx,
                    &attempt,
                    &now,
                    serde_json::json!({
                        "kind":"configured_check_completion_unknown", "check_id":capture.check_id,
                        "reason":"The check stopped being monitored before its result could be saved. Resolve recovery before continuing.",
                        "evidence":evidence,
                    }),
                )?;
                true
            }
            "recovery_required" => true,
            // Historical supersession and a terminal capture error both leave
            // the reader owner responsible for observing EOF on each stream.
            "finished" | "retry_superseded" | "reconciled_interrupted" | "reconciled_cancelled" => {
                if capture.unpersisted_processes.is_empty() {
                    return Ok(eof);
                }
                false
            }
            _ => bail!("retained check output has unexpected check state {status}"),
        };
        let persisted = persist_failed_observations(
            &mut tx,
            &capture.check_id,
            &capture.unpersisted_processes,
            &Utc::now().to_rfc3339(),
        );
        if recovery_pending && eof && persisted.is_ok() {
            // EOF cannot release recovery until every observed identity is durable.
            record_capture_settlement(&tx, &capture.check_id)?;
        }
        tx.commit()?;
        persisted?;
        Ok(eof)
    }

    fn process_inventory(&self) -> Result<Vec<ProcessInfo>> {
        let mut command = Command::new("/bin/ps");
        command.args(["-axo", "pid=,ppid=,pgid=,lstart="]);
        self.inspect_process(
            &mut command,
            Instant::now() + PROCESS_INSPECTION_TIMEOUT,
            Stage::CheckInventory,
            parse_process_inventory,
        )
    }

    fn start_marker(&self, pid: u32, deadline: Instant) -> Result<String> {
        let mut command = Command::new("/bin/ps");
        command.args(["-o", "lstart=", "-p", &pid.to_string()]);
        self.inspect_process(&mut command, deadline, Stage::CheckPid, |bytes| {
            let marker = canonical_start_marker(&String::from_utf8(bytes)?);
            if marker.is_empty() {
                bail!("cannot observe check PID start identity");
            }
            Ok(marker)
        })
    }

    fn signal_processes(
        &self,
        processes: &[ProcessInfo],
        signal: i32,
        deadline: Instant,
    ) -> Result<()> {
        let mut signal_error = None;
        for process in processes {
            if Instant::now() >= deadline {
                bail!("check process signalling inspection deadline elapsed");
            }
            let current_start = match self.start_marker(process.pid, deadline) {
                Ok(start) => start,
                Err(error) => {
                    signal_error.get_or_insert(error);
                    continue;
                }
            };
            if same_process_start(&current_start, &process.start) {
                let result = unsafe { libc::kill(process.pid as libc::pid_t, signal) };
                if result != 0 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::ESRCH) {
                        signal_error.get_or_insert(error.into());
                    }
                }
            } else {
                Stage::CheckMismatch.start().finish(Outcome::Mismatch);
            }
        }
        signal_error.map_or(Ok(()), Err)
    }

    fn inspect_process<T>(
        &self,
        command: &mut Command,
        deadline: Instant,
        purpose: Stage,
        parse: impl FnOnce(Vec<u8>) -> Result<T>,
    ) -> Result<T> {
        if Instant::now() >= deadline {
            bail!("check process inspection deadline elapsed");
        }
        let scan = purpose.start();
        let result = self
            .inspect_process_output(command, deadline)
            .and_then(parse);
        scan.result(result)
    }

    fn inspect_process_output(&self, command: &mut Command, deadline: Instant) -> Result<Vec<u8>> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("launch check process inspection")?;
        let result = (|| -> Result<Vec<u8>> {
            let stdout = child
                .stdout
                .take()
                .context("process inspection stdout missing")?;
            let mut capture = PipeCapture::new(stdout, PROCESS_INSPECTION_LIMIT);
            let mut status = None;
            loop {
                capture.read_available()?;
                if capture.total > PROCESS_INSPECTION_LIMIT {
                    bail!("check process inspection output exceeded its limit");
                }
                if status.is_none() {
                    status = child.try_wait()?;
                }
                if let Some(status) = status {
                    if !status.success() {
                        bail!("check process inspection failed");
                    }
                    if capture.eof {
                        return Ok(capture.tail.into_iter().collect());
                    }
                }
                if Instant::now() >= deadline {
                    bail!("check process inspection deadline elapsed");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })();
        if result.is_err() {
            let _ = child.kill();
            if !reap_until(&mut child, Instant::now() + INSPECTION_REAP_GRACE).unwrap_or(false) {
                self.retain_child(child);
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn fail_spawned_with_inventory<F>(
        &self,
        id: &str,
        attempt: &str,
        child: &mut Child,
        root_pid: u32,
        pgid: i32,
        start: Option<&str>,
        error: anyhow::Error,
        observed: &HashMap<u32, String>,
        unpersisted: &mut Vec<ProcessInfo>,
        mut inventory: F,
    ) -> Result<serde_json::Value>
    where
        F: FnMut() -> Result<Vec<ProcessInfo>>,
    {
        let recorded = (|| -> Result<(HashMap<u32, String>, bool)> {
            let connection = self.store.lock()?;
            let capture_incomplete = connection.query_row(
                "SELECT COALESCE(json_extract(evidence_json,'$.capture_incomplete'),0)=1
                 FROM check_runs WHERE id=?1",
                params![id],
                |row| row.get(0),
            )?;
            let mut statement = connection
                .prepare("SELECT pid,native_start_marker FROM check_processes WHERE check_id=?1")?;
            let rows = statement
                .query_map(params![id], |row| {
                    Ok((row.get::<_, i64>(0)? as u32, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            Ok((rows, capture_incomplete))
        })();
        let recorded_unknown = recorded.is_err();
        let (mut known, capture_incomplete) = recorded.unwrap_or_default();
        known.extend(observed.iter().map(|(&pid, start)| (pid, start.clone())));
        if let Some(start) = start {
            known.insert(root_pid, start.to_owned());
            let parent = std::process::id();
            if self
                .record_process(id, root_pid, start, pgid, parent)
                .is_err()
            {
                unpersisted.push(ProcessInfo {
                    pid: root_pid,
                    start: start.to_owned(),
                    pgid,
                    ppid: parent,
                });
            }
        }
        let failed_batch = error
            .downcast_ref::<CheckObservationWriteFailed>()
            .is_some();
        let before = inventory();
        let mut observations_persisted = false;
        if let Ok(inventory) = &before {
            observe_descendants(pgid, &mut known, inventory);
            let live = live_known(&known, inventory);
            observations_persisted = self.record_known(id, &known, &live).is_ok();
            let _ = self.signal_processes(
                &live,
                libc::SIGKILL,
                Instant::now() + PROCESS_INSPECTION_TIMEOUT,
            );
            if !observations_persisted {
                unpersisted.extend(live);
            }
        }
        // A rolled-back batch is recovery evidence, not authority to signal the group.
        if !failed_batch {
            let _ = unsafe { libc::killpg(pgid, libc::SIGKILL) };
            let _ = child.kill();
        }
        let reaped = if failed_batch && before.is_err() {
            child.try_wait().is_ok_and(|status| status.is_some())
        } else {
            reap_until(child, Instant::now() + Duration::from_secs(3)).unwrap_or(false)
        };
        let detail = format!("{error:#}");
        let after = inventory();
        let (inventory_state, members) = match after {
            Ok(inventory) => {
                observe_descendants(pgid, &mut known, &inventory);
                let members = inventory
                    .into_iter()
                    .filter(|process| process.pgid == pgid || is_known(&known, process))
                    .collect::<Vec<_>>();
                ("observed", members)
            }
            Err(_) => ("unknown", Vec::new()),
        };
        unpersisted.extend(members.iter().cloned());
        let mut recovery_required = recorded_unknown
            || capture_incomplete
            || !observations_persisted
            || inventory_state == "unknown"
            || !members.is_empty()
            || !reaped;
        let mut connection = self.store.lock()?;
        let mut tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        let launch_boot_identity: Option<String> = tx.query_row(
            "SELECT launch_boot_identity FROM check_runs WHERE id=?1",
            params![id],
            |row| row.get(0),
        )?;
        let recovery_anchor = match (start, launch_boot_identity.as_deref()) {
            (Some(start), Some(boot_identity)) => Some(serde_json::to_string(
                &crate::domain::ProcessGenerationAnchor {
                    pid: root_pid,
                    process_group_id: pgid,
                    native_start_marker: canonical_start_marker(start),
                    boot_identity: boot_identity.to_owned(),
                },
            )?),
            _ => None,
        };
        let persisted = (|| -> Result<()> {
            if !members.is_empty() {
                let fresh = tx.savepoint()?;
                for process in &members {
                    persist_check_process(
                        &fresh,
                        id,
                        process.pid,
                        &process.start,
                        process.pgid,
                        process.ppid,
                        &now,
                    )?;
                }
                fresh.commit()?;
            }
            persist_failed_observations(&mut tx, id, unpersisted, &now)
        })();
        let capture_incomplete = capture_incomplete || persisted.is_err();
        recovery_required |= capture_incomplete;
        let mut evidence = serde_json::json!({
            "error":detail,"root_pid":root_pid,"process_group_id":pgid,
            "pre_cleanup_inventory":if before.is_ok(){"observed"}else{"unknown"},
            "post_cleanup_inventory":inventory_state,"known_members":members.len(),
            "quiescence_verified":!recovery_required,"delivery":"unknown"
        });
        if persisted.is_err() {
            evidence["capture_incomplete"] = true.into();
        }
        tx.execute(
            "UPDATE check_runs SET status=?1,launch_state='delivery_unknown',launch_error=?2,evidence_json=json_patch(evidence_json,?3),
             recovery_root_pid=?4,recovery_process_group_id=?5,recovery_anchor_json=COALESCE(?6,recovery_anchor_json),finished_at=CASE WHEN ?7 THEN NULL ELSE ?8 END WHERE id=?9",
            params![
                if recovery_required { "recovery_required" } else { "launch_ambiguous" },
                &detail,
                evidence.to_string(),
                i64::from(root_pid),
                pgid,
                recovery_anchor,
                recovery_required,
                now,
                id,
            ],
        )?;
        if recovery_required {
            record_check_recovery(
                &tx,
                attempt,
                &now,
                serde_json::json!({"kind":"configured_check_delivery_unknown","check_id":id,"root_pid":root_pid,"process_group_id":pgid,"pre_cleanup_inventory":if before.is_ok(){"observed"}else{"unknown"},"post_cleanup_inventory":inventory_state,"known_members":members.len(),"root_reaped":reaped,"evidence":{"capture_incomplete":capture_incomplete}}),
            )?;
        }
        tx.commit()?;
        persisted?;
        unpersisted.clear();
        Err(error)
    }
    fn finish_capture_failed(&self, id: &str, error: anyhow::Error) -> Result<serde_json::Value> {
        let detail = format!("{error:#}");
        let connection = self.store.lock()?;
        connection.execute(
            "UPDATE check_runs SET status='finished',launch_state='capture_failed',launch_error=?1,
             evidence_json=json_patch(evidence_json,?2),exit_code=NULL,freshness_state='failed',finished_at=?3 WHERE id=?4 AND status='running'",
            params![
                &detail,
                serde_json::json!({"capture_failure":detail,"provider_output_in_database":false})
                    .to_string(),
                Utc::now().to_rfc3339(),
                id
            ],
        )?;
        Err(error.context("check process ended but output capture failed"))
    }
    fn record_process(&self, id: &str, pid: u32, start: &str, pgid: i32, ppid: u32) -> Result<()> {
        let mut connection = self.store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        persist_check_process(&tx, id, pid, start, pgid, ppid, &Utc::now().to_rfc3339())?;
        tx.commit()?;
        Ok(())
    }
    fn record_known(
        &self,
        id: &str,
        known: &HashMap<u32, String>,
        inventory: &[ProcessInfo],
    ) -> Result<()> {
        let mut known = inventory
            .iter()
            .filter(|process| is_known(known, process))
            .peekable();
        if known.peek().is_none() {
            return Ok(());
        }
        let mut connection = self.store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        for process in known {
            persist_check_process(
                &tx,
                id,
                process.pid,
                &process.start,
                process.pgid,
                process.ppid,
                &now,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn record_new_members(
        &self,
        id: &str,
        known: &HashMap<u32, String>,
        inventory: &[ProcessInfo],
        recorded: &mut HashMap<u32, (String, i32, u32)>,
    ) -> Result<()> {
        let new = inventory
            .iter()
            .filter(|process| {
                is_known(known, process)
                    && !recorded
                        .get(&process.pid)
                        .is_some_and(|(start, group, parent)| {
                            same_process_start(start, &process.start)
                                && *group == process.pgid
                                && *parent == process.ppid
                        })
            })
            .cloned()
            .collect::<Vec<_>>();
        if let Err(source) = self.record_known(id, known, &new) {
            return Err(CheckObservationWriteFailed {
                source,
                processes: new,
            }
            .into());
        }
        for process in new {
            recorded.insert(process.pid, (process.start, process.pgid, process.ppid));
        }
        Ok(())
    }

    pub fn active_status(&self) -> Result<Vec<serde_json::Value>> {
        self.reap_pending_children()?;
        // Take the reader snapshot before the Store lock, in settlement order.
        // A terminal row can still have a retained pipe or process observation.
        let mut running = self
            .pending_captures
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(|capture| capture.check_id.clone())
            .collect::<BTreeSet<_>>();
        {
            let connection = self.store.lock()?;
            let mut statement = connection.prepare(
                "SELECT id FROM check_runs WHERE status IN ('launch_reserved','running','recovery_required')",
            )?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            running.extend(rows);
        };
        if running.is_empty() {
            return Ok(Vec::new());
        }
        let inventory = match self.process_inventory() {
            Ok(inventory) => inventory,
            // Recorded runs stay listed so no caller can read this as quiescence.
            Err(error) => {
                let reason = format!("running check process inventory is unknown: {error:#}");
                return Ok(running
                    .into_iter()
                    .map(|id| {
                        serde_json::json!({"check_id":id,"state":"process_inventory_unknown","reason":reason})
                    })
                    .collect());
            }
        };
        let connection = self.store.lock()?;
        let mut result = Vec::new();
        for id in running {
            let mut statement = connection
                .prepare("SELECT pid,native_start_marker FROM check_processes WHERE check_id=?1")?;
            let known = statement
                .query_map(params![id], |row| {
                    Ok((row.get::<_, i64>(0)? as u32, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            let live = live_known(&known, &inventory);
            result.push(serde_json::json!({"check_id":id,"state":if live.is_empty(){"running_process_unknown_or_finishing"}else{"running"},"live_pids":live.iter().map(|p|p.pid).collect::<Vec<_>>() }));
        }
        Ok(result)
    }
    pub(crate) fn interrupt_pending(
        &self,
        progress: &mut CheckInterruptProgress,
    ) -> Result<Vec<String>> {
        let inventory = self.process_inventory()?;
        let connection = self.store.lock()?;
        let mut statement=connection.prepare("SELECT DISTINCT cp.check_id,cp.pid,cp.native_start_marker,cp.process_group_id,cr.launch_boot_identity,cr.recovery_anchor_json FROM check_processes cp JOIN check_runs cr ON cr.id=cp.check_id WHERE cr.status IN ('launch_reserved','running','recovery_required') ORDER BY cp.check_id,cp.pid")?;
        let rows = statement
            .query_map([], |row| {
                Ok(InterruptGeneration {
                    check_id: row.get(0)?,
                    pid: row.get::<_, i64>(1)? as u32,
                    start: row.get(2)?,
                    group: row.get(3)?,
                    launch_boot: row.get(4)?,
                    anchor: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        drop(connection);
        let mut ids = Vec::new();
        let signal_deadline = Instant::now() + PROCESS_INSPECTION_TIMEOUT;
        let mut targets = rows;
        targets.extend(
            progress
                .targets
                .iter()
                .filter(|(target, outcome)| {
                    matches!(outcome, CheckInterruptOutcome::Pending { .. })
                        && !inventory.iter().any(|process| {
                            process.pid == target.pid
                                && same_process_start(&process.start, &target.start)
                        })
                })
                .map(|(target, _)| target.clone())
                .collect::<Vec<_>>(),
        );
        for target in targets {
            let issued = progress.attempt(target.clone(), || {
                match inventory.iter().find(|process| process.pid == target.pid) {
                    None => CheckInterruptOutcome::PositivelyStale,
                    Some(process) if !same_process_start(&process.start, &target.start) => {
                        Stage::CheckMismatch.start().finish(Outcome::Mismatch);
                        CheckInterruptOutcome::PositivelyStale
                    }
                    Some(process) if process.pgid != target.group => {
                        CheckInterruptOutcome::Pending {
                            reason: "check process group changed; recovery must verify ownership"
                                .into(),
                        }
                    }
                    Some(_) => match self.start_marker(target.pid, signal_deadline) {
                        Err(error) => CheckInterruptOutcome::Pending {
                            reason: format!("{error:#}"),
                        },
                        Ok(start) if !same_process_start(&start, &target.start) => {
                            Stage::CheckMismatch.start().finish(Outcome::Mismatch);
                            CheckInterruptOutcome::PositivelyStale
                        }
                        Ok(_) => {
                            if unsafe { libc::kill(target.pid as libc::pid_t, libc::SIGINT) } == 0 {
                                CheckInterruptOutcome::Issued
                            } else {
                                let error = std::io::Error::last_os_error();
                                if error.raw_os_error() == Some(libc::ESRCH) {
                                    CheckInterruptOutcome::PositivelyStale
                                } else {
                                    CheckInterruptOutcome::Pending {
                                        reason: error.to_string(),
                                    }
                                }
                            }
                        }
                    },
                }
            });
            if issued && !ids.contains(&target.check_id) {
                ids.push(target.check_id.clone());
            }
        }
        Ok(ids)
    }
}

#[cfg(test)]
pub(crate) fn assert_partial_drain_interrupt_progress() {
    use std::cell::Cell;
    let mut progress = CheckInterruptProgress::default();
    let target = |id: &str, pid| InterruptGeneration {
        check_id: id.into(),
        pid,
        start: "generation-one".into(),
        group: pid as i32,
        launch_boot: Some("boot-one".into()),
        anchor: Some("exact-anchor".into()),
    };
    let a = target("a", 41);
    let b = target("b", 42);
    let a_signals = Cell::new(0);
    let b_inspections = Cell::new(0);
    let b_signals = Cell::new(0);
    assert!(progress.attempt(a.clone(), || {
        a_signals.set(1);
        CheckInterruptOutcome::Issued
    }));
    assert!(!progress.attempt(b.clone(), || {
        b_inspections.set(b_inspections.get() + 1);
        CheckInterruptOutcome::Pending {
            reason: "start-marker inspection unavailable".into(),
        }
    }));
    assert!(progress.pending());
    assert!(!progress.attempt(a.clone(), || {
        a_signals.set(2);
        CheckInterruptOutcome::Issued
    }));
    assert!(progress.attempt(b.clone(), || {
        b_inspections.set(b_inspections.get() + 1);
        b_signals.set(b_signals.get() + 1);
        CheckInterruptOutcome::Issued
    }));
    assert!(!progress.pending());
    assert!(!progress.attempt(b, || {
        b_signals.set(2);
        CheckInterruptOutcome::Issued
    }));
    assert_eq!(
        (a_signals.get(), b_inspections.get(), b_signals.get()),
        (1, 2, 1)
    );
    let mut replaced = a;
    replaced.start = "generation-two".into();
    assert!(progress.attempt(replaced, || CheckInterruptOutcome::Issued));
}

#[cfg(test)]
pub(crate) use tests::{
    run_interruptible_drain_check, sealed_check, seeded_service as seeded_drain_service, temp_root,
};

pub(crate) fn selected_authorized_on(
    connection: &rusqlite::Connection,
    bundles: &BundleSet,
    attempt: &str,
    check_id: &str,
) -> Result<bool> {
    Ok(trip_selected_authority_on(connection, bundles, attempt, check_id, None)?.is_some())
}

fn trip_selected_authority_on(
    connection: &rusqlite::Connection,
    bundles: &BundleSet,
    attempt: &str,
    check_id: &str,
    expected: Option<&SelectedCheckBinding>,
) -> Result<Option<SelectedCheckAuthority>> {
    let row: Option<(i64,String,Option<String>,Option<String>,Option<String>,String)> = connection.query_row(
            "SELECT a.selected_checks_revision,c.command_kind,c.executable,c.arguments_json,c.shell_command,c.cwd
             FROM attempts a JOIN trip_selected_checks s ON s.attempt_id=a.id AND s.revision=a.selected_checks_revision
             JOIN trip_verification_checks c ON c.id=s.check_id AND c.enabled=1
             WHERE a.id=?1 AND s.check_id=?2 AND s.required=1 AND a.phase='checks' AND a.candidate_hash IS NOT NULL",
            params![attempt,check_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?))
        ).optional()?;
    let Some((revision, kind, executable, arguments, shell, cwd)) = row else {
        return Ok(None);
    };
    if require_local_check(
        executable.as_deref(),
        arguments.as_deref(),
        shell.as_deref(),
    )
    .is_err()
    {
        return Ok(None);
    }
    let candidate: String = connection.query_row(
        "SELECT candidate_hash FROM attempts WHERE id=?1",
        params![attempt],
        |row| row.get(0),
    )?;
    let command_hash = crate::store::json_hash(
        &serde_json::json!({"kind":kind,"executable":executable,"arguments":arguments,"shell":shell,"cwd":cwd}),
    )?;
    let scope_hash = crate::store::json_hash(
        &serde_json::json!({"attempt_id":attempt,"candidate_hash":candidate,"check_id":check_id,"selected_revision":revision,"cwd":cwd}),
    )?;
    if expected.is_some_and(|binding| {
        binding.exact_command_hash != command_hash || binding.scope_hash != scope_hash
    }) {
        return Ok(None);
    }
    selected_check_authority(
        connection,
        bundles,
        attempt,
        check_id,
        revision,
        &command_hash,
        &scope_hash,
        &kind,
        executable.as_deref(),
        &cwd,
    )
}

fn selected_check_authority(
    connection: &rusqlite::Connection,
    bundles: &BundleSet,
    attempt: &str,
    check_id: &str,
    revision: i64,
    command_hash: &str,
    scope_hash: &str,
    kind: &str,
    executable: Option<&str>,
    cwd: &str,
) -> Result<Option<SelectedCheckAuthority>> {
    let exact: Option<(String, String, String, Option<String>, Option<String>)> = connection
        .query_row(
            "SELECT id,decision,lifetime,consumed_at,matching_rule_id FROM trip_check_authorizations
             WHERE attempt_id=?1 AND check_id=?2 AND selected_revision=?3
               AND exact_command_hash=?4 AND scope_hash=?5
             ORDER BY rowid DESC LIMIT 1",
            params![attempt, check_id, revision, command_hash, scope_hash],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    if let Some((id, decision, lifetime, consumed, _)) = exact.as_ref() {
        if decision == "denied" {
            return Ok(None);
        }
        if decision == "approved"
            && (lifetime == "reusable" || (lifetime == "once" && consumed.is_none()))
        {
            return Ok(
                task_access::exact_decision_current(connection, attempt, id)?
                    .then(|| SelectedCheckAuthority::Exact(id.clone())),
            );
        }
        if task_access::withdrawn(connection, attempt)? {
            return Ok(None);
        }
    } else {
        let access = CheckAccess::inspect(connection, bundles, attempt)?;
        if matches!(access, CheckAccess::Stale | CheckAccess::Withdrawn(_)) {
            return Ok(None);
        }
        if let Some(grant_id) = access.grant(false, check_id) {
            return Ok(Some(SelectedCheckAuthority::TaskAccess {
                grant_id: grant_id.to_owned(),
                single_agent: false,
            }));
        }
    }
    let family = match crate::permissions::service_check_family(
        connection, attempt, kind, executable, cwd,
    ) {
        Ok(family) => family,
        Err(_) => return Ok(None),
    };
    Ok(
        crate::permissions::matching_service_check_rule(connection, attempt, &family)?.map(
            |(id, revision)| {
                let origin_authorization_id = exact.and_then(
                    |(authorization_id, decision, lifetime, _, matching_rule_id)| {
                        (decision == "approved"
                            && lifetime == "family"
                            && matching_rule_id.as_deref() == Some(id.as_str()))
                        .then_some(authorization_id)
                    },
                );
                SelectedCheckAuthority::Family {
                    id,
                    revision,
                    origin_authorization_id,
                }
            },
        ),
    )
}

// Ordinary builds retain network access. Protect the linked worktree pointer
// and the shared refs even in descendants that replace their environment.
fn local_check_command(
    root: &Path,
    executable: &Path,
    identity: &str,
    project: &Path,
    check_root: &Path,
) -> Result<Command> {
    crate::workspace::require_isolated_worktree(project, root)?;
    let repository = crate::workspace::inspect(root)?;
    if repository.root != root || repository.identity != identity {
        bail!("Cannot protect Git administration for this check. Review the workspace.")
    }
    let mut command = Command::new("/usr/bin/sandbox-exec");
    configure_check_environment(&mut command, true);
    let mut policy = {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        if !cfg!(target_os = "macos")
            || crate::workspace::isolated_path(project, check_root)? != check_root
            || !Path::new("/usr/bin/sandbox-exec").is_file()
        {
            bail!("Cannot isolate this check. Review the workspace.")
        }
        let scratch = check_root.join("tmp");
        std::fs::DirBuilder::new().mode(0o700).create(&scratch)?;
        let mut bins = Vec::new();
        for bin in [
            "/Applications/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/bin",
            "/Applications/Xcode.app/Contents/Developer/usr/bin",
            "/Library/Developer/CommandLineTools/usr/bin",
        ] {
            let path = Path::new(bin);
            if path.try_exists()? && path.canonicalize()? == path {
                let metadata = path.metadata()?;
                if metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0 {
                    bins.push(path);
                }
            }
        }
        let mut ancestors = std::collections::BTreeSet::new();
        for path in bins.iter().copied().chain([
            root,
            repository.common_directory.as_path(),
            scratch.as_path(),
        ]) {
            ancestors.extend(path.ancestors().skip(1));
        }
        let mut metadata = String::new();
        for path in ancestors {
            metadata.push_str(&format!(" (literal {})", serde_json::to_string(path)?));
        }
        bins.extend([Path::new("/usr/bin"), Path::new("/bin")]);
        command
            .env("PATH", std::env::join_paths(bins)?)
            .env("TMPDIR", &scratch)
            .env("XDG_CACHE_HOME", &scratch)
            .env("CLANG_MODULE_CACHE_PATH", scratch.join("modules"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        format!(
            r#"(version 1)
(deny default)
(import "dyld-support.sb")
(allow process-fork process-exec sysctl-read)
(allow file-read* (literal "/private/var/select/sh") (literal "/var") (subpath {scratch}))
(allow file-read-metadata (literal "/Applications") (literal "/Library")
    (literal "/opt") (literal "/opt/homebrew") {metadata})
(allow file-read* (subpath "/usr") (subpath "/bin") (subpath "/sbin")
    (subpath "/System/Library") (subpath "/Library/Developer")
    (subpath "/Applications/Xcode.app") (subpath "/opt/homebrew/Cellar")
    (literal "/dev/null") (literal "/dev/random") (literal "/dev/urandom")
    (literal "/private/etc/hosts") (literal "/private/etc/resolv.conf")
    (subpath "/private/etc/ssl") (subpath {root}) (subpath {common}))
(deny file-read* (regex #"/([.]ssh|[.]aws|[.]gnupg|[.]config/gh|[.]git-credentials|[.]netrc|Library/Keychains)(/|$)"))
(allow file-write* (subpath {root}) (subpath {scratch}) (literal "/dev/null"))
(allow network-outbound (remote ip "*:*"))
(allow mach-lookup (global-name "com.apple.SystemConfiguration.DNSConfiguration"))
"#,
            root = serde_json::to_string(root)?,
            scratch = serde_json::to_string(&scratch)?,
            common = serde_json::to_string(&repository.common_directory)?,
        )
    };
    policy.push_str(&crate::workspace::git_write_denials(&repository)?);
    command.args(["-p", &policy]).arg(executable);
    Ok(command)
}

fn configure_check_environment(command: &mut Command, isolated_setup: bool) {
    command.env_clear();
    if isolated_setup {
        command.env("PATH", "/usr/bin:/bin");
    } else {
        for (key, value) in std::env::vars_os() {
            let name = key.to_string_lossy();
            if matches!(
                name.as_ref(),
                "HOME"
                    | "PATH"
                    | "SHELL"
                    | "TMPDIR"
                    | "USER"
                    | "LOGNAME"
                    | "LANG"
                    | "TERM"
                    | "SSL_CERT_FILE"
                    | "SSL_CERT_DIR"
            ) || name.starts_with("LC_")
            {
                command.env(key, value);
            }
        }
    }
    // An empty Git protocol list also refuses file transports in child scripts.
    // Ordinary package downloads and loopback do not use this Git policy.
    command
        .envs(crate::providers::SUPERVISED_GIT_ENV)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_0", "/dev/null");
}

fn spawn_check_process(command: &mut Command) -> std::io::Result<(Child, i32)> {
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let child = command.spawn()?;
    // Successful spawn proves the original group was created before exec. A
    // short check can exit before identity inspection finishes, so a later
    // getpgid lookup cannot be required to rediscover this group.
    let pgid = child.id() as i32;
    Ok((child, pgid))
}

fn record_check_recovery(
    tx: &rusqlite::Transaction<'_>,
    attempt: &str,
    now: &str,
    detail: serde_json::Value,
) -> Result<()> {
    tx.execute(
        "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2",
        params![now, attempt],
    )?;
    tx.execute(
        "UPDATE tasks SET attention='needs_recovery',version=version+1,updated_at=?1
        WHERE id=(SELECT task_id FROM attempts WHERE id=?2)
          AND NOT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=?2)",
        params![now, attempt],
    )?;
    tx.execute(
        "UPDATE claims SET state='unknown',updated_at=?1 WHERE attempt_id=?2",
        params![now, attempt],
    )?;
    tx.execute("INSERT INTO recovery_records(id,session_id,attempt_id,state,detail_json,created_at,updated_at) VALUES(?1,NULL,?2,'attention_required',?3,?4,?4)",params![uuid::Uuid::new_v4().to_string(),attempt,detail.to_string(),now])?;
    Ok(())
}

fn record_capture_settlement(tx: &rusqlite::Transaction<'_>, check_id: &str) -> Result<()> {
    let launch_boot: Option<String> = tx.query_row(
        "SELECT launch_boot_identity FROM check_runs WHERE id=?1",
        params![check_id],
        |row| row.get(0),
    )?;
    let settlement = serde_json::json!({
        "source":"retained_output_eof", "check_id":check_id,
        "launch_boot_identity":launch_boot,
        "stdout_eof":true, "stderr_eof":true, "observed_at":Utc::now().to_rfc3339(),
    });
    let changed = tx.execute(
        "UPDATE check_runs SET evidence_json=json_set(evidence_json,'$.capture_settlement',json(?1))
         WHERE id=?2 AND json_extract(evidence_json,'$.capture_incomplete')=1",
        params![settlement.to_string(),check_id],
    )?;
    if changed != 1 {
        bail!("retained check output lost its durable capture marker")
    }
    tx.execute(
        "UPDATE recovery_records SET detail_json=json_set(detail_json,'$.evidence.capture_settlement',json(?1)),updated_at=?2
         WHERE state='attention_required' AND json_extract(detail_json,'$.check_id')=?3",
        params![settlement.to_string(),Utc::now().to_rfc3339(),check_id],
    )?;
    Ok(())
}

fn reap_children_with(
    children: &mut Vec<Child>,
    mut observe: impl FnMut(&mut Child) -> std::io::Result<Option<std::process::ExitStatus>>,
) -> Result<()> {
    let mut index = 0;
    let mut first_error = None;
    while index < children.len() {
        match observe(&mut children[index]) {
            Ok(Some(_)) => {
                children.swap_remove(index);
            }
            Ok(None) => index += 1,
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(anyhow!(error).context(format!(
                        "could not reap retained check child {}",
                        children[index].id()
                    )));
                }
                index += 1;
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn reap_until(child: &mut Child, deadline: Instant) -> Result<bool> {
    loop {
        if child.try_wait()?.is_some() {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct PipeCapture<R> {
    reader: R,
    tail: VecDeque<u8>,
    limit: usize,
    total: usize,
    eof: bool,
    nonblocking: bool,
}

impl<R: Read + AsRawFd> PipeCapture<R> {
    fn new(reader: R, limit: usize) -> Self {
        Self {
            reader,
            tail: VecDeque::new(),
            limit,
            total: 0,
            eof: false,
            nonblocking: false,
        }
    }

    fn read_available(&mut self) -> Result<()> {
        if !self.nonblocking {
            let fd = self.reader.as_raw_fd();
            // Retain the owned reader if configuring it fails, and never read
            // it in blocking mode. A later settlement pass can retry.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            self.nonblocking = true;
        }
        let mut buffer = [0_u8; 16384];
        // A continuously writing child cannot monopolize timeout/ownership checks.
        for _ in 0..64 {
            match self.reader.read(&mut buffer) {
                Ok(0) => {
                    self.eof = true;
                    break;
                }
                Ok(count) => {
                    self.total = self.total.saturating_add(count);
                    if self.limit != 0 {
                        for byte in &buffer[..count] {
                            if self.tail.len() == self.limit {
                                self.tail.pop_front();
                            }
                            self.tail.push_back(*byte);
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn captured(&self) -> Captured {
        Captured {
            text: String::from_utf8_lossy(&self.tail.iter().copied().collect::<Vec<_>>())
                .into_owned(),
            truncated: self.total > self.limit,
        }
    }

    fn discard_output(&mut self) {
        self.tail = VecDeque::new();
        self.limit = 0;
    }
}

fn canonical_start_marker(start: &str) -> String {
    start.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn persist_failed_observations(
    tx: &mut rusqlite::Transaction<'_>,
    id: &str,
    processes: &[ProcessInfo],
    now: &str,
) -> Result<()> {
    if processes.is_empty() {
        return Ok(());
    }
    // Keep recovery held if this retry fails, and preserve any fresher observation.
    let savepoint = tx.savepoint()?;
    {
        let mut insert = savepoint.prepare_cached(
            "INSERT INTO check_processes(check_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
             SELECT ?1,?2,?3,?4,?5,?6 WHERE NOT EXISTS(
               SELECT 1 FROM check_processes WHERE check_id=?1 AND pid=?2 AND native_start_marker=?3)",
        )?;
        for process in processes.iter().rev() {
            insert
                .execute(params![
                    id,
                    process.pid,
                    canonical_start_marker(&process.start),
                    process.pgid,
                    process.ppid,
                    now,
                ])
                .context("preserve check process identity for recovery")?;
        }
    }
    savepoint
        .commit()
        .context("preserve check process observations for recovery")
}

fn persist_check_process(
    tx: &rusqlite::Connection,
    id: &str,
    pid: u32,
    start: &str,
    pgid: i32,
    ppid: u32,
    now: &str,
) -> Result<()> {
    let canonical = canonical_start_marker(start);
    let markers = {
        let mut statement = tx.prepare(
            "SELECT native_start_marker FROM check_processes WHERE check_id=?1 AND pid=?2",
        )?;
        let rows = statement
            .query_map(params![id, i64::from(pid)], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    // Reconcile only this observed generation; a reused PID can retain other starts.
    for marker in markers {
        if marker != canonical && canonical_start_marker(&marker) == canonical {
            tx.execute(
                "DELETE FROM check_processes WHERE check_id=?1 AND pid=?2 AND native_start_marker=?3",
                params![id, i64::from(pid), marker],
            )?;
        }
    }
    tx.execute(
        "INSERT INTO check_processes(check_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
         VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(check_id,pid,native_start_marker) DO UPDATE SET
           process_group_id=excluded.process_group_id,parent_pid=excluded.parent_pid,last_seen_at=excluded.last_seen_at",
        params![id, i64::from(pid), canonical, pgid, i64::from(ppid), now],
    )?;
    Ok(())
}

fn parse_process_inventory(bytes: Vec<u8>) -> Result<Vec<ProcessInfo>> {
    let mut values = Vec::new();
    for line in String::from_utf8(bytes)?
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 8 {
            bail!("check process inventory contained a malformed row")
        }
        let (Ok(pid), Ok(ppid), Ok(pgid)) =
            (fields[0].parse(), fields[1].parse(), fields[2].parse())
        else {
            bail!("check process inventory contained an unparseable identity row")
        };
        values.push(ProcessInfo {
            pid,
            ppid,
            pgid,
            start: fields[3..8].join(" "),
        })
    }
    if values.is_empty() {
        bail!("check process inventory was empty")
    }
    Ok(values)
}
fn is_known(known: &HashMap<u32, String>, process: &ProcessInfo) -> bool {
    known
        .get(&process.pid)
        .is_some_and(|start| same_process_start(start, &process.start))
}
fn observe_descendants(pgid: i32, known: &mut HashMap<u32, String>, inventory: &[ProcessInfo]) {
    let by_pid = inventory
        .iter()
        .map(|process| (process.pid, process))
        .collect::<HashMap<_, _>>();
    let mut changed = true;
    while changed {
        changed = false;
        for process in inventory {
            let parent = by_pid
                .get(&process.ppid)
                .is_some_and(|value| is_known(known, value));
            if (process.pgid == pgid || parent) && !is_known(known, process) {
                known.insert(process.pid, process.start.clone());
                changed = true
            }
        }
    }
}
fn live_known(known: &HashMap<u32, String>, inventory: &[ProcessInfo]) -> Vec<ProcessInfo> {
    inventory
        .iter()
        .filter(|process| is_known(known, process))
        .cloned()
        .collect()
}
fn executable_ready(path: &Path) -> Result<()> {
    use nix::unistd::{access, AccessFlags};
    if !path.is_absolute() {
        bail!("configured check executable must be absolute")
    }
    if !path.is_file() || access(path, AccessFlags::X_OK).is_err() {
        return Err(anyhow::Error::new(CheckFilesUnavailable)
            .context(MissingCheckExecutable(path.display().to_string())));
    }
    Ok(())
}

fn validate_spec(spec: &CheckSpec) -> Result<()> {
    if !(1..=3600).contains(&spec.timeout_seconds) {
        bail!("check timeout must be between 1 and 3600 seconds")
    }
    crate::permissions::validate_check_command(spec.executable.to_str(), &spec.arguments, None)?;
    executable_ready(&spec.executable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::Application;

    pub(crate) struct Cleanup(PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn temp_root(name: &str) -> (PathBuf, Cleanup) {
        let root =
            std::env::temp_dir().join(format!("agentpane-check-{name}-{}", uuid::Uuid::new_v4()));
        (root.clone(), Cleanup(root))
    }

    #[test]
    fn managed_check_child_cannot_push_a_local_ref() -> Result<()> {
        let (root, _cleanup) = temp_root("local-transport");
        std::fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let mut inherited = Command::new("/bin/sh");
        inherited
            .env("SSH_AUTH_SOCK", "fixture")
            .env("AGENTPANE_ROLE_TOKEN", "fixture")
            .env("GIT_ALLOW_PROTOCOL", "file");
        configure_check_environment(&mut inherited, true);
        assert!(inherited.get_envs().all(|(key, value)| match key.to_str() {
            Some("SSH_AUTH_SOCK" | "AGENTPANE_ROLE_TOKEN") => value.is_none(),
            Some("GIT_ALLOW_PROTOCOL") => value.is_some_and(|v| v.is_empty()),
            _ => true,
        }));
        let git = |args: &[&str]| {
            let mut command = Command::new("git");
            configure_check_environment(&mut command, false);
            command.current_dir(&root).args(args).output()
        };
        assert!(git(&["init", "-q", "--template=", "-b", "main", "source"])?
            .status
            .success());
        assert!(git(&["init", "-q", "--bare", "--template=", "target.git"])?
            .status
            .success());
        let message = "Create the local check input";
        assert!(!message.contains(['\n', '\r', ':']));
        assert!(git(&[
            "-C",
            "source",
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-qm",
            message,
        ])?
        .status
        .success());
        let log = git(&["-C", "source", "log", "-1", "--format=%B"])?;
        assert!(log.status.success());
        assert_eq!(String::from_utf8(log.stdout)?.trim_end(), message);

        let repository = crate::workspace::inspect(&root.join("source"))?;
        let worktree = root.join("task");
        crate::workspace::create_detached_worktree(&repository, &worktree, &repository.head)?;
        let original = repository.root.join("untracked.txt");
        std::fs::write(&original, "keep")?;
        assert!(local_check_command(
            &worktree,
            Path::new("/bin/sh"),
            &repository.identity,
            &repository.root,
            &repository.root,
        )
        .is_err());
        assert!(!repository.root.join("tmp").exists());
        std::fs::write(root.join("account-fixture"), "synthetic")?;
        std::fs::write(
            worktree.join("check.sh"),
            "set -eu\n\
             test -z \"${SSH_AUTH_SOCK-}${AGENTPANE_ROLE_TOKEN-}\"\n\
             test -z \"$GIT_ALLOW_PROTOCOL\" && test \"$GIT_PROTOCOL_FROM_USER\" = 0 || exit 4\n\
             test \"$GIT_NO_LAZY_FETCH:$GIT_TERMINAL_PROMPT:$GIT_OPTIONAL_LOCKS\" = 1:0:0\n\
             git rev-parse --verify refs/heads/main > build.txt\n\
             test -s build.txt\n\
             if test \"$3\" = managed; then\n\
             test -z \"${HOME-}\" || exit 5\n\
             if HOME=.. /bin/cat ../account-fixture >/dev/null 2>&1; then exit 6; fi\n\
             if (exec 3>>.git) 2>/dev/null; then exit 2; fi\n\
             test -r ../source/.git/config\n\
             if (exec 3>>../source/.git/config) 2>/dev/null; then exit 7; fi\n\
             if (printf changed >>../source/untracked.txt) 2>/dev/null; then exit 8; fi\n\
             if git update-ref refs/heads/owned HEAD 2>/dev/null; then exit 3; fi\n\
             if test \"$1\" = build; then\n\
             printf 'int answer(void) { return 42; }\\n' | clang -x c -c -o \"$TMPDIR/answer.o\" -\n\
             test -s \"$TMPDIR/answer.o\"\n\
             fi\n\
             fi\n\
             if test \"$1\" = publish; then git push \"$2\" refs/heads/main:refs/heads/review; fi\n",
        )?;
        let remote = format!("file://{}", root.join("target.git").display());
        let pointer = std::fs::read(worktree.join(".git"))?;
        for (provider, action) in [
            (false, "build"),
            (false, "publish"),
            (true, "build"),
            (true, "publish"),
        ] {
            let mut command = if provider {
                let process = crate::providers::ProviderProcess {
                    executable_version: "local-child",
                    provider: crate::domain::Provider::Codex,
                    executable: Path::new("/bin/sh"),
                    arguments: &[],
                    environment: &[
                        ("GIT_ALLOW_PROTOCOL".into(), "file".into()),
                        ("GIT_PROTOCOL_FROM_USER".into(), "1".into()),
                        ("SSH_AUTH_SOCK".into(), "fixture".into()),
                    ],
                    cwd: &worktree,
                    supervision_executable: Path::new("/bin/false"),
                };
                let launch = process.supervised_command(&root.join("anchor"), &[])?;
                assert!(launch.get_env("SSH_AUTH_SOCK").is_none());
                // Only exercise the rebuilt environment here. Native tools check their own policy.
                let mut command = Command::new(process.executable);
                command.env_clear();
                for key in [
                    "PATH",
                    "GIT_ALLOW_PROTOCOL",
                    "GIT_PROTOCOL_FROM_USER",
                    "GIT_NO_LAZY_FETCH",
                    "GIT_TERMINAL_PROMPT",
                    "GIT_OPTIONAL_LOCKS",
                ] {
                    command.env(key, launch.get_env(key).unwrap());
                }
                command
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("LC_ALL", "C");
                command
            } else {
                let check_root = root.join(action);
                std::fs::create_dir(&check_root)?;
                let mut command = local_check_command(
                    &worktree,
                    Path::new("/bin/sh"),
                    &repository.identity,
                    &repository.root,
                    &check_root,
                )?;
                crate::delivery::close_inherited_descriptors(&mut command)?;
                command
            };
            command
                .current_dir(&worktree)
                .args(["check.sh", action, &remote])
                .arg(if provider { "provider" } else { "managed" })
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let (child, _) = spawn_check_process(&mut command)?;
            let result = child.wait_with_output()?;
            if !provider && action == "build" {
                assert!(
                    result.status.success(),
                    "Managed build failed ({}) {}",
                    result.status,
                    String::from_utf8_lossy(&result.stderr[..result.stderr.len().min(320)])
                );
                assert!(root.join("build/tmp/answer.o").is_file());
            } else {
                assert_eq!(result.status.success(), action == "build");
            }
            assert_eq!(std::fs::read(worktree.join(".git"))?, pointer);
            assert_eq!(std::fs::read_to_string(&original)?, "keep");
            assert_eq!(
                std::fs::read_to_string(worktree.join("build.txt"))?.trim(),
                repository.head
            );
            if action == "publish" {
                assert!(String::from_utf8(result.stderr)?.contains("transport 'file' not allowed"));
            }
        }
        assert_eq!(
            git(&[
                "-C",
                "source",
                "show-ref",
                "--verify",
                "--quiet",
                "refs/heads/owned"
            ])?
            .status
            .code(),
            Some(1)
        );
        assert_eq!(
            git(&[
                "-C",
                "target.git",
                "show-ref",
                "--verify",
                "--quiet",
                "refs/heads/review"
            ])?
            .status
            .code(),
            Some(1)
        );
        Ok(())
    }

    fn seeded_check_project(root: &Path, artifacts: PathBuf) -> (Store, CheckService) {
        std::fs::create_dir_all(root).unwrap();
        let store = Store::open(&root.join("state.sqlite3")).unwrap();
        {
            let connection = store.lock().unwrap();
            let now = "2026-01-01T00:00:00Z";
            let root_text = root.to_string_lossy().into_owned();
            let identity_text = root.join("identity").to_string_lossy().into_owned();
            connection.execute(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,queue_paused,created_at,updated_at)
                 VALUES('p','Project',?1,?2,'base',0,?3,?3)",
                params![root_text, identity_text, now],
            ).unwrap();
            connection.execute(
                "INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,lifecycle,created_at,updated_at)
                 VALUES('t','p','Task','check recovery','[]','validation',?1,?1)",
                params![now],
            ).unwrap();
        }
        let supervisor = Supervisor::new(store.clone(), root.join("transcripts"));
        let service = CheckService::new(store.clone(), supervisor, artifacts);
        (store, service)
    }

    fn seed_check_attempt(connection: &rusqlite::Connection) -> Result<()> {
        let now = "2026-01-01T00:00:00Z";
        connection.execute(
            "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,scope_hash,configuration_hash,created_at,updated_at)
             SELECT 'a','t','context','checks',base_revision,1,'running','scope','configuration',?1,?1
             FROM projects WHERE id='p'",
            params![now],
        )?;
        connection.execute(
            "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
             SELECT 'claim','t','a',repository_identity,'running',?1,?1 FROM projects WHERE id='p'",
            params![now],
        )?;
        Ok(())
    }

    pub(crate) fn seeded_service(root: &Path, check_id: &str) -> (Store, CheckService) {
        let (store, service) = seeded_check_project(root, root.join("artifacts"));
        let connection = store.lock().unwrap();
        seed_check_attempt(&connection).unwrap();
        let now = "2026-01-01T00:00:00Z";
        let root_text = root.to_string_lossy().into_owned();
        connection.execute(
            "INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,evidence_json,created_at,suite_name,check_suite_version,launch_state,launch_boot_identity)
             VALUES(?1,'a','candidate','/bin/sh','[]',?2,'launch_reserved',json_object('capture_incomplete',json('true')),?3,'causal',1,'spawning','fixture-boot')",
            params![check_id, root_text, now],
        ).unwrap();
        drop(connection);
        (store, service)
    }

    pub(crate) fn run_interruptible_drain_check(
        service: CheckService,
        root: PathBuf,
        ready: std::sync::mpsc::Sender<()>,
    ) -> Result<serde_json::Value> {
        let mut command = Command::new("/bin/sleep");
        command
            .arg("30")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let reset = service.store.lock()?.execute(
            "UPDATE check_runs SET launch_state='reserved',launch_boot_identity=NULL,
                evidence_json=json_object('ownership','reserved'),freshness_state='reserved'
             WHERE id='held-check' AND status='launch_reserved'",
            [],
        )?;
        assert_eq!(reset, 1);
        let (mut child, pgid, _) =
            service.spawn_reserved_check("held-check", "causal", &mut command, None, None)?;
        let pid = child.id();
        let start = service.start_marker(pid, Instant::now() + PROCESS_INSPECTION_TIMEOUT)?;
        record_current_anchor(&service.store, "held-check", pid, pgid, &start);
        service.record_process("held-check", pid, &start, pgid, std::process::id())?;
        service.store.lock()?.execute(
            "UPDATE check_runs SET status='running',launch_state='started' WHERE id='held-check'",
            [],
        )?;
        let stdout = child.stdout.take().context("fixture stdout missing")?;
        let stderr = child.stderr.take().context("fixture stderr missing")?;
        // The caller owns the real coordinator mutex across this same completion
        // path used by run_selected, including retained output and process proof.
        ready.send(())?;
        service.complete_running_check(
            "held-check".into(),
            "a".into(),
            "causal".into(),
            CheckSpec {
                executable: "/bin/sleep".into(),
                arguments: vec!["30".into()],
                timeout_seconds: 8,
                suite_version: 1,
                cwd: ".".into(),
            },
            None,
            root.to_string_lossy().into_owned(),
            "candidate".into(),
            "unused-snapshot".into(),
            CheckDirectory::pin(&root.canonicalize()?)?,
            pid,
            start,
            pgid,
            child,
            stdout,
            stderr,
            || service.process_inventory(),
        )
    }

    fn spawned_owned_child() -> (Child, u32, i32, String) {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "sleep 30"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            command.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let child = command.spawn().unwrap();
        let root_pid = child.id();
        let start = crate::supervisor::native_start_marker(root_pid).unwrap();
        let pgid = unsafe { libc::getpgid(root_pid as libc::pid_t) };
        assert!(pgid > 0);
        (child, root_pid, pgid, start)
    }

    fn record_current_anchor(store: &Store, check_id: &str, pid: u32, pgid: i32, start: &str) {
        let boot = crate::supervisor::system_boot_identity().unwrap();
        let anchor = crate::domain::ProcessGenerationAnchor {
            pid,
            process_group_id: pgid,
            native_start_marker: start.to_owned(),
            boot_identity: boot.clone(),
        };
        store.lock().unwrap().execute(
            "UPDATE check_runs SET launch_boot_identity=?1,recovery_root_pid=?2,recovery_process_group_id=?3,recovery_anchor_json=?4 WHERE id=?5",
            params![boot,i64::from(pid),pgid,serde_json::to_string(&anchor).unwrap(),check_id],
        ).unwrap();
    }

    fn recovery_command(store: &Store, check_id: &str) -> crate::domain::HumanCommand {
        let (recovery_id, version) = store.lock().unwrap().query_row(
            "SELECT r.id,t.version FROM recovery_records r JOIN attempts a ON a.id=r.attempt_id
             JOIN tasks t ON t.id=a.task_id WHERE json_extract(r.detail_json,'$.check_id')=?1 AND r.state='attention_required'",
            params![check_id],
            |row| Ok((row.get(0)?,row.get(1)?)),
        ).unwrap();
        crate::domain::HumanCommand::ResolveRecovery {
            operation_id: uuid::Uuid::new_v4().to_string(),
            task_id: "t".into(),
            attempt_id: "a".into(),
            recovery_id,
            session_id: None,
            expected_version: version,
            decision: "confirm_quiescent".into(),
            evidence: "Checked the stopped check".into(),
        }
    }

    fn durable_recovery_state(
        store: &Store,
        check_id: &str,
    ) -> (String, String, String, String, String, i64) {
        store
            .lock()
            .unwrap()
            .query_row(
                "SELECT cr.status,cr.launch_state,a.status,t.attention,c.state,
                    (SELECT COUNT(*) FROM recovery_records r
                     WHERE r.attempt_id=a.id AND r.state='attention_required')
             FROM check_runs cr JOIN attempts a ON a.id=cr.attempt_id
             JOIN tasks t ON t.id=a.task_id JOIN claims c ON c.attempt_id=a.id
             WHERE cr.id=?1",
                params![check_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .unwrap()
    }

    fn missing_check_tool(name: &str) -> Result<(PathBuf, PathBuf, Cleanup)> {
        let (root, cleanup) = temp_root(name);
        std::fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        // The managed child can use this path without changing the reviewed input files.
        let program = root.join("instance/artifacts/worktrees/a/check-tool.tmp");
        Ok((root, program, cleanup))
    }

    #[test]
    fn configured_executable_wait_preserves_permission_and_other_work() -> Result<()> {
        for (single, empty) in [(false, true), (false, false), (true, true), (true, false)] {
            let (root, program, _cleanup) = missing_check_tool("missing-executable")?;
            let inputs = if empty { "[]" } else { r#"["input"]"# };
            let app = sealed_command(
                &root,
                single,
                program.to_str().unwrap(),
                "[]",
                inputs,
                "once",
            )?;
            let db = app.store.admission_connection()?;
            let direct = if single {
                app.checks.run_single_agent_check("a", "local")
            } else {
                app.checks.run_selected("a", "local")
            };
            assert!(direct.unwrap_err().is::<CheckFilesUnavailable>());
            let restored = program.clone();
            crate::coordinator::BEFORE_CHECK_HOLD.set(Some(Box::new(move || {
                std::os::unix::fs::symlink("/usr/bin/false", restored).unwrap();
            })));
            let stale = crate::coordinator::tick(&app)?;
            assert!(
                crate::coordinator::BEFORE_CHECK_HOLD.take().is_none(),
                "{stale}"
            );
            assert_eq!(check_counts(&db)?, (0, 0, 0, 0));
            std::fs::remove_file(&program)?;
            let held = crate::coordinator::tick(&app)?;
            assert_eq!(held["action"], "held", "{held}");
            let wait = || {
                db.query_row(
                    "SELECT e.id,t.version,coalesce(json_extract(e.detail_json,'$.message'),
                    json_extract(e.detail_json,'$.reason')) FROM audit_events e
                 JOIN attempts a ON a.id=e.entity_id JOIN tasks t ON t.id=a.task_id
                 WHERE a.id='a' AND a.status='needs_input'
                   AND e.event_code IN ('attempt.attention.changed','single_agent.attempt.held')
                 ORDER BY e.rowid DESC LIMIT 1",
                    [],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
            };
            let original = wait()?;
            assert!(original.2.contains("check-tool"), "{original:?}");
            std::fs::write(&program, b"not executable")?;
            for _ in 0..2 {
                crate::coordinator::tick(&app)?;
                assert_eq!(wait()?, original);
            }
            db.execute_batch(
                "UPDATE tasks SET lifecycle='in_progress' WHERE id='b';
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                 VALUES('peer','b','peer','planning','base',1,'held','now','now');
                 INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
                 VALUES('next','peer','run_next','requested',1,'{}','now','now');",
            )?;
            let peer = crate::coordinator::tick(&app)?;
            assert_eq!(peer["action"], "one_step_enabled", "{peer}");
            assert_eq!(peer["attempt_id"], "peer");
            assert_eq!(wait()?, original);
            assert_eq!(check_counts(&db)?, (0, 0, 0, 0));
            assert_eq!(SPAWN_ATTEMPTS.get(), 0);
            db.execute("UPDATE attempts SET status='held' WHERE id='peer'", [])?;
            std::fs::remove_file(&program)?;
            std::os::unix::fs::symlink("/usr/bin/false", &program)?;
            if !single && !empty {
                decide_selected(&app, false, "deny-before-release", false, "once")?;
                let denied = crate::coordinator::tick(&app)?;
                assert_eq!(denied["reason"], "check_needs_approval", "{denied}");
                let permission = wait()?;
                assert_ne!(permission.0, original.0);
                assert_eq!(permission.1, original.1 + 1);
                assert!(permission.2.contains("approval"));
                assert!(!app.checks.selected_authorized("a", "local")?);
                crate::coordinator::tick(&app)?;
                assert_eq!(wait()?, permission);
                assert_eq!(check_counts(&db)?, (0, 0, 0, 0));
                decide_selected(&app, false, "approve-restored", true, "once")?;
            }
            let released = crate::coordinator::tick(&app)?;
            assert_eq!(
                released["action"], "check_approval_hold_released",
                "{released}"
            );
            assert_eq!(check_counts(&db)?, (0, 0, 0, 0));
            let result = crate::coordinator::tick(&app)?;
            assert_eq!(result["result"]["exit_code"], 1, "{result}");
            crate::coordinator::tick(&app)?;
            assert_eq!(check_counts(&db)?, (1, 1, 0, 0));
            assert_eq!(SPAWN_ATTEMPTS.get(), 1);
        }
        Ok(())
    }

    #[test]
    fn restored_executable_revalidates_held_full_access_before_launch() -> Result<()> {
        for change in ["unchanged", "scope", "denied", "revoked"] {
            let (root, program, _cleanup) = missing_check_tool("restore-full-access")?;
            let app = sealed_check(&root, false, program.to_str().unwrap(), "task")?;
            let db = app.store.admission_connection()?;
            let held = crate::coordinator::tick(&app)?;
            assert_eq!(held["reason"], "check_files_unavailable", "{held}");
            assert!(!app.checks.selected_authorized("a", "local")?);
            let view = crate::workflow::state(&app.store)?;
            let local = view
                .trip_task_verification
                .iter()
                .find(|s| s["check_id"] == "local")
                .unwrap();
            assert_eq!(local["authorization"]["action_state"], "inactive");
            assert_eq!(local["authorization"]["authorized"], false);
            crate::coordinator::tick(&app)?;
            assert_eq!(check_counts(&db)?, (0, 0, 0, 0));
            std::os::unix::fs::symlink("/usr/bin/false", &program)?;
            match change {
                "scope" => {
                    db.execute("UPDATE task_access_grants SET scope_hash='changed'", [])?;
                }
                "denied" => {
                    decide_selected(&app, false, "deny-restored", false, "once")?;
                }
                "revoked" => {
                    db.execute("UPDATE task_access_grants SET state='revoked'", [])?;
                }
                _ => {}
            }
            let restored = crate::coordinator::tick(&app)?;
            if change == "unchanged" {
                assert_eq!(
                    restored["action"], "check_approval_hold_released",
                    "{restored}"
                );
                assert_eq!(
                    task_access::grant_id_in(&db, "a")?.as_deref(),
                    Some("grant")
                );
                let workspace = crate::workflow::desktop_workspace(&app.store, "fixture", "boot")?;
                assert!(!workspace["notification_waits"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|wait| wait["task_id"] == "t" && wait["kind"] == "review"));
                assert_eq!(crate::coordinator::tick(&app)?["result"]["exit_code"], 1);
                assert_eq!(
                    db.query_row(
                        "SELECT count(*) FROM audit_events WHERE entity_id='a'
                     AND json_extract(detail_json,'$.reason')='check_needs_approval'",
                        [],
                        |r| r.get::<_, i64>(0)
                    )?,
                    0
                );
            } else {
                assert_ne!(
                    restored["action"], "check_approval_hold_released",
                    "{restored}"
                );
            }
            crate::coordinator::tick(&app)?;
            let expected = i64::from(change == "unchanged");
            assert_eq!(check_counts(&db)?, (expected, 0, 0, 0), "{change}");
            assert_eq!(SPAWN_ATTEMPTS.get(), expected as usize);
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM audit_events e JOIN check_runs c ON c.id=e.operation_id
                 WHERE e.event_code='task_access.check_reserved' AND e.entity_id='a'
                   AND json_extract(e.detail_json,'$.grant_id')='grant'
                   AND json_extract(e.detail_json,'$.check_run_id')=c.id
                   AND json_extract(c.evidence_json,'$.task_access_grant_id')='grant'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn restored_executable_waits_for_the_first_permission_without_repeating_the_alert() -> Result<()>
    {
        let (root, program, _cleanup) = missing_check_tool("restore-before-permission")?;
        let app = sealed_check(&root, false, program.to_str().unwrap(), "missing")?;
        let db = app.store.admission_connection()?;
        let hold = || -> Result<(String, i64, serde_json::Value)> {
            let event = crate::coordinator::current_attention_hold(&db, "a", "needs_input")?
                .context("Missing current check hold")?;
            let version =
                db.query_row("SELECT version FROM tasks WHERE id='t'", [], |r| r.get(0))?;
            let state = crate::workflow::desktop_workspace(&app.store, "fixture", "boot")?;
            let waits: Vec<_> = state["notification_waits"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|w| w["task_id"] == "t")
                .collect();
            assert_eq!(waits.len(), 1, "{waits:?}");
            Ok((event.event_id, version, (*waits[0]).clone()))
        };
        assert_eq!(
            crate::coordinator::tick(&app)?["reason"],
            "check_files_unavailable"
        );
        let missing = hold()?;
        assert_eq!(missing.2["kind"], "blocker");
        std::os::unix::fs::symlink("/usr/bin/false", &program)?;
        assert_eq!(
            crate::coordinator::tick(&app)?["reason"],
            "check_needs_approval"
        );
        let restored = hold()?;
        assert_ne!(missing.0, restored.0);
        assert_eq!(restored.1, missing.1 + 1);
        assert_eq!(restored.2["kind"], "review");
        for _ in 0..2 {
            crate::coordinator::tick(&app)?;
            assert_eq!(hold()?, restored);
            assert_eq!(check_counts(&db)?, (0, 0, 0, 0));
            assert_eq!(SPAWN_ATTEMPTS.get(), 0);
        }
        decide_selected(&app, false, "approve-restored", true, "once")?;
        assert_eq!(
            crate::coordinator::tick(&app)?["action"],
            "check_approval_hold_released"
        );
        assert_eq!(crate::coordinator::tick(&app)?["result"]["exit_code"], 1);
        crate::coordinator::tick(&app)?;
        assert_eq!(check_counts(&db)?, (1, 1, 0, 0));
        assert_eq!(SPAWN_ATTEMPTS.get(), 1);
        Ok(())
    }

    #[test]
    fn loss_of_the_executable_keeps_the_reservation_boundary() -> Result<()> {
        for single in [false, true] {
            let (root, _cleanup) = temp_root("executable-loss");
            std::fs::create_dir(&root)?;
            let program = root.join("check-tool");
            std::os::unix::fs::symlink("/usr/bin/true", &program)?;
            let app = sealed_check(&root, single, program.to_str().unwrap(), "once")?;
            let db = app.store.admission_connection()?;
            let run = || {
                if single {
                    app.checks.run_single_agent_check("a", "local")
                } else {
                    app.checks.run_selected("a", "local")
                }
            };
            let before = program.clone();
            BEFORE_CHECK_RESERVE.set(Some(Box::new(move || {
                std::fs::remove_file(before).unwrap()
            })));
            assert!(run().unwrap_err().is::<CheckFilesUnavailable>());
            assert_eq!(check_counts(&db)?, (0, 0, 0, 0));
            std::os::unix::fs::symlink("/usr/bin/true", &program)?;
            BEFORE_MARKER.set(Some(Box::new(move || {
                std::fs::remove_file(program).unwrap()
            })));
            let failure = run().unwrap_err();
            let launch = failure
                .downcast_ref::<CheckLaunchError>()
                .context("Missing launch refusal")?;
            assert!(db.query_row(
                &format!(
                    "SELECT ({TERMINAL_REFUSAL}) AND ({}) FROM check_runs c WHERE c.id=?1",
                    crate::recovery::CHECK_UNSPAWNED
                ),
                [&launch.0],
                |r| r.get::<_, bool>(0)
            )?);
            assert_eq!(check_counts(&db)?, (1, 1, 0, 0));
            assert_eq!(SPAWN_ATTEMPTS.get(), 0);
        }
        Ok(())
    }

    #[test]
    fn authorized_pass_before_tick_supersedes_a_failure_after_clock_rollback() -> Result<()> {
        let (root, _cleanup) = temp_root("effective-receipt");
        let app = sealed_checks(
            &root,
            false,
            "/bin/sh",
            r#"["-c","test -d check-ready"]"#,
            r#"["input"]"#,
            "once",
            FixtureChecks::WithPeer {
                id: "next",
                selected: false,
            },
        )?;
        let db = app.store.admission_connection()?;
        let first = app.checks.run_selected("a", "local")?;
        let failure = first["check_id"].as_str().unwrap();
        let hash = first["candidate_hash"].as_str().unwrap();
        assert_eq!(first["exit_code"], 1, "{first}");
        assert_eq!(retry_run(&db, "a")?, Some((failure.to_owned(), false)));
        db.execute(
            "UPDATE check_runs SET created_at='2099-01-01T00:00:00Z',
            finished_at='2099-01-01T00:00:01Z' WHERE id=?1",
            [failure],
        )?;
        // The directory changes the outcome without changing candidate files.
        let ready = app.paths.artifacts.join("worktrees/a/check-ready");
        std::fs::create_dir(&ready)?;
        decide_selected(&app, false, "approve-second", true, "once")?;
        let pass = app.checks.run_selected("a", "local")?;
        std::fs::remove_dir(ready)?;
        assert_eq!(pass["passed"], true, "{pass}");
        let app = reopen_check(app)?;
        assert!(trip_checks_passed(&db, "a", hash)?);
        assert!(retry_run(&db, "a")?.is_none());
        let mut peer = app.store.admission_connection()?;
        let state = crate::workflow::state(&app.store)?;
        let current = state
            .trip_task_verification
            .iter()
            .find(|row| row["check_id"] == "local")
            .unwrap();
        assert_eq!(current["latest_run"]["id"], pass["check_id"]);
        assert_eq!(current["authorization"]["action_state"], "current_receipt");
        let passed_id = pass["check_id"].as_str().unwrap();
        let inputs: String = db.query_row(
            "SELECT inputs_hash FROM check_runs WHERE id=?1",
            [passed_id],
            |r| r.get(0),
        )?;
        db.execute(
            "UPDATE check_runs SET inputs_hash=NULL WHERE id=?1",
            [passed_id],
        )?;
        assert!(settled_check(&db, "a", hash, passed_id)?);
        assert!(!trip_checks_passed(&db, "a", hash)?);
        assert_eq!(next_trip_check(&db, "a", hash)?.as_deref(), Some("local"));
        assert_eq!(
            crate::coordinator::selected_check_tick(&db, &app.store.compatibility_bundles, "a")?,
            "incomplete"
        );
        assert_eq!(retry_run(&db, "a")?, Some((passed_id.into(), false)));
        let incomplete = crate::workflow::state(&app.store)?;
        let local = incomplete
            .trip_task_verification
            .iter()
            .find(|r| r["check_id"] == "local")
            .unwrap();
        assert_eq!(local["latest_run"]["id"], passed_id);
        assert_eq!(local["latest_run"]["settled"], true);
        assert_eq!(local["latest_run"]["passed"], false);
        assert_eq!(local["authorization"]["action_state"], "inactive");
        let held = crate::coordinator::tick(&app)?;
        assert_eq!(held["status"], "incomplete", "{held}");
        crate::coordinator::tick(&app)?;
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM audit_events WHERE event_code='attempt.attention.changed'
               AND json_extract(detail_json,'$.reason')='check_evidence_incomplete'
               AND json_extract(detail_json,'$.check_run_id')=?1",
                [passed_id],
                |row| row.get::<_, i64>(0)
            )?,
            1
        );
        assert!(retry_check(&app).is_err());
        assert_eq!(check_counts(&db)?, (2, 2, 0, 0));
        assert_eq!(SPAWN_ATTEMPTS.get(), 2);
        db.execute(
            "UPDATE check_runs SET inputs_hash=?1 WHERE id=?2",
            params![inputs, passed_id],
        )?;
        assert!(!restored_trip_pass(&db, "a", hash, "local", failure)?);
        let released = crate::coordinator::tick(&app)?;
        assert_eq!(released["reason"], "check_inputs_restored", "{released}");
        assert!(trip_checks_passed(&db, "a", hash)?);
        let restored = crate::workflow::state(&app.store)?;
        assert!(restored
            .trip_task_verification
            .iter()
            .any(|r| r["latest_run"]["id"] == passed_id
                && r["authorization"]["action_state"] == "current_receipt"));
        let workspace = crate::workflow::desktop_workspace(&app.store, "fixture", "boot")?;
        assert!(!workspace["notification_waits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|wait| wait["kind"] == "blocker"));
        let tx = peer.transaction()?;
        assert!(apply_retry(&tx, "a", Some(failure)).is_err());
        tx.rollback()?;
        db.execute("INSERT INTO trip_selected_checks(attempt_id,revision,check_id,selected_by_generation_id,created_at)
                    VALUES('a',1,'next','manager','now')", [])?;
        let tick = crate::coordinator::tick(&app)?;
        assert_eq!(
            tick["reason"], "selected_check_requires_service_permission",
            "{tick}"
        );
        assert_eq!(tick["check_id"], "next");
        assert_eq!(check_counts(&db)?, (2, 2, 0, 0));
        assert_eq!(SPAWN_ATTEMPTS.get(), 2);
        // A newer failing result wins even if the two wall times are equal.
        db.execute("INSERT INTO check_runs(id,attempt_id,candidate_hash,check_id,selected_check_revision,
               executable,arguments_json,cwd,status,launch_state,exit_code,freshness_state,created_at,finished_at)
             SELECT 'later',attempt_id,candidate_hash,check_id,selected_check_revision,executable,arguments_json,
               cwd,status,launch_state,1,freshness_state,created_at,finished_at FROM check_runs WHERE id=?1",
            [pass["check_id"].as_str().unwrap()])?;
        assert_eq!(retry_run(&db, "a")?, Some(("later".into(), false)));
        assert_eq!(next_trip_check(&db, "a", hash)?.as_deref(), Some("local"));
        Ok(())
    }

    #[test]
    fn missing_inner_shell_tool_is_an_executed_failure() -> Result<()> {
        let (root, _cleanup) = temp_root("inner-tool");
        let app = sealed_checks(
            &root,
            false,
            "/usr/bin/true",
            "[]",
            r#"["input"]"#,
            "once",
            FixtureChecks::ExactShell,
        )?;
        let db = app.store.admission_connection()?;
        let result = app.checks.run_selected("a", "local")?;
        assert_eq!(result["exit_code"], 127, "{result}");
        assert_eq!(check_counts(&db)?, (1, 1, 0, 0));
        assert_eq!(SPAWN_ATTEMPTS.get(), 1);
        assert_eq!(
            retry_run(&db, "a")?,
            Some((result["check_id"].as_str().unwrap().into(), false))
        );
        Ok(())
    }

    fn with_peer_check(
        root: &Path,
        executable: &str,
        arguments: &str,
        lifetime: &str,
    ) -> Result<Application> {
        sealed_checks(
            root,
            false,
            executable,
            arguments,
            r#"["input"]"#,
            lifetime,
            FixtureChecks::WithPeer {
                id: "peer",
                selected: true,
            },
        )
    }

    #[test]
    fn desktop_rerun_requires_the_reviewed_pass_once_per_operation() -> Result<()> {
        for lifetime in ["once", "reusable", "family"] {
            let (root, _cleanup) = temp_root("bound-rerun");
            let app = with_peer_check(&root, "/usr/bin/true", "[]", lifetime)?;
            let db = app.store.admission_connection()?;
            let first = app.checks.run_selected("a", "local")?;
            assert_eq!(first["passed"], true, "{first}");
            let prior = first["check_id"].as_str().unwrap();
            let candidate = first["candidate_hash"].as_str().unwrap();
            let tick = crate::coordinator::tick(&app)?;
            assert_eq!(
                tick["reason"], "selected_check_requires_service_permission",
                "{tick}"
            );
            assert_eq!(tick["check_id"], "peer");
            let hold_id = || -> Result<String> {
                Ok(
                    crate::coordinator::current_attention_hold(&db, "a", "needs_input")?
                        .context("Missing peer approval wait")?
                        .event_id,
                )
            };
            let peer_hold = hold_id()?;
            let refresh = |app: &Application| -> Result<serde_json::Value> {
                Ok(crate::workflow::state(&app.store)?
                    .trip_task_verification
                    .into_iter()
                    .find(|row| row["check_id"] == "local")
                    .context("Missing local check")?)
            };
            let desktop = |app: &Application, op: &str| {
                crate::server::desktop::dispatch(app, &[], crate::control::DesktopRequest {
                    incarnation: app.service_boot_id().into(),
                    method: "POST".into(),
                    path: "/api/operation".into(),
                    body: serde_json::json!({"kind":"check_run","operation_id":op,"attempt_id":"a",
                        "check_id":"local","expected_candidate_hash":candidate,"prior_run_id":prior,
                        "selected_revision":1}),
                }).status()
            };
            let repeat = |app: &Application, op: &str, id: &str, revision: i64| {
                app.checks.run_selected_request(
                    op,
                    "a",
                    "local",
                    Some(candidate),
                    Some((id, revision)),
                )
            };
            if lifetime == "once" {
                assert!(!desktop(&app, "spent").is_success());
                decide_selected(&app, false, "approve-again", true, "once")?;
            }
            crate::coordinator::tick(&app)?;
            let selection = refresh(&app)?;
            assert_eq!(selection["latest_run"]["id"], prior);
            assert_eq!(selection["authorization"]["authorized"], true);
            assert_eq!(selection["authorization"]["rerun_available"], true);
            assert_eq!(selection["authorization"]["peer_approval_pending"], true);
            assert_eq!(hold_id()?, peer_hold);
            let writer = app.store.admission_connection()?;
            BEFORE_CHECK_RESERVE.set(Some(Box::new(move || {
                writer.execute("INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
                    VALUES('safety','a','attention_required','{}','now','now')", []).unwrap();
            })));
            assert!(!desktop(&app, "safety").is_success());
            assert!(BEFORE_CHECK_RESERVE.take().is_none());
            assert_eq!(refresh(&app)?["authorization"]["rerun_available"], false);
            db.execute(
                "UPDATE recovery_records SET state='resolved_retry' WHERE id='safety'",
                [],
            )?;
            assert_eq!(hold_id()?, peer_hold);
            assert!(app.checks.run_selected("a", "local").is_err());
            assert!(repeat(&app, "stale", "old", 1).is_err());
            assert!(repeat(&app, "revision", prior, 2).is_err());
            let rejected = repeat(&app, "stale", "old", 1)?;
            assert_eq!(rejected["proven_nondelivery"], true);
            assert_eq!(rejected["prior_run_id"], "old");
            assert_eq!(rejected["selected_check_id"], "local");
            assert!(repeat(&app, "stale", prior, 1).is_err());
            let mut automatic =
                CheckObservation::read(&db, &app.store.compatibility_bundles, "a", true)?;
            automatic.bind_inputs(&db, "a", "local")?;
            assert!(app.checks.run_observed("a", "local", &automatic).is_err());
            assert_eq!(SPAWN_ATTEMPTS.get(), 1);
            let (send, done) = std::sync::mpsc::channel();
            BACKGROUND_FINISHED.set(Some(send));
            assert!(desktop(&app, "again").is_success());
            assert!(desktop(&app, "again").is_success());
            let result = repeat(&app, "again", prior, 1)?;
            assert_eq!(result["operation_id"], "again");
            assert_eq!(result["prior_run_id"], prior);
            assert_eq!(result["selected_revision"], 1);
            assert_ne!(result["check_id"], prior);
            assert_eq!(repeat(&app, "again", prior, 1)?, result);
            assert!(repeat(&app, "competing", prior, 1).is_err());
            done.recv_timeout(Duration::from_secs(15))?;
            let app = reopen_check(app)?;
            assert!(desktop(&app, "again").is_success());
            assert_eq!(repeat(&app, "again", prior, 1)?, result);
            assert!(repeat(&app, "again", "changed", 1).is_err());
            assert!(repeat(&app, "stale-after-restart", prior, 1).is_err());
            assert_eq!(SPAWN_ATTEMPTS.get(), 2);
            assert_eq!(
                check_counts(&db)?,
                (
                    2,
                    if lifetime == "once" { 2 } else { 0 },
                    if lifetime == "family" { 2 } else { 0 },
                    0
                )
            );
            assert_eq!(
                next_trip_check(&db, "a", candidate)?.as_deref(),
                Some("peer")
            );
            assert!(!app.checks.selected_authorized("a", "peer")?);
            crate::coordinator::tick(&app)?;
            assert_eq!(hold_id()?, peer_hold);
            assert_eq!(refresh(&app)?["latest_run"]["id"], result["check_id"]);
            assert!(retry_run(&db, "a")?.is_none());
            let latest = result["check_id"].as_str().unwrap();
            if lifetime == "family" {
                db.execute(
                    "UPDATE trip_check_permission_rules SET revoked_at='now',revision=revision+1",
                    [],
                )?;
            } else if lifetime == "reusable" {
                decide_selected(&app, false, "deny-again", false, "once")?;
            }
            assert!(repeat(&app, "no-authority", latest, 1).is_err());
            assert_eq!(repeat(&app, "again", prior, 1)?, result);
            assert_eq!(SPAWN_ATTEMPTS.get(), 2);
        }
        Ok(())
    }

    #[test]
    fn desktop_rerun_failure_replaces_only_its_peer_permission_hold() -> Result<()> {
        for approve_before_finish in [true, false] {
            let (root, _cleanup) = temp_root("failed-peer-rerun");
            let app = with_peer_check(
                &root,
                "/bin/sh",
                r#"["-c","test -d check-ready"]"#,
                "reusable",
            )?;
            let db = app.store.admission_connection()?;
            // An empty directory changes the outcome without changing any
            // tracked files, selected inputs or the exact approved command.
            let ready = app.paths.artifacts.join("worktrees/a/check-ready");
            std::fs::create_dir(&ready)?;
            let first = app.checks.run_selected("a", "local")?;
            std::fs::remove_dir(ready)?;
            assert_eq!(first["passed"], true, "{first}");
            let prior = first["check_id"].as_str().unwrap();
            let candidate = first["candidate_hash"].as_str().unwrap();
            assert_eq!(crate::coordinator::tick(&app)?["check_id"], "peer");
            let hold = || -> Result<_> {
                crate::coordinator::current_attention_hold(&db, "a", "needs_input")?
                    .context("Missing check hold")
            };
            let peer = hold()?;
            assert_eq!(peer.reason, "check_needs_approval");
            let approve_peer = || -> Result<()> {
                let identity = selected_identity(&db, "a", "peer", true)?.unwrap();
                decide_trip_check(&app, "peer", identity, "approve-peer", true, "once")?;
                Ok(())
            };
            let desktop = || {
                crate::server::desktop::dispatch(&app, &[], crate::control::DesktopRequest {
                incarnation: app.service_boot_id().into(),
                method: "POST".into(),
                path: "/api/operation".into(),
                body: serde_json::json!({"kind":"check_run","operation_id":"again","attempt_id":"a",
                    "check_id":"local","expected_candidate_hash":candidate,"prior_run_id":prior,
                    "selected_revision":1}),
            }).status()
            };
            let replay = || {
                app.checks.run_selected_request(
                    "again",
                    "a",
                    "local",
                    Some(candidate),
                    Some((prior, 1)),
                )
            };
            let (resume, pause) = std::sync::mpsc::channel();
            let (finish, done) = std::sync::mpsc::channel();
            BEFORE_BACKGROUND_COMPLETION.set(Some(pause));
            BACKGROUND_FINISHED.set(Some(finish));
            assert!(desktop().is_success());
            let operation = replay()?;
            let run = operation["check_id"].as_str().unwrap();
            assert_ne!(run, prior);
            assert!(rerun_for_approval(&db, "a", &peer.event_id, run)?);
            assert!(!rerun_for_approval(&db, "a", "another-hold", run)?);
            if approve_before_finish {
                approve_peer()?;
                assert_eq!(
                    trip_blocker(&db, "a", candidate, None)?.unwrap().1,
                    "active"
                );
                crate::coordinator::tick(&app)?;
                assert_eq!(hold()?.event_id, peer.event_id);
            }
            resume.send(())?;
            done.recv_timeout(Duration::from_secs(15))?;
            assert_eq!(
                trip_blocker(&db, "a", candidate, None)?.unwrap().1,
                "finished"
            );
            if !approve_before_finish {
                approve_peer()?;
            }
            let tick = crate::coordinator::tick(&app)?;
            assert_eq!(tick["suite"], "local", "{tick}");
            assert_eq!(tick["status"], "finished");
            let failed = hold()?;
            assert_eq!(failed.reason, "check_failed");
            assert_ne!(failed.event_id, peer.event_id);
            let detail: String = db.query_row(
                "SELECT detail_json FROM audit_events WHERE id=?1",
                [&failed.event_id],
                |r| r.get(0),
            )?;
            let detail: serde_json::Value = serde_json::from_str(&detail)?;
            assert_eq!(detail["check_id"], "local");
            assert_eq!(detail["check_run_id"], run);
            assert!(detail["message"]
                .as_str()
                .unwrap()
                .contains("Local fixture"));
            crate::coordinator::tick(&app)?;
            assert_eq!(hold()?.event_id, failed.event_id);
            let state = crate::workflow::state(&app.store)?;
            let selection = |id: &str| {
                state
                    .trip_task_verification
                    .iter()
                    .find(|s| s["check_id"] == id)
                    .unwrap()
            };
            assert_eq!(selection("local")["latest_run"]["id"], run);
            assert_eq!(selection("local")["latest_run"]["exit_code"], 1);
            assert_eq!(
                selection("local")["authorization"]["action_state"],
                "inactive"
            );
            assert_eq!(selection("peer")["authorization"]["once_available"], true);
            assert!(!crate::workflow::ordinary_control_policy(
                &db,
                &app.store.compatibility_bundles,
                "t",
                Some("a"),
            )?
            .iter()
            .any(|action| action == "retry"));
            let expected = crate::workflow::desktop_episode_key(
                "fixture",
                &serde_json::json!(["p", "t", ["hold", "a", "check_failed", failed.event_id],]),
            );
            let workspace = crate::workflow::desktop_workspace(&app.store, "fixture", "boot")?;
            let waits = workspace["notification_waits"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|wait| wait["task_id"] == "t")
                .collect::<Vec<_>>();
            assert_eq!(waits.len(), 1, "{waits:?}");
            assert_eq!(waits[0]["id"], expected);
            assert_eq!(waits[0]["kind"], "blocker");
            assert!(retry_check(&app).is_err());
            assert!(desktop().is_success());
            assert_eq!(replay()?, operation);
            assert_eq!(check_counts(&db)?, (2, 0, 0, 0));
            assert_eq!(SPAWN_ATTEMPTS.get(), 2);
        }
        Ok(())
    }

    #[test]
    fn desktop_rerun_respects_recovery_and_only_offers_retry_for_proven_nondelivery() -> Result<()>
    {
        for uncertain in [false, true] {
            let (root, _cleanup) = temp_root("peer-launch");
            let app = with_peer_check(&root, "/usr/bin/true", "[]", "reusable")?;
            let db = app.store.admission_connection()?;
            let first = app.checks.run_selected("a", "local")?;
            assert_eq!(first["passed"], true);
            assert_eq!(crate::coordinator::tick(&app)?["check_id"], "peer");
            let prior = first["check_id"].as_str().unwrap();
            let candidate = first["candidate_hash"].as_str().unwrap();
            let request = || {
                app.checks.run_selected_request(
                    "repeat",
                    "a",
                    "local",
                    Some(candidate),
                    Some((prior, 1)),
                )
            };
            let input = app.paths.artifacts.join("worktrees/a/input");
            if uncertain {
                let other = app.store.admission_connection()?;
                AFTER_MARKER.set(Some(Box::new(move || {
                    assert_eq!(other.execute(
                        "UPDATE check_runs SET freshness_state='current' WHERE launch_state='spawning'", [],
                    ).unwrap(), 1);
                })));
            } else {
                let changed = input.clone();
                BEFORE_MARKER.set(Some(Box::new(move || {
                    std::fs::write(changed, "different").unwrap()
                })));
            }
            assert_eq!(
                request().unwrap_err().is::<CheckedOperationRefused>(),
                !uncertain
            );
            let receipt = request()?;
            if !uncertain {
                std::fs::write(input, "synthetic")?;
            }
            let tick = crate::coordinator::tick(&app)?;
            let (run, retryable) = retry_run(&db, "a")?.unwrap();
            assert_ne!(run, prior);
            assert_eq!(retryable, !uncertain);
            let controls = crate::workflow::ordinary_control_policy(
                &db,
                &app.store.compatibility_bundles,
                "t",
                Some("a"),
            )?;
            assert_eq!(controls.iter().any(|action| action == "retry"), !uncertain);
            if uncertain {
                assert_eq!(receipt["state"], "reserved");
                assert!(retry_check(&app).is_err());
                assert_eq!(check_counts(&db)?, (2, 0, 0, 1));
            } else {
                assert_eq!(receipt["proven_nondelivery"], true);
                assert_eq!(receipt["check_id"], run);
                assert_eq!(tick["status"], "not_started", "{tick}");
                assert_eq!(
                    crate::coordinator::current_attention_hold(&db, "a", "needs_input")?
                        .unwrap()
                        .reason,
                    "check_not_started"
                );
                assert_eq!(check_counts(&db)?, (2, 0, 0, 0));
            }
            crate::coordinator::tick(&app)?;
            assert_eq!(request()?, receipt);
            assert_eq!(SPAWN_ATTEMPTS.get(), 1);
        }
        Ok(())
    }

    #[test]
    fn unavailable_single_agent_input_holds_only_its_own_attempt() -> Result<()> {
        for oversized in [false, true] {
            let (root, _cleanup) = temp_root("check-input");
            let app = sealed_check(&root, true, "/usr/bin/false", "once")?;
            let db = app.store.admission_connection()?;
            let input = app.paths.artifacts.join("worktrees/a/input");
            if oversized {
                std::fs::File::create(&input)?.set_len(10 * 1024 * 1024 + 1)?;
            } else {
                std::fs::remove_file(&input)?;
            }
            if !oversized {
                let repaired = input.clone();
                crate::coordinator::BEFORE_CHECK_HOLD.set(Some(Box::new(move || {
                    std::fs::write(repaired, "synthetic").unwrap();
                })));
                let stale = crate::coordinator::tick(&app)?;
                assert!(
                    crate::coordinator::BEFORE_CHECK_HOLD.take().is_none(),
                    "{stale}"
                );
                assert_eq!(check_counts(&db)?, (0, 0, 0, 0));
                assert!(crate::workflow::current_single_agent_hold(&db, "a")?.is_none());
                std::fs::remove_file(&input)?;
            }
            let held = crate::coordinator::tick(&app)?;
            assert_eq!(held["action"], "held", "{held}");
            let check_hold = || {
                db.query_row(
                "SELECT id FROM audit_events WHERE event_code='single_agent.attempt.held' AND entity_id='a'
                   AND json_extract(detail_json,'$.check_id')='local'
                   AND json_extract(detail_json,'$.check_run_id') IS NULL ORDER BY rowid DESC LIMIT 1",
                [], |r| r.get::<_, String>(0),
            )
            };
            let hold = check_hold()?;
            let version: i64 =
                db.query_row("SELECT version FROM tasks WHERE id='t'", [], |r| r.get(0))?;
            crate::coordinator::tick(&app)?;
            let saved = crate::workflow::execute(
                &app.store,
                &crate::domain::HumanCommand::Archive {
                    operation_id: "archive-peer".into(),
                    task_id: "b".into(),
                    expected_version: 1,
                },
            )?;
            assert_eq!(saved.version, Some(2));
            crate::workflow::execute(
                &app.store,
                &crate::domain::HumanCommand::Restore {
                    operation_id: "restore-peer".into(),
                    task_id: "b".into(),
                    expected_version: 2,
                },
            )?;
            db.execute_batch(
                "UPDATE tasks SET lifecycle='in_progress' WHERE id='b';
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                 VALUES('peer','b','peer','planning','base',1,'held','now','now');
                 INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
                 VALUES('next','peer','run_next','requested',3,'{}','now','now');",
            )?;
            let next = crate::coordinator::tick(&app)?;
            assert_eq!(next["action"], "one_step_enabled", "{next}");
            assert_eq!(next["attempt_id"], "peer");
            assert_eq!(
                db.query_row("SELECT version FROM tasks WHERE id='t'", [], |r| r
                    .get::<_, i64>(0))?,
                version
            );
            assert_eq!(check_hold()?, hold);
            assert!(crate::workflow::current_single_agent_hold(&db, "a")?.is_some());
            assert_eq!(check_counts(&db)?, (0, 0, 0, 0));
            assert_eq!(SPAWN_ATTEMPTS.get(), 0);
            std::fs::write(&input, "synthetic")?;
            let released = crate::coordinator::tick(&app)?;
            assert_eq!(released["reason"], "check_files_restored", "{released}");
            assert_eq!(check_counts(&db)?, (0, 0, 0, 0));
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM workflow_check_authorizations",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                1
            );
            let finished = crate::coordinator::tick(&app)?;
            assert_eq!(
                finished["action"], "single_agent_check_finished",
                "{finished}"
            );
            assert_eq!(finished["result"]["exit_code"], 1);
            assert_eq!(check_counts(&db)?, (1, 1, 0, 0));
            assert_eq!(SPAWN_ATTEMPTS.get(), 1);
        }
        Ok(())
    }

    #[test]
    fn scheduled_check_missing_or_contended_clock_never_recreates_deadline() {
        let (root, _cleanup) = temp_root("original-check-clock");
        let (mut store, _) = seeded_service(&root, "clock-check");
        assert!(store.original_schedule_deadline("occurrence").is_err());
        let clocks = Arc::new(Mutex::new(HashMap::new()));
        store.schedule_preparation_clocks = Some(clocks.clone());
        assert!(store.original_schedule_deadline("occurrence").is_err());
        let origin = Instant::now();
        clocks.lock().unwrap().insert(
            "occurrence".into(),
            crate::operations::ScheduleClock {
                origin,
                allowance: Duration::from_secs(30),
            },
        );
        let held = clocks.lock().unwrap();
        assert!(store
            .original_schedule_deadline("occurrence")
            .unwrap_err()
            .to_string()
            .contains("busy"));
        drop(held);
        assert_eq!(
            store.original_schedule_deadline("occurrence").unwrap(),
            origin + Duration::from_secs(30)
        );
    }

    fn delay_managed_inspection(
        store: Store,
        phase: &'static str,
        authority: &SelectedCheckAuthority,
    ) {
        let barrier = match authority {
            SelectedCheckAuthority::Family { .. } => &DURING_FAMILY,
            SelectedCheckAuthority::TaskAccess { .. } => &DURING_GRANT,
            _ => &DURING_BRANCH,
        };
        barrier.set(Some(Box::new(move || save_while_inspecting(store, phase))));
    }

    fn save_while_inspecting(store: Store, phase: &str) {
        use crate::domain::HumanCommand;
        let start = Instant::now();
        assert!(store.connection.try_lock().is_ok());
        let decision = if phase == "reservation" {
            HumanCommand::Archive {
                operation_id: uuid::Uuid::new_v4().to_string(),
                task_id: "b".into(),
                expected_version: 1,
            }
        } else {
            HumanCommand::Restore {
                operation_id: uuid::Uuid::new_v4().to_string(),
                task_id: "b".into(),
                expected_version: 2,
            }
        };
        let saved = crate::workflow::execute(&store, &decision).unwrap();
        assert_eq!(
            saved.version,
            Some(if phase == "reservation" { 2 } else { 3 })
        );
        let result = crate::workflow::execute(
            &store,
            &HumanCommand::AddTaskComment {
                operation_id: uuid::Uuid::new_v4().to_string(),
                task_id: "b".into(),
                body: phase.into(),
            },
        )
        .unwrap();
        assert_eq!(result.state, "comment_added");
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5100).saturating_sub(start.elapsed()));
    }

    fn check_test_repository(
        store: &Store,
        db: &mut rusqlite::Connection,
        root: &Path,
        change: &str,
    ) -> Result<crate::workspace::RepositoryInfo> {
        use crate::workspace::{self, branch, reservation};
        use std::os::unix::fs::PermissionsExt;

        let repo = crate::server::web_operation_tests::server_test_repository(root, 1);
        // Workspace review requires the declared check input in the starting
        // commit. The private copy is reviewed separately and never staged.
        std::fs::write(repo.root.join("input"), "synthetic")?;
        std::fs::create_dir(repo.root.join("tools"))?;
        std::fs::write(repo.root.join("tools/check.sh"),
            "printf x >> launches\nfor f in cases/*.txt; do [ ! -f \"$f\" ] || cat \"$f\"; done\nexit 1\n")?;
        std::fs::write(
            repo.root.join(".gitignore"),
            "local.properties\n*.tmp\nbuild/\n",
        )?;
        let git = |args: &[&str]| -> Result<String> {
            let output = workspace::workspace_git_command(&repo.root)?
                .args(args)
                .output()?;
            anyhow::ensure!(
                output.status.success(),
                "Cannot prepare the check workspace fixture"
            );
            Ok(String::from_utf8(output.stdout)?)
        };
        git(&["add", "--", "input", "tools/check.sh", ".gitignore"])?;
        let message = "Track the check input and ignore local settings";
        git(&[
            "-c",
            "user.useConfigOnly=true",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            message,
        ])?;
        assert_eq!(git(&["log", "-1", "--format=%B"])?.trim(), message);
        if change.starts_with("external-") {
            let excludes = root.join("external ignore");
            if change != "external-create" {
                std::fs::write(&excludes, "cases/\n")?;
            }
            if change == "external-include" {
                let config = root.join("extra.config");
                git(&[
                    "config",
                    "--file",
                    config.to_str().unwrap(),
                    "core.excludesFile",
                    excludes.to_str().unwrap(),
                ])?;
                git(&[
                    "config",
                    "--local",
                    "include.path",
                    config.to_str().unwrap(),
                ])?;
            } else {
                git(&[
                    "config",
                    "--local",
                    "core.excludesFile",
                    excludes.to_str().unwrap(),
                ])?;
            }
        }
        let private = change == "private-file";
        if private {
            let input = repo.root.join("local.properties");
            std::fs::write(&input, "private01")?;
            std::fs::set_permissions(input, std::fs::Permissions::from_mode(0o600))?;
        }
        let repo = workspace::inspect(&repo.root)?;
        db.execute(
            "UPDATE projects SET repository_identity=?1,repository_path=?2,base_revision=?3
            WHERE id='p'",
            params![repo.identity, repo.root.to_str(), repo.head],
        )?;
        branch::register(db, "p", branch::registration_input(&repo)?)?;
        branch::record(db, "t", "main", &repo.head)?;
        if private {
            db.execute("UPDATE tasks SET lifecycle='backlog' WHERE id='t'", [])?;
            let files = vec!["local.properties".to_owned()];
            let review = workspace::preview_setup(
                store,
                workspace::SetupRequest {
                    task_id: "t".into(),
                    starting_branch: Some("main".into()),
                    expected_version: 1,
                    files: files.clone(),
                    commands: vec![],
                    edits: vec![],
                },
            )?;
            assert_eq!(review["eligible"], true, "{}", review["reason"]);
            let tx = db.transaction()?;
            reservation::approve(
                &tx,
                "t",
                1,
                review["review_key"].as_str().unwrap(),
                &[],
                &files,
                &[],
                Some("main"),
                false,
            )?;
            tx.execute("UPDATE tasks SET lifecycle='validation' WHERE id='t'", [])?;
            tx.commit()?;
        }
        Ok(repo)
    }

    fn end_before_check_marker(store: &Store, possible_launch: bool) -> Result<()> {
        use crate::domain::{EndChoice, HumanCommand};
        let review = crate::workflow::state(store)?
            .task_end
            .into_iter()
            .find(|task| task.task_id == "t")
            .context("Missing End review")?;
        let boot = crate::supervisor::system_boot_identity()?;
        if possible_launch {
            // Compare with a writer that won the marker first. There is no
            // child in this fixture, but End cannot infer that from the row.
            assert_eq!(
                store.lock()?.execute(
                    "UPDATE check_runs SET launch_state='spawning',launch_boot_identity=?1,
                    evidence_json=json_set(evidence_json,'$.capture_incomplete',json('true'))
                 WHERE id='prepared' AND launch_state='reserved'",
                    [&boot],
                )?,
                1
            );
        }
        let command = HumanCommand::EndTask {
            operation_id: uuid::Uuid::new_v4().to_string(),
            task_id: review.task_id,
            expected_version: review.version,
            review_key: review.review_key,
            choice: EndChoice::Keep,
        };
        let path = PathBuf::from(store.lock()?.path().context("Missing test database")?);
        let receipt = crate::workflow::execute(store, &command)?;
        assert_eq!(receipt.state, "end_requested");

        // No launch error handler has run. A new Store must already have
        // everything it needs to decide whether a check could have started.
        let reopened = Store::open(&path)?;
        let births = {
            let db = reopened.lock()?;
            assert!(db.query_row(
                "SELECT json_extract(evidence_json,'$.suite')='local'
                    AND json_extract(evidence_json,'$.ownership')='reserved'
                    AND NOT EXISTS(SELECT 1 FROM check_processes WHERE check_id=c.id)
                    AND CASE WHEN ?1 THEN launch_state='spawning' AND status='launch_reserved'
                        AND json_type(evidence_json,'$.delivery') IS NULL
                        AND json_extract(evidence_json,'$.capture_incomplete')=1
                    ELSE launch_state='proven_nondelivery' AND status='launch_failed'
                        AND json_extract(evidence_json,'$.delivery')='proven_nondelivery'
                        AND launch_boot_identity IS NULL AND finished_at IS NOT NULL END
                 FROM check_runs c WHERE id='prepared'",
                [possible_launch],
                |r| r.get::<_, bool>(0),
            )?);
            crate::service::shutdown::verify_check_births(&db, &boot)
        };
        let quiet = crate::recovery::verify_installed_root_quiescent(&reopened);
        if possible_launch {
            assert!(births.is_err() && quiet.is_err());
        } else {
            births?;
            quiet?;
        }
        assert_eq!(
            crate::workflow::execute(&reopened, &command)?.version,
            receipt.version
        );
        Ok(())
    }

    fn decide_selected(
        app: &Application,
        single: bool,
        operation: &str,
        approved: bool,
        lifetime: &str,
    ) -> Result<crate::domain::OperationResult> {
        let db = app.store.admission_connection()?;
        let identity =
            selected_identity(&db, "a", "local", !single)?.context("Missing selection")?;
        if single {
            let run = single_agent_check_run(&db, "a", "local", &identity)?;
            let scope = single_agent_decision_scope(&db, "a", "local", &identity, run.as_ref())?;
            let command = serde_json::from_value(serde_json::json!({
                "kind":"authorize_check","operation_id":operation,"task_id":"t","attempt_id":"a",
                "check_id":"local","exact_command_hash":identity.command_hash,"scope_hash":scope,
                "decision":if approved {"authorized"} else {"denied"},"lifetime":lifetime,
            }))?;
            crate::workflow::execute_workflow_command(&app.store, &command)
        } else {
            decide_trip_check(app, "local", identity, operation, approved, lifetime)
        }
    }

    fn decide_trip_check(
        app: &Application,
        check: &str,
        identity: SingleAgentCheckIdentity,
        operation: &str,
        approved: bool,
        lifetime: &str,
    ) -> Result<crate::domain::OperationResult> {
        crate::trip::execute_human(
            &app.store,
            &app.paths,
            operation,
            &crate::domain::TripHumanAction::AuthorizeCheck {
                attempt_id: "a".into(),
                check_id: check.into(),
                selected_revision: identity.selected_revision,
                exact_command_hash: identity.command_hash,
                scope_hash: identity.scope_hash,
                decision: (if approved { "approved" } else { "denied" }).into(),
                lifetime: lifetime.into(),
            },
        )
    }

    // Workspace review pins the selected inputs and, with Full access, the
    // approved agents. Seed both before reservation in either workflow.
    fn seed_check_writer(db: &rusqlite::Connection, single: bool) -> Result<()> {
        db.execute_batch(r#"
            INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
                authority_generation,created_at,updated_at)
            VALUES('writer','a','implementer','codex',1,1,'exited','writer','now','now');
            INSERT INTO sessions(id,role_generation_id,provider,status,launch_state,launch_config_json,
                executable_version,transcript_epoch,exit_json,created_at,updated_at)
            VALUES('session','writer','codex','exited','finished','{}','fixture','epoch',
                '{"process_group_quiescent":true}','now','now');
            INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,
                summary,evidence_json,metadata_json,created_at)
            VALUES('result','result','session','writer','candidate_ready','Review task files','[]',
                '{"lane_yield":{"plan_hash":"plan"}}','now');"#)?;
        if single {
            db.execute_batch(r#"
                UPDATE role_generations SET role='single_agent' WHERE id='writer';
                UPDATE role_results SET outcome='result_ready',metadata_json='{}' WHERE id='result';
                UPDATE attempts SET phase='result_submitted' WHERE id='a';
                DELETE FROM trip_selected_checks WHERE attempt_id='a';
                INSERT INTO workflow_definitions(id,family,version,content_hash,definition_text,evaluator_id,
                    evaluator_revision,result_schema_revision,check_requirement,provenance,created_at)
                  VALUES('definition','single_agent','test','hash','{}','single_agent',1,1,'selected','fixture','now');
                INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
                  VALUES('config','p',1,'{}','config-hash','now','now');
                INSERT INTO execution_verification_checks(id,execution_config_revision_id,check_key,command_kind,
                    executable,arguments_json,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
                  SELECT id,'config',check_key,'exact_argv',executable,arguments_json,cwd,timeout_seconds,
                    acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text
                  FROM trip_verification_checks WHERE id='local';
                INSERT INTO task_workflow_selections(task_id,family,definition_id,execution_config_revision_id,
                    check_ids_json,selection_revision,selection_hash,admission_state,created_at,updated_at)
                  VALUES('t','single_agent','definition','config','["local"]',1,'selection','draft','now','now');
                INSERT INTO workflow_run_bindings(attempt_id,family,definition_id,definition_hash,definition_state,
                    evaluator_revision,execution_config_revision_id,execution_config_hash,selection_hash,scope_hash,created_at)
                  VALUES('a','single_agent','definition','hash','available',1,'config','config-hash','selection','scope','now');
                INSERT INTO workflow_check_selections(attempt_id,revision,check_id,selected_by,created_at)
                  VALUES('a',1,'local','human','now');
                INSERT INTO workflow_result_bindings(id,attempt_id,role_result_id,role_generation_id,session_id,transcript_epoch,
                    criteria_hash,evidence_hash,profile_binding_hash,selected_check_revision,state,created_at,updated_at)
                  VALUES('binding','a','result','writer','session','epoch','criteria','evidence','profile',1,'pending_quiescence','now','now');"#)?;
        } else {
            db.execute_batch(r#"
                UPDATE attempts SET phase='implementation',plan_hash='plan',plan_approved_at='now' WHERE id='a';
                INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at,effective_generation_id)
                  VALUES('writer','t','implementer',1,'{"provider":"codex"}','now','writer');"#)?;
        }
        Ok(())
    }

    pub(crate) fn sealed_check(
        root: &Path,
        single: bool,
        executable: &str,
        lifetime: &str,
    ) -> Result<Application> {
        sealed_command(root, single, executable, "[]", r#"["input"]"#, lifetime)
    }

    #[derive(Clone, Copy)]
    enum FixtureChecks {
        Ordinary,
        WithPeer { id: &'static str, selected: bool },
        ExactShell,
    }

    fn sealed_command(
        root: &Path,
        single: bool,
        executable: &str,
        arguments: &str,
        inputs: &str,
        lifetime: &str,
    ) -> Result<Application> {
        sealed_checks(
            root,
            single,
            executable,
            arguments,
            inputs,
            lifetime,
            FixtureChecks::Ordinary,
        )
    }

    fn sealed_checks(
        root: &Path,
        single: bool,
        executable: &str,
        arguments: &str,
        inputs: &str,
        lifetime: &str,
        scenario: FixtureChecks,
    ) -> Result<Application> {
        let (store, _) = seeded_check_project(
            &root.join("instance/state"),
            root.join("instance/artifacts"),
        );
        let root = root.canonicalize()?;
        let paths = crate::config::InstancePaths::resolve(Some(root.join("instance")))?;
        paths.create()?;
        let (checkout, _) = check_workspace(
            &store,
            &root,
            if single { "sealed-single" } else { "sealed" },
            true,
            executable,
            arguments,
            inputs,
            scenario,
        )?;
        let app = Application::new(paths, store.clone(), std::env::current_exe()?)?;
        let db = store.admission_connection()?;
        std::fs::write(checkout.join("answer.txt"), "candidate\n")?;
        if single {
            app.reviews.freeze_single_agent_result("a")?;
        } else {
            app.reviews.freeze("a", "candidate")?;
            db.execute("UPDATE attempts SET phase='checks' WHERE id='a'", [])?;
        }
        crate::delivery::round::require(&db, "a")?;
        assert!(db.query_row(
            "SELECT count(*)=1 FROM sealed_local_candidates WHERE attempt_id='a'",
            [],
            |r| r.get::<_, bool>(0),
        )?);
        if lifetime == "task" {
            let scope = task_access::check_fixture_scope(&db, "t", 1)?;
            db.execute(
                "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,
                attempt_id,folder,scope_hash,state,created_at)
                VALUES('grant','t',1,'a','a',?1,?2,'active','now')",
                params![checkout.to_str(), scope],
            )?;
            assert_eq!(
                task_access::grant_id_in(&db, "a")?.as_deref(),
                Some("grant")
            );
        } else if lifetime != "missing" {
            decide_selected(&app, single, "approve", true, lifetime)?;
        }
        SPAWN_ATTEMPTS.set(0);
        Ok(app)
    }

    fn reopen_check(app: Application) -> Result<Application> {
        let db = PathBuf::from(
            app.store
                .lock()?
                .path()
                .context("Missing fixture database")?,
        );
        let paths = app.paths.clone();
        drop(app);
        let store = Store::open(&db)?;
        crate::recovery::reconcile_prior_boot(&store)?;
        Application::new(paths, store, std::env::current_exe()?)
    }

    fn retry_check(app: &Application) -> Result<crate::domain::OperationResult> {
        let expected_version =
            app.store
                .lock()?
                .query_row("SELECT version FROM tasks WHERE id='t'", [], |row| {
                    row.get(0)
                })?;
        app.execute_human_command(&crate::domain::HumanCommand::Control {
            operation_id: uuid::Uuid::new_v4().to_string(),
            task_id: "t".into(),
            expected_version,
            action: "retry".into(),
            payload: serde_json::json!({}),
        })
    }

    fn race_trip_check_selection(store: &Store, root: &Path) -> Result<()> {
        let paths = crate::config::InstancePaths::resolve(Some(root.join("instance")))?;
        paths.create()?;
        let app =
            crate::operations::Application::new(paths, store.clone(), std::env::current_exe()?)?;
        let db = store.admission_connection()?;
        let effects = || -> Result<String> {
            Ok(db.query_row(
                "SELECT json_array(t.version,t.updated_at,t.attention,a.status,a.updated_at,a.last_coordinator_at,
                    a.step_budget,(SELECT count(*) FROM check_runs WHERE id!='winner'),
                    (SELECT count(*) FROM recovery_records),
                    (SELECT count(*) FROM audit_events WHERE entity_id IN ('a','t')),
                    (SELECT count(*) FROM automatic_task_starts WHERE outcome IS NOT NULL),
                    (SELECT count(*) FROM trip_check_authorizations WHERE consumed_at IS NOT NULL))
                 FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.id='a'",
                [], |row| row.get(0),
            )?)
        };
        for barrier in [&BEFORE_CHECK_RELOAD, &BEFORE_CHECK_RESERVE] {
            for race in ["denied", "approved", "reselected", "reserved", "finished"] {
                let writer = store.admission_connection()?;
                let before = effects()?;
                SPAWN_ATTEMPTS.set(0);
                barrier.set(Some(Box::new(move || {
                    match race {
                        "reselected" => writer.execute_batch(
                            "INSERT INTO trip_selected_checks(attempt_id,revision,check_id,selected_by_generation_id,created_at)
                             VALUES('a',2,'local','manager','now');
                             UPDATE attempts SET selected_checks_revision=2 WHERE id='a';",
                        ).unwrap(),
                        "reserved" | "finished" => {
                            writer.execute(
                                "INSERT INTO check_runs(id,attempt_id,candidate_hash,check_id,selected_check_revision,
                                  executable,arguments_json,cwd,status,launch_state,exit_code,freshness_state,created_at)
                                 SELECT 'winner',id,candidate_hash,'local',1,'/usr/bin/false','[]','.',
                                   CASE WHEN ?1 THEN 'finished' ELSE 'launch_reserved' END,
                                   CASE WHEN ?1 THEN 'finished' ELSE 'reserved' END,
                                   CASE WHEN ?1 THEN 0 END,CASE WHEN ?1 THEN 'current' ELSE 'reserved' END,'now'
                                 FROM attempts WHERE id='a'",
                                [race == "finished"],
                            ).unwrap();
                        }
                        _ => {
                            writer.execute(
                                "INSERT INTO trip_check_authorizations(id,attempt_id,check_id,selected_revision,
                                   exact_command_hash,scope_hash,decision,lifetime,created_at)
                                 SELECT 'winner',attempt_id,check_id,selected_revision,exact_command_hash,
                                   scope_hash,?1,'once',created_at FROM trip_check_authorizations WHERE id='decision'",
                                [race],
                            ).unwrap();
                        }
                    }
                })));
                let result = crate::coordinator::tick(&app)?;
                assert!(barrier.take().is_none(), "{race}: {result}");
                assert_eq!(effects()?, before, "{race}: {result}");
                assert_eq!(SPAWN_ATTEMPTS.get(), 0);
                if race == "denied" {
                    assert!(!selected_authorized_on(
                        &db,
                        &store.compatibility_bundles,
                        "a",
                        "local"
                    )?);
                    let approver = store.admission_connection()?;
                    crate::coordinator::BEFORE_CHECK_HOLD.set(Some(Box::new(move || {
                        approver.execute(
                            "INSERT INTO trip_check_authorizations(id,attempt_id,check_id,selected_revision,
                                exact_command_hash,scope_hash,decision,lifetime,created_at)
                             SELECT 'restored',attempt_id,check_id,selected_revision,exact_command_hash,
                                scope_hash,'approved','once',created_at FROM trip_check_authorizations WHERE id='winner'",
                            [],
                        ).unwrap();
                    })));
                    let refreshed = crate::coordinator::tick(&app)?;
                    assert!(
                        crate::coordinator::BEFORE_CHECK_HOLD.take().is_none(),
                        "{refreshed}"
                    );
                    assert_eq!(before, effects()?);
                    assert!(selected_authorized_on(
                        &db,
                        &store.compatibility_bundles,
                        "a",
                        "local"
                    )?);
                    db.execute(
                        "DELETE FROM trip_check_authorizations WHERE id='restored'",
                        [],
                    )?;
                }
                db.execute_batch(
                    "DELETE FROM trip_check_authorizations WHERE id='winner';
                     DELETE FROM check_runs WHERE id='winner';
                     UPDATE attempts SET selected_checks_revision=1 WHERE id='a' AND selected_checks_revision=2;
                     DELETE FROM trip_selected_checks WHERE revision=2;",
                )?;
            }
        }
        Ok(())
    }

    fn check_workspace(
        store: &Store,
        root: &Path,
        change: &str,
        managed: bool,
        executable: &str,
        arguments: &str,
        inputs: &str,
        scenario: FixtureChecks,
    ) -> Result<(PathBuf, serde_json::Value)> {
        use crate::trip::{overlay_hash, source_hash, PACKAGE_VERSION, WORKFLOW_ID};
        use crate::workflow_resources::workflow_hash;
        use serde_json::json;
        let mut other = store.admission_connection()?;
        other.execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('other','Other','other','other','base','now','now');
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('b','other','Task B','backlog','now','now');
             INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,
               preflight_json,verification_json,source_hash,overlay_hash,configuration_hash,created_at)
               VALUES('config','p',1,'active','{}','{}','{}','{}','source','overlay','configuration','now');
             INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,command_kind,
               executable,arguments_json,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
               VALUES('local','p','config','local','test','structured_argv','/usr/bin/false','[]','.',10,'[]','[\"input\"]','{}','Local fixture');"
        )?;
        other.execute("INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,
            active_config_revision_id,workflow_id,package_version,upstream_source_hash,overlay_hash,updated_at)
            VALUES('p','ready','','application','config',?1,?2,?3,?4,'now')",
            params![WORKFLOW_ID,PACKAGE_VERSION,source_hash(),overlay_hash()])?;
        other.execute(
            "UPDATE trip_verification_checks SET executable=?1,arguments_json=?2,
            relevant_inputs_json=?3 WHERE id='local'",
            params![executable, arguments, inputs],
        )?;
        match scenario {
            FixtureChecks::WithPeer { id, .. } => {
                other.execute("INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,
                    command_kind,executable,arguments_json,cwd,timeout_seconds,acceptance_rows_json,
                    relevant_inputs_json,invalidation_json,original_text)
                 VALUES(?1,'p','config',?1,'test','structured_argv','/usr/bin/false','[]','.',10,
                    '[]','[]','{}','Outstanding check')", [id])?;
            }
            FixtureChecks::ExactShell => {
                other.execute("UPDATE trip_verification_checks SET command_kind='exact_shell',
                    executable=NULL,arguments_json=NULL,shell_command='./missing-inner-check' WHERE id='local'", [])?;
            }
            FixtureChecks::Ordinary => {}
        }
        let repo = check_test_repository(store, &mut other, root, change)?;
        seed_check_attempt(&other)?;
        if matches!(change, "end" | "end-spawning" | "sealed" | "sealed-single") {
            other.execute("UPDATE tasks SET lifecycle='in_progress' WHERE id='t'", [])?;
        }
        other.execute_batch(
            "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
               authority_generation,created_at,updated_at)
               VALUES('manager','a','manager','codex',1,1,'exited','generation','now','now');
             INSERT INTO trip_selected_checks(attempt_id,revision,check_id,selected_by_generation_id,created_at)
               VALUES('a',1,'local','manager','now');"
        )?;
        other.execute(
            "UPDATE attempts SET workflow_version=?1,workflow_hash=?2,legacy_migration_required=0,
            selected_checks_revision=1 WHERE id='a'",
            params![WORKFLOW_ID, workflow_hash()],
        )?;
        if let FixtureChecks::WithPeer { id, selected: true } = scenario {
            other.execute("INSERT INTO trip_selected_checks(attempt_id,revision,check_id,selected_by_generation_id,created_at)
                           VALUES('a',1,?1,'manager','now')", [id])?;
        }
        if matches!(change, "sealed" | "sealed-single") {
            seed_check_writer(&other, change == "sealed-single")?;
        }
        let mut policy = json!({"workflow_id":WORKFLOW_ID,"upstream_source_hash":source_hash(),
            "overlay_hash":overlay_hash(),"kind":"setup_fixture","target_files_copied":false,
            "files":{"policy/guide":hex::encode(sha2::Sha256::digest(b"synthetic"))}});
        let checkout = root.join("instance/artifacts/worktrees/a");
        let workspace = checkout.to_str().unwrap();
        if managed {
            use crate::workspace::{self, branch, reservation};
            policy["workspace_mode"] = json!("isolated_worktree");
            policy["workspace_ownership"] = json!("owned_worktree");
            let tx = other.transaction()?;
            reservation::queue(&tx, "t")?.context("Missing test workspace plan")?;
            let base = reservation::reserve(&tx, "t", &repo.head)?;
            tx.execute(
                "UPDATE attempts SET base_revision=?1,status='workspace_reserved' WHERE id='a'",
                [&base],
            )?;
            tx.execute(
                "UPDATE claims SET repository_identity=?1,state='reserved' WHERE id='claim'",
                [&repo.identity],
            )?;
            tx.execute("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
                policy_json,state,created_at,updated_at) VALUES('w','a',?1,?2,?3,?3,?4,'reserved','now','now')",
                params![repo.identity,workspace,base,policy.to_string()])?;
            branch::reserve(&tx, "a", None)?;
            tx.commit()?;
            workspace::create_detached_worktree(&repo, &checkout, &base)?;
            branch::stage(store, "a", true)?;
            workspace::setup::prepare(store, "a")?;
            other.execute_batch(
                "UPDATE claims SET state='running' WHERE id='claim';
                UPDATE attempts SET status='running' WHERE id='a';
                UPDATE workspaces SET state='ready' WHERE id='w';",
            )?;
        } else {
            other.execute("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
                policy_json,state,created_at,updated_at) SELECT 'w','a',repository_identity,?1,base_revision,base_revision,?2,'ready','now','now'
                FROM projects WHERE id='p'",params![workspace,policy.to_string()])?;
            crate::workspace::create_detached_worktree(&repo, &checkout, &repo.head)?;
        }
        std::fs::create_dir(checkout.join("policy"))?;
        std::fs::write(checkout.join("policy/guide"), "synthetic")?;
        Ok((checkout, policy))
    }

    #[test]
    fn unrelated_commit_before_marker_does_not_repeat_check() -> Result<()> {
        use crate::coordinator::selected_check_tick;
        use serde_json::json;

        for (lifetime, outcome, change) in [
            ("once", "exit", "comment"),
            ("reusable", "exit", "comment"),
            ("once", "refused", "selection"),
            ("reusable", "refused", "selection"),
            ("once", "ambiguous", "comment"),
            ("reusable", "ambiguous", "comment"),
            ("once", "refused", "replace"),
            ("reusable", "refused", "edit"),
            ("once", "exit", "managed"),
            ("reusable", "refused", "policy"),
            ("family", "refused", "rule-revoked"),
            ("task", "refused", "grant-revoked"),
            ("once", "refused", "policy-file"),
            ("reusable", "refused", "private-file"),
            ("once", "refused", "script"),
            ("reusable", "exit", "script-comment"),
            ("reusable", "refused", "attachment"),
            ("once", "refused", "empty"),
            ("reusable", "refused", "handoff"),
            ("once", "refused", "nested"),
            ("once", "refused", "ignored-child"),
            ("once", "refused", "directory"),
            ("once", "refused", "symlink"),
            ("once", "refused", "inaccessible"),
            ("once", "refused", "ignore-rules"),
            ("once", "refused", "external-edit"),
            ("reusable", "refused", "external-handoff"),
            ("once", "refused", "external-replace"),
            ("once", "refused", "external-create"),
            ("once", "refused", "external-include"),
            ("once", "exit", "external-clean"),
            ("once", "refused", "root"),
            ("once", "exit", "ignored-build"),
            ("once", "refused", "wrong-cwd"),
            ("once", "ended", "end"),
            ("reusable", "ended", "end-spawning"),
        ] {
            let (root, _cleanup) = temp_root("concurrent-save");
            let (store, service) = seeded_check_project(
                &root.join("instance/state"),
                root.join("instance/artifacts"),
            );
            let root = root.canonicalize()?;
            let delayed = matches!(
                change,
                "managed" | "policy" | "rule-revoked" | "grant-revoked"
            );
            let external = change.starts_with("external-");
            let after_marker = matches!(change, "handoff" | "external-handoff");
            let membership = external
                || matches!(
                    change,
                    "empty"
                        | "handoff"
                        | "nested"
                        | "ignored-child"
                        | "directory"
                        | "symlink"
                        | "inaccessible"
                        | "ignore-rules"
                        | "root"
                        | "ignored-build"
                );
            let managed = delayed
                || matches!(
                    change,
                    "private-file" | "attachment" | "script" | "script-comment"
                );
            let file_only = membership
                || change == "wrong-cwd"
                || matches!(
                    change,
                    "replace" | "edit" | "policy-file" | "private-file" | "script" | "attachment"
                );
            let ending = outcome == "ended";
            let script =
                ending || membership || matches!(change, "script" | "script-comment" | "wrong-cwd");
            let (executable, arguments, inputs) = if script {
                ("/bin/sh", r#"["tools/check.sh"]"#, "[]")
            } else {
                ("/usr/bin/false", "[]", r#"["input"]"#)
            };
            let (checkout, policy) = check_workspace(
                &store,
                &root,
                change,
                managed,
                executable,
                arguments,
                inputs,
                FixtureChecks::Ordinary,
            )?;
            let workspace = checkout.to_str().unwrap();
            let mut other = store.admission_connection()?;
            let cases = checkout.join("cases");
            if membership {
                std::fs::create_dir(&cases)?;
                match change {
                    "nested" => std::fs::create_dir(cases.join("inner"))?,
                    "ignored-child" => std::fs::write(cases.join("old.tmp"), "ignored")?,
                    "ignored-build" => std::fs::create_dir(checkout.join("build"))?,
                    _ => {}
                }
            }
            if change == "private-file" {
                let private = crate::workspace::setup::exclusions(&other, "a")?;
                assert!(private.paths.contains("local.properties"));
            }
            let (mut manifest, _) =
                crate::snapshot::capture_task(&store, "a", &checkout, &root.join("frozen"))?;
            let candidate = crate::review::bind_checkout_delta(&store, "a", &mut manifest)?;
            assert!(manifest
                .entries
                .iter()
                .any(|entry| entry.path == "tools/check.sh" && !entry.deleted));
            assert!(!manifest
                .entries
                .iter()
                .any(|entry| entry.path.starts_with("cases/")));
            assert!(policy["files"].get("tools/check.sh").is_none());
            other.execute("INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,
                complete,workspace_id,workspace_hash,original_base,candidate_head,created_at)
                VALUES('frozen','a','candidate',?1,?2,?3,1,'w',?2,?4,?5,'now')",
                params![manifest.snapshot_base, candidate, serde_json::to_string(&manifest)?,
                    manifest.original_base, manifest.candidate_head])?;
            other.execute(
                "UPDATE attempts SET candidate_hash=?1 WHERE id='a'",
                [&candidate],
            )?;
            let (spec, inputs_hash) = selected_check_spec(&SelectedCommand {
                workspace,
                kind: "structured_argv",
                executable: Some(executable.into()),
                arguments: Some(arguments.into()),
                shell: None,
                cwd: ".",
                timeout_seconds: 10,
                revision: 1,
                relevant_inputs: inputs,
            })?;
            let mut binding = SelectedCheckBinding {
                observed: None,
                automatic: false,
                rerun: None,
                schedule_limit: None,
                check_id: "local".into(),
                selected_revision: 1,
                inputs_hash,
                acceptance_coverage: "[]".into(),
                authority: SelectedCheckAuthority::Exact("decision".into()),
                exact_command_hash: crate::store::json_hash(&json!({"kind":"structured_argv",
                    "executable":executable,"arguments":arguments,"shell":null,"cwd":"."}))?,
                scope_hash: crate::store::json_hash(
                    &json!({"attempt_id":"a","candidate_hash":candidate,
                    "check_id":"local","selected_revision":1,"cwd":"."}),
                )?,
            };
            other.execute(
                "INSERT INTO trip_check_authorizations(id,attempt_id,check_id,selected_revision,
                exact_command_hash,scope_hash,decision,lifetime,created_at)
                VALUES('decision','a','local',1,?1,?2,'approved',?3,'now')",
                params![binding.exact_command_hash, binding.scope_hash, lifetime],
            )?;
            if lifetime == "family" {
                let family = crate::permissions::service_check_family(
                    &other,
                    "a",
                    "structured_argv",
                    Some(executable),
                    ".",
                )?;
                other.execute("INSERT INTO trip_check_permission_rules(id,project_id,registered_root,
                    repository_identity,executable_kind,executable_value,display_family,created_by,created_at)
                    VALUES('rule','p',?1,?2,?3,?4,?5,'human','now')",
                    params![family.registered_root,family.repository_identity,family.executable_kind,
                        family.executable_value,family.display_family])?;
                other.execute(
                    "UPDATE trip_check_authorizations SET matching_rule_id='rule'",
                    [],
                )?;
                binding.authority = SelectedCheckAuthority::Family {
                    id: "rule".into(),
                    revision: 1,
                    origin_authorization_id: Some("decision".into()),
                };
            } else if lifetime == "task" {
                other.execute(
                    "DELETE FROM trip_check_authorizations WHERE id='decision'",
                    [],
                )?;
                let scope = task_access::check_fixture_scope(&other, "t", 1)?;
                other.execute(
                    "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,
                    attempt_id,folder,scope_hash,state,created_at)
                    VALUES('grant','t',1,'a','a',?1,?2,'active','now')",
                    params![workspace, scope],
                )?;
                binding.authority = SelectedCheckAuthority::TaskAccess {
                    grant_id: "grant".into(),
                    single_agent: false,
                };
            }
            // The pinned worktree exercises preparation directly. It has no
            // sealed local review round, so the coordinator must refuse it.
            if managed {
                assert!(
                    selected_check_tick(&other, &store.compatibility_bundles, "a")
                        .unwrap_err()
                        .to_string()
                        .contains("Finish the local review commit")
                );
            } else {
                assert_eq!(
                    selected_check_tick(&other, &store.compatibility_bundles, "a")?,
                    "run local"
                );
            }
            assert!(selected_authorized_on(
                &other,
                &store.compatibility_bundles,
                "a",
                "local"
            )?);
            if lifetime == "once" && outcome == "exit" && change == "comment" {
                std::os::unix::fs::symlink(root.join("fixture-repository"), &service.root)?;
                let error = service
                    .verify_candidate("frozen", workspace, &candidate)
                    .unwrap_err();
                assert!(error.to_string().contains("outside the project"));
                std::fs::remove_file(&service.root)?;
                race_trip_check_selection(&store, &root)?;
            }
            if delayed {
                delay_managed_inspection(store.clone(), "reservation", &binding.authority);
            }
            let CheckReservation::Reserved { verified, .. } =
                service.reserve("a", "local", &spec, "prepared", Some(&binding), None)?
            else {
                bail!("Missing check reservation")
            };
            let files = service.candidate_for_launch("a", "frozen", workspace, &candidate)?;
            if delayed {
                delay_managed_inspection(store.clone(), "marker", &binding.authority);
            }
            let excludes = root.join("external ignore");
            let config = root.join("extra.config");
            if external {
                assert!(files.ignore_sources.contains_key(&excludes));
                assert_eq!(
                    files.ignore_sources[&excludes].is_none(),
                    change == "external-create"
                );
                // Only the external rule prunes cases/. No manifest leaf
                // or retained checkout stamp can detect a new child there.
                assert_eq!(
                    files.checkout.contains_key(&cases),
                    change == "external-create"
                );
            }
            let mut handoff = CheckHandoff {
                workspace: &verified,
                files,
            };
            let writer = store.admission_connection()?;
            let changed_file = match change {
                "policy-file" => checkout.join("policy/guide"),
                "private-file" => checkout.join("local.properties"),
                "script" => checkout.join("tools/check.sh"),
                "attachment" => {
                    let pointer = std::fs::read_to_string(checkout.join(".git"))?;
                    let admin = pointer
                        .trim_end()
                        .strip_prefix("gitdir: ")
                        .context("Missing test worktree registration")?;
                    checkout.join(admin).join("agentpane-attached")
                }
                _ => checkout.join("input"),
            };
            let mut edited = std::fs::read(&changed_file)?;
            let original = edited.clone();
            if change == "script" {
                edited[b"printf ".len()] = b'y';
            } else if change == "attachment" {
                edited[0] = b'!';
            } else {
                edited = b"different".to_vec();
            }
            let replacement_bytes = edited.clone();
            let input = changed_file.clone();
            let end_store = store.clone();
            let directory = cases.clone();
            let tree = checkout.clone();
            let mutate = move || {
                if ending {
                    end_before_check_marker(&end_store, change == "end-spawning").unwrap();
                    return;
                }
                if membership || change == "wrong-cwd" {
                    use std::os::unix::fs::{symlink, PermissionsExt};
                    match change {
                        "external-clean" | "wrong-cwd" => {}
                        "external-create" => std::fs::write(&excludes, "cases/\n").unwrap(),
                        "external-edit" | "external-handoff" | "external-replace"
                        | "external-include" => {
                            if change == "external-include" {
                                // Keep host defaults out of this replacement rule.
                                std::fs::write(&config, "[core]\n\texcludesFile = .gitignore\n")
                                    .unwrap();
                            } else if change == "external-replace" {
                                let replacement = excludes.with_extension("new");
                                std::fs::write(&replacement, "other/\n").unwrap();
                                std::fs::rename(replacement, &excludes).unwrap();
                            } else {
                                let before = CheckPath::read(&excludes, false).unwrap();
                                std::fs::write(&excludes, "other/\n").unwrap();
                                let after = CheckPath::read(&excludes, false).unwrap();
                                assert_eq!(
                                    (before.inode, before.length),
                                    (after.inode, after.length)
                                );
                            }
                            std::fs::write(directory.join("new.txt"), "late").unwrap();
                        }
                        "nested" => {
                            std::fs::write(directory.join("inner/new.txt"), "late").unwrap()
                        }
                        "directory" => {
                            std::fs::remove_dir(&directory).unwrap();
                            std::fs::create_dir(&directory).unwrap();
                        }
                        "symlink" => {
                            std::fs::remove_dir(&directory).unwrap();
                            symlink(tree.join("tools"), &directory).unwrap();
                        }
                        "inaccessible" => std::fs::set_permissions(
                            &directory,
                            std::fs::Permissions::from_mode(0o000),
                        )
                        .unwrap(),
                        "ignore-rules" => {
                            std::fs::write(tree.join(".gitignore"), "*.txt\n").unwrap()
                        }
                        "ignored-build" => {
                            std::fs::write(tree.join("build/new.txt"), "ignored").unwrap()
                        }
                        "root" => std::fs::write(tree.join("new.txt"), "late").unwrap(),
                        _ => std::fs::write(directory.join("new.txt"), "late").unwrap(),
                    }
                    return;
                }
                if file_only {
                    if change == "replace" {
                        let replacement = input.with_extension("new");
                        std::fs::write(&replacement, "different").unwrap();
                        std::fs::rename(replacement, &input).unwrap();
                    } else {
                        // Keep the same inode and length. A directory stamp
                        // alone cannot distinguish this edit.
                        let before = CheckPath::read(&input, false).unwrap();
                        std::fs::write(&input, &replacement_bytes).unwrap();
                        let after = CheckPath::read(&input, false).unwrap();
                        assert_eq!(
                            (before.device, before.inode, before.length),
                            (after.device, after.inode, after.length),
                        );
                    }
                    return;
                }
                writer
                    .execute(
                        "INSERT INTO task_comments(id,task_id,body,actor_kind,created_at)
                    VALUES('saved','b','concurrent save','human','now')",
                        [],
                    )
                    .unwrap();
                if change == "rule-revoked" {
                    writer
                        .execute(
                            "UPDATE trip_check_permission_rules SET revoked_at='now',revision=2",
                            [],
                        )
                        .unwrap();
                } else if change == "grant-revoked" {
                    writer
                        .execute("UPDATE task_access_grants SET state='revoked'", [])
                        .unwrap();
                } else if managed && outcome == "refused" {
                    writer
                        .execute(
                            "UPDATE workspaces SET policy_json=json_set(policy_json,'$.changed',1)
                        WHERE id='w'",
                            [],
                        )
                        .unwrap();
                } else if outcome == "refused" {
                    writer
                        .execute(
                            "UPDATE attempts SET selected_checks_revision=2 WHERE id='a'",
                            [],
                        )
                        .unwrap();
                }
            };
            if after_marker {
                BEFORE_MARKER.set(Some(Box::new(|| {})));
                AFTER_MARKER.set(Some(Box::new(mutate)));
            } else {
                BEFORE_MARKER.set(Some(Box::new(mutate)));
            }
            let mut command = if cfg!(target_os = "macos")
                && matches!(change, "private-file" | "ignored-build")
            {
                let output = service.check_directory("a", workspace, "prepared")?;
                service.check_command(
                    "a",
                    workspace,
                    &spec.executable,
                    &output.path,
                    &mut handoff.files,
                )?
            } else {
                Command::new(&spec.executable)
            };
            command
                .args(&spec.arguments)
                .current_dir(crate::trip::contained_path(
                    &checkout,
                    spec.cwd.to_string_lossy().as_ref(),
                    true,
                )?)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if change == "wrong-cwd" {
                command.current_dir(&checkout);
            }
            SPAWN_ATTEMPTS.set(0);
            let spawned = service.spawn_bound_check(
                handoff,
                "prepared",
                "local",
                &mut command,
                None,
                Some(&binding),
            );
            assert!(BEFORE_MARKER.take().is_none(), "{change}");
            assert!(AFTER_MARKER.take().is_none(), "{change}");
            assert_eq!(
                SPAWN_ATTEMPTS.get(),
                usize::from(spawned.is_ok()),
                "{change}"
            );
            if change == "inaccessible" {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&cases, std::fs::Permissions::from_mode(0o700))?;
            }
            if ending {
                let error = spawned.unwrap_err();
                assert!(
                    error.to_string().contains("End prevents launching"),
                    "{error:#}"
                );
                service.finish_unspawned("prepared", "launch_failed", &error.to_string())?;
                assert!(!checkout.join("launches").try_exists()?);
                assert!(other.query_row(
                    "SELECT count(*)=1 AND count(CASE WHEN launch_state=?1
                        AND json_extract(evidence_json,'$.ownership')='reserved' THEN 1 END)=1
                        AND NOT EXISTS(SELECT 1 FROM check_processes) FROM check_runs",
                    [if change == "end" {
                        "proven_nondelivery"
                    } else {
                        "spawning"
                    }],
                    |row| row.get::<_, bool>(0),
                )?);
                continue;
            }
            assert_eq!(
                other.query_row(
                    "SELECT count(*) FROM task_comments WHERE task_id='b'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                if delayed { 3 } else { i64::from(!file_only) }
            );
            let launched = spawned.is_ok();
            if outcome == "refused" {
                let error = spawned.unwrap_err();
                assert!(other.query_row(
                    "SELECT launch_state=?1 AND launch_boot_identity IS NULL
                     FROM check_runs WHERE id='prepared'",
                    [if after_marker {
                        "proven_nondelivery"
                    } else {
                        "reserved"
                    }],
                    |row| row.get::<_, bool>(0),
                )?);
                if membership || change == "wrong-cwd" {
                    assert!(
                        error.to_string().contains("changed before launch"),
                        "{change}: {error:#}"
                    );
                    assert!(!checkout.join("launches").try_exists()?);
                    if external {
                        assert_eq!(
                            error.to_string(),
                            "Git ignore settings changed before launch"
                        );
                        assert_eq!(SPAWN_ATTEMPTS.get(), 0);
                        if change != "external-create" {
                            assert!(ignored_directories(
                                &checkout,
                                &[PathBuf::from("cases")],
                                Instant::now() + Duration::from_secs(30),
                            )?
                            .is_empty());
                            assert!(service
                                .verify_candidate("frozen", workspace, &candidate)
                                .is_err());
                        }
                    }
                } else if file_only {
                    assert!(
                        error.to_string().contains("changed before launch"),
                        "{error:#}"
                    );
                    assert_eq!(std::fs::read(&changed_file)?, edited);
                    if change == "script" {
                        assert!(service
                            .verify_candidate("frozen", workspace, &candidate)
                            .is_err());
                        assert!(!checkout.join("launches").try_exists()?);
                    } else if change == "attachment" {
                        assert!(verified.inspect(&other, "a").is_err());
                        std::fs::write(&changed_file, original)?;
                    }
                    if matches!(change, "policy-file" | "private-file") {
                        assert_eq!(
                            std::fs::read(checkout.join("input"))?.as_slice(),
                            b"synthetic"
                        );
                        assert!(verified.inspect(&other, "a").is_err());
                    }
                }
                if change == "policy" {
                    assert!(error.to_string().contains("changed during preparation"));
                    other.execute(
                        "UPDATE workspaces SET policy_json=?1 WHERE id='w'",
                        [policy.to_string()],
                    )?;
                }
                service.finish_unspawned("prepared", "launch_failed", &error.to_string())?;
                assert!(other.query_row(&format!(
                    "SELECT c.status='launch_failed' AND ({}) FROM check_runs c WHERE c.id='prepared'",
                    crate::recovery::CHECK_UNSPAWNED), [], |r| r.get::<_,bool>(0))?);
                assert!(other.query_row(
                    "SELECT launch_state='proven_nondelivery' AND launch_boot_identity IS NULL
                       AND json_extract(evidence_json,'$.delivery')='proven_nondelivery'
                       AND NOT EXISTS(SELECT 1 FROM check_processes WHERE check_id='prepared')
                     FROM check_runs WHERE id='prepared'",
                    [],
                    |row| row.get::<_, bool>(0),
                )?);
                if change == "selection" {
                    other.execute(
                        "UPDATE attempts SET selected_checks_revision=1 WHERE id='a'",
                        [],
                    )?;
                }
            } else {
                let (mut child, pgid, _) = spawned?;
                if outcome == "ambiguous" {
                    let pid = child.id();
                    let _ = service.fail_spawned(
                        "prepared",
                        "a",
                        child,
                        pid,
                        pgid,
                        None,
                        anyhow!("Synthetic handoff interrupted"),
                        None,
                    );
                } else {
                    assert_eq!(child.wait()?.code(), Some(1));
                    assert_eq!(
                        other.execute(
                            "UPDATE check_runs SET status='running',launch_state='started'
                        WHERE id='prepared' AND launch_state='spawning'",
                            []
                        )?,
                        1
                    );
                    let mut evidence = json!({"capture_incomplete":false});
                    assert_eq!(
                        service.persist_completion(
                            "prepared",
                            "a",
                            Some(1),
                            false,
                            &mut evidence,
                            Duration::from_millis(1),
                            None
                        )?,
                        Some(1)
                    );
                }
            }
            assert_eq!(launched, outcome != "refused");
            assert_eq!(
                other.query_row(
                    "SELECT count(*) FROM task_comments WHERE id='saved'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                i64::from(!file_only)
            );
            drop(service);
            for restart in [false, true] {
                if restart {
                    crate::recovery::reconcile_prior_boot(&store)?;
                }
                for _ in 0..2 {
                    if managed {
                        assert!(
                            selected_check_tick(&other, &store.compatibility_bundles, "a").is_err()
                        );
                    } else {
                        let tick = selected_check_tick(&other, &store.compatibility_bundles, "a")?;
                        assert_ne!(tick, "run local");
                        if !restart {
                            assert_eq!(
                                tick,
                                match outcome {
                                    "refused" => "not_started",
                                    "exit" => "finished",
                                    _ => "uncertain",
                                }
                            );
                        }
                    }
                    let tx = other.transaction()?;
                    assert!(apply_retry(&tx, "a", Some("stale")).is_err());
                    let retry = apply_retry(&tx, "a", Some("prepared"));
                    if outcome == "refused" {
                        retry?;
                        assert!(retry_run(&tx, "a")?.is_none());
                        assert_eq!(
                            selected_authorized_on(
                                &tx,
                                &store.compatibility_bundles,
                                "a",
                                "local"
                            )?,
                            lifetime == "reusable"
                        );
                        assert!(apply_retry(&tx, "a", Some("prepared")).is_err());
                    } else {
                        assert!(retry.is_err());
                    }
                    // Keep the original evidence for the next automatic tick.
                    tx.rollback()?;
                }
            }
            if script {
                let marker = checkout.join("launches");
                if outcome == "refused" {
                    assert!(!marker.try_exists()?);
                } else {
                    assert_eq!(std::fs::read(marker)?.as_slice(), b"x");
                }
            }
            assert_eq!(
                other.query_row("SELECT count(DISTINCT id) FROM check_runs", [], |r| r
                    .get::<_, i64>(0))?,
                1
            );
            assert_eq!(
                other.query_row(
                    "SELECT EXISTS(SELECT 1 FROM trip_check_authorizations
                WHERE id='decision' AND consumed_at IS NOT NULL)",
                    [],
                    |r| r.get::<_, bool>(0)
                )?,
                lifetime == "once"
            );
            if lifetime == "family" {
                assert_eq!(
                    other.query_row(
                        "SELECT use_count FROM trip_check_permission_rules
                    WHERE id='rule'",
                        [],
                        |r| r.get::<_, i64>(0)
                    )?,
                    1
                );
            }
        }
        Ok(())
    }

    fn reselect(db: &rusqlite::Connection, single: bool) -> Result<()> {
        db.execute_batch(if single {
            "BEGIN IMMEDIATE;
             INSERT INTO workflow_check_selections(attempt_id,revision,check_id,selected_by,created_at)
             VALUES('a',2,'local','human','now');
             UPDATE workflow_result_bindings SET selected_check_revision=2 WHERE attempt_id='a';
             COMMIT;"
        } else {
            "BEGIN IMMEDIATE;
             INSERT INTO trip_selected_checks(attempt_id,revision,check_id,selected_by_generation_id,created_at)
             VALUES('a',2,'local','manager','now');
             UPDATE attempts SET selected_checks_revision=2 WHERE id='a';
             COMMIT;"
        })?;
        Ok(())
    }

    fn check_counts(db: &rusqlite::Connection) -> Result<(i64, i64, i64, i64)> {
        Ok(db.query_row(
            "SELECT (SELECT count(*) FROM check_runs),
              (SELECT count(*) FROM trip_check_authorizations WHERE consumed_at IS NOT NULL)
              + (SELECT count(*) FROM workflow_check_authorizations WHERE consumed_at IS NOT NULL),
              (SELECT coalesce(sum(use_count),0) FROM trip_check_permission_rules),
              (SELECT count(*) FROM recovery_records WHERE state='attention_required')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?)
    }

    mod race_permit {
        use std::sync::{Condvar, Mutex, PoisonError};

        const CONCURRENT_CASES: usize = 2;
        static ACTIVE_CASES: Mutex<usize> = Mutex::new(0);
        static CASE_FINISHED: Condvar = Condvar::new();

        pub(super) struct CasePermit;

        impl CasePermit {
            pub(super) fn acquire() -> Self {
                let active = ACTIVE_CASES.lock().unwrap_or_else(PoisonError::into_inner);
                let mut active = CASE_FINISHED
                    .wait_while(active, |active| *active >= CONCURRENT_CASES)
                    .unwrap_or_else(PoisonError::into_inner);
                *active += 1;
                Self
            }
        }

        impl Drop for CasePermit {
            fn drop(&mut self) {
                *ACTIVE_CASES.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
                CASE_FINISHED.notify_one();
            }
        }
    }
    use race_permit::CasePermit;

    // An interrupted tick can leave the callback, and the fixture state it owns, on this thread.
    struct HookReset(&'static std::thread::LocalKey<std::cell::Cell<Option<Box<dyn FnOnce()>>>>);

    impl Drop for HookReset {
        fn drop(&mut self) {
            drop(self.0.take());
        }
    }

    mod observation_races {
        use super::*;

        fn competing_work_wins(
            single: bool,
            window: &'static std::thread::LocalKey<std::cell::Cell<Option<Box<dyn FnOnce()>>>>,
            race: &'static str,
        ) -> Result<()> {
            // Declared first so the slot stays held until the fixture is removed.
            let _permit = CasePermit::acquire();
            let (root, _cleanup) = temp_root("check-observation");
            let lifetime = if race == "grant" { "task" } else { "once" };
            let app = sealed_check(&root, single, "/usr/bin/false", lifetime)?;
            let db = app.store.admission_connection()?;
            let writer = app.store.admission_connection()?;
            let input = app.paths.artifacts.join("worktrees/a/input");
            let checks = app.checks.clone();
            let task = || {
                db.query_row(
                    "SELECT json_array(t.version,t.attention,a.status,a.step_budget,
                          (SELECT count(*) FROM operation_receipts),
                          (SELECT count(*) FROM audit_events WHERE event_code IN
                            ('attempt.attention.changed','single_agent.attempt.held')))
                         FROM tasks t JOIN attempts a ON a.task_id=t.id WHERE a.id='a'",
                    [],
                    |r| r.get::<_, String>(0),
                )
            };
            let before = task()?;
            let _reset = HookReset(window);
            window.set(Some(Box::new(move || {
                match race {
                    "grant" => assert_eq!(writer.execute(
                        "UPDATE task_access_grants SET id='replacement' WHERE id='grant'", [],
                    ).unwrap(), 1),
                    "reselect" => reselect(&writer, single).unwrap(),
                    "direct" => {
                        let result = if single {
                            checks.run_single_agent_check("a", "local")
                        } else {
                            checks.run_selected("a", "local")
                        }.unwrap();
                        assert_eq!(result["exit_code"], 1, "{result}");
                        let winner: String = writer.query_row(
                            "SELECT id FROM check_runs WHERE status='finished'", [], |r| r.get(0),
                        ).unwrap();
                        assert_eq!(result["check_id"], winner);
                    }
                    "completion" => writer.execute_batch(
                        "INSERT INTO check_runs(id,attempt_id,candidate_hash,check_id,
                                   selected_check_revision,executable,arguments_json,cwd,status,launch_state,
                                   exit_code,freshness_state,inputs_hash,created_at,finished_at)
                                 SELECT 'competing',id,candidate_hash,'local',1,'/usr/bin/false','[]','.',
                                   'finished','finished',1,'failed','input','now','now' FROM attempts WHERE id='a';",
                    ).unwrap(),
                    "delete" => std::fs::remove_file(input).unwrap(),
                    "edit" => std::fs::write(input, "different").unwrap(),
                    _ => unreachable!(),
                }
            })));
            let result = crate::coordinator::tick(&app)?;
            assert!(window.take().is_none(), "{single} {race}: {result}");
            let won = matches!(race, "direct" | "completion");
            assert_eq!(SPAWN_ATTEMPTS.get(), usize::from(race == "direct"));
            assert_eq!(
                check_counts(&db)?,
                (i64::from(won), i64::from(race == "direct"), 0, 0)
            );
            if !matches!(race, "delete" | "edit") {
                assert_eq!(task()?, before, "{single} {race}: {result}");
            }
            match race {
                "grant" => assert_eq!(
                    task_access::grant_id_in(&db, "a")?.as_deref(),
                    Some("replacement")
                ),
                "reselect" => assert_eq!(
                    selected_identity(&db, "a", "local", !single)?
                        .unwrap()
                        .selected_revision,
                    2
                ),
                "completion" => assert_eq!(
                    db.query_row("SELECT id FROM check_runs", [], |r| r.get::<_, String>(0))?,
                    "competing"
                ),
                _ => {}
            }
            let app = reopen_check(app)?;
            for _ in 0..2 {
                crate::coordinator::tick(&app)?;
            }
            let runs = i64::from(won || race == "grant");
            assert_eq!(
                check_counts(&db)?,
                (
                    runs,
                    i64::from(race == "direct" || (single && race == "grant")),
                    0,
                    0
                )
            );
            assert_eq!(
                SPAWN_ATTEMPTS.get(),
                usize::from(matches!(race, "direct" | "grant"))
            );
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM audit_events WHERE entity_id='a' AND event_code IN
                          ('attempt.attention.changed','single_agent.attempt.held')",
                    [],
                    |r| r.get::<_, i64>(0),
                )?,
                1,
                "{single} {race}"
            );
            Ok(())
        }

        #[test]
        fn trip_before_reload_grant() -> Result<()> {
            competing_work_wins(false, &BEFORE_CHECK_RELOAD, "grant")
        }

        #[test]
        fn trip_before_reload_reselect() -> Result<()> {
            competing_work_wins(false, &BEFORE_CHECK_RELOAD, "reselect")
        }

        #[test]
        fn trip_before_reload_direct() -> Result<()> {
            competing_work_wins(false, &BEFORE_CHECK_RELOAD, "direct")
        }

        #[test]
        fn trip_before_reload_completion() -> Result<()> {
            competing_work_wins(false, &BEFORE_CHECK_RELOAD, "completion")
        }

        #[test]
        fn trip_before_reload_delete() -> Result<()> {
            competing_work_wins(false, &BEFORE_CHECK_RELOAD, "delete")
        }

        #[test]
        fn trip_before_reload_edit() -> Result<()> {
            competing_work_wins(false, &BEFORE_CHECK_RELOAD, "edit")
        }

        #[test]
        fn trip_before_reserve_grant() -> Result<()> {
            competing_work_wins(false, &BEFORE_CHECK_RESERVE, "grant")
        }

        #[test]
        fn trip_before_reserve_reselect() -> Result<()> {
            competing_work_wins(false, &BEFORE_CHECK_RESERVE, "reselect")
        }

        #[test]
        fn trip_before_reserve_direct() -> Result<()> {
            competing_work_wins(false, &BEFORE_CHECK_RESERVE, "direct")
        }

        #[test]
        fn trip_before_reserve_completion() -> Result<()> {
            competing_work_wins(false, &BEFORE_CHECK_RESERVE, "completion")
        }

        #[test]
        fn trip_before_reserve_delete() -> Result<()> {
            competing_work_wins(false, &BEFORE_CHECK_RESERVE, "delete")
        }

        #[test]
        fn trip_before_reserve_edit() -> Result<()> {
            competing_work_wins(false, &BEFORE_CHECK_RESERVE, "edit")
        }

        #[test]
        fn single_before_reload_grant() -> Result<()> {
            competing_work_wins(true, &BEFORE_CHECK_RELOAD, "grant")
        }

        #[test]
        fn single_before_reload_reselect() -> Result<()> {
            competing_work_wins(true, &BEFORE_CHECK_RELOAD, "reselect")
        }

        #[test]
        fn single_before_reload_direct() -> Result<()> {
            competing_work_wins(true, &BEFORE_CHECK_RELOAD, "direct")
        }

        #[test]
        fn single_before_reload_completion() -> Result<()> {
            competing_work_wins(true, &BEFORE_CHECK_RELOAD, "completion")
        }

        #[test]
        fn single_before_reload_delete() -> Result<()> {
            competing_work_wins(true, &BEFORE_CHECK_RELOAD, "delete")
        }

        #[test]
        fn single_before_reload_edit() -> Result<()> {
            competing_work_wins(true, &BEFORE_CHECK_RELOAD, "edit")
        }

        #[test]
        fn single_before_reserve_grant() -> Result<()> {
            competing_work_wins(true, &BEFORE_CHECK_RESERVE, "grant")
        }

        #[test]
        fn single_before_reserve_reselect() -> Result<()> {
            competing_work_wins(true, &BEFORE_CHECK_RESERVE, "reselect")
        }

        #[test]
        fn single_before_reserve_direct() -> Result<()> {
            competing_work_wins(true, &BEFORE_CHECK_RESERVE, "direct")
        }

        #[test]
        fn single_before_reserve_completion() -> Result<()> {
            competing_work_wins(true, &BEFORE_CHECK_RESERVE, "completion")
        }

        #[test]
        fn single_before_reserve_delete() -> Result<()> {
            competing_work_wins(true, &BEFORE_CHECK_RESERVE, "delete")
        }

        #[test]
        fn single_before_reserve_edit() -> Result<()> {
            competing_work_wins(true, &BEFORE_CHECK_RESERVE, "edit")
        }
    }

    #[test]
    fn sealed_check_inspection_leaves_other_projects_writable() -> Result<()> {
        for single in [false, true] {
            let (root, _cleanup) = temp_root("delayed-seal");
            let app = sealed_check(&root, single, "/usr/bin/false", "once")?;
            let db = app.store.admission_connection()?;
            let store = app.store.clone();
            DURING_SEALED_INSPECTION.set(Some(Box::new(move || {
                save_while_inspecting(store.clone(), "reservation");
                DURING_SEALED_INSPECTION.set(Some(Box::new(move || {
                    save_while_inspecting(store, "marker");
                })));
            })));
            let result = crate::coordinator::tick(&app)?;
            assert!(DURING_SEALED_INSPECTION.take().is_none(), "{result}");
            assert_eq!(result["result"]["exit_code"], 1, "{result}");
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM task_comments WHERE task_id='b'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                2
            );
            assert_eq!(
                db.query_row("SELECT version FROM tasks WHERE id='b'", [], |r| r
                    .get::<_, i64>(0))?,
                3
            );
            let app = reopen_check(app)?;
            crate::coordinator::tick(&app)?;
            assert_eq!(check_counts(&db)?, (1, 1, 0, 0));
            assert_eq!(SPAWN_ATTEMPTS.get(), 1);
        }
        Ok(())
    }

    #[test]
    fn run_controls_recheck_a_project_hold_before_check_spawn() -> Result<()> {
        let (root, _cleanup) = temp_root("project-check-hold");
        let (store, service) = seeded_service(&root, "prepared");
        store.lock()?.execute_batch(
            "UPDATE check_runs SET launch_state='reserved';
             INSERT INTO project_run_controls(project_id,started_at,paused,start_limit,
                    failure_limit,concurrency_limit,hold_checks) VALUES('p','now',0,5,2,1,1);",
        )?;
        let marker = root.join("spawned");
        let mut command = Command::new("/usr/bin/touch");
        command.arg(&marker);
        let error = service
            .spawn_reserved_check("prepared", "causal", &mut command, None, None)
            .unwrap_err();
        assert!(error.is::<ChecksHeld>(), "{error:#}");
        assert!(!marker.exists());
        Ok(())
    }

    #[test]
    fn task_access_cannot_spawn_a_check_after_selection_is_removed() {
        let (root, _cleanup) = temp_root("stale-task-check");
        let (store, service) = seeded_service(&root, "task-check");
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE check_runs SET launch_state='reserved',check_id='removed'",
                [],
            )
            .unwrap();
        let marker = root.join("spawned");
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "touch \"$1\"", "check"]).arg(&marker);
        for single_agent in [false, true] {
            let binding = SelectedCheckBinding {
                observed: None,
                automatic: false,
                rerun: None,
                schedule_limit: None,
                check_id: "removed".into(),
                selected_revision: 1,
                inputs_hash: "inputs".into(),
                acceptance_coverage: "[]".into(),
                authority: SelectedCheckAuthority::TaskAccess {
                    grant_id: "grant".into(),
                    single_agent,
                },
                exact_command_hash: "command".into(),
                scope_hash: "scope".into(),
            };
            let error = service
                .spawn_reserved_check("task-check", "causal", &mut command, None, Some(&binding))
                .unwrap_err();
            assert!(error.to_string().contains("changed"), "{error:#}");
        }
        assert!(!marker.exists());
        let launch_state: String = store
            .lock()
            .unwrap()
            .query_row("SELECT launch_state FROM check_runs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(launch_state, "reserved");
    }

    #[test]
    fn task_access_does_not_accept_a_late_success_after_revocation() {
        let (root, _cleanup) = temp_root("revoked-check");
        let (store, service) = seeded_service(&root, "revoked-check");
        store.lock().unwrap().execute_batch(
            "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,folder,scope_hash,state,created_at)
             VALUES('grant','t',1,'a','a','folder','scope','revoked','now');
             UPDATE check_runs SET status='running',launch_state='started',
                evidence_json=json_object('task_access_grant_id','grant');",
        ).unwrap();
        let mut evidence = serde_json::json!({});
        let result = service
            .persist_completion(
                "revoked-check",
                "a",
                Some(0),
                false,
                &mut evidence,
                Duration::from_secs(1),
                None,
            )
            .unwrap();
        assert_eq!(result, None);
        assert_eq!(evidence["task_access_stop_reason"], TASK_CHECK_STOP);
        let current: bool = store
            .lock()
            .unwrap()
            .query_row(
                "SELECT freshness_state='current' OR exit_code IS NOT NULL FROM check_runs",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!current);
    }

    #[test]
    fn desktop_receipt_cannot_convert_a_conflicting_marker_to_refusal() -> Result<()> {
        let (root, _cleanup) = temp_root("desktop-unknown");
        let app = sealed_check(&root, false, "/usr/bin/false", "once")?;
        let db = app.store.admission_connection()?;
        let writer = app.store.admission_connection()?;
        let candidate: String = db.query_row(
            "SELECT candidate_hash FROM attempts WHERE id='a'",
            [],
            |r| r.get(0),
        )?;
        let request = |app: &Application| {
            app.checks.run_selected_with_receipt(
                "desktop-uncertain",
                "a",
                "local",
                Some(&candidate),
            )
        };
        AFTER_MARKER.set(Some(Box::new(move || {
            assert_eq!(writer.execute(
                "UPDATE check_runs SET freshness_state='current' WHERE launch_state='spawning'", [],
            ).unwrap(), 1);
        })));
        let error = request(&app).unwrap_err();
        assert!(AFTER_MARKER.take().is_none());
        assert!(!error.is::<CheckedOperationRefused>());
        let pending = request(&app)?;
        assert_eq!(pending["state"], "reserved");
        assert!(pending.get("proven_nondelivery").is_none());
        assert_eq!(check_counts(&db)?, (1, 1, 0, 1));
        let app = reopen_check(app)?;
        crate::coordinator::tick(&app)?;
        assert_eq!(request(&app)?, pending);
        assert!(retry_check(&app).is_err());
        assert!(db.query_row(
            "SELECT c.status='recovery_required' AND c.freshness_state='current'
                AND json_extract(c.evidence_json,'$.capture_incomplete')=1
                AND c.launch_boot_identity IS NOT NULL AND c.finished_at IS NULL
                AND json_extract(r.detail_json,'$.replacement_allowed')=0
                AND (SELECT state FROM claims WHERE attempt_id='a')='unknown'
             FROM check_runs c JOIN recovery_records r ON r.attempt_id=c.attempt_id
               AND json_extract(r.detail_json,'$.check_id')=c.id",
            [],
            |r| r.get::<_, bool>(0),
        )?);
        assert_eq!(check_counts(&db)?, (1, 1, 0, 1));
        assert_eq!(SPAWN_ATTEMPTS.get(), 0);
        Ok(())
    }

    #[test]
    fn desktop_refusal_and_committed_retry_survive_clock_rollback() -> Result<()> {
        for lifetime in ["once", "reusable"] {
            let (root, _cleanup) = temp_root("desktop-refusal");
            let app = sealed_check(&root, false, "/usr/bin/false", lifetime)?;
            let db = app.store.admission_connection()?;
            let candidate: String = db.query_row(
                "SELECT candidate_hash FROM attempts WHERE id='a'",
                [],
                |r| r.get(0),
            )?;
            let request = |app: &Application| {
                app.checks.run_selected_with_receipt(
                    "desktop-check",
                    "a",
                    "local",
                    Some(&candidate),
                )
            };
            let input = app.paths.artifacts.join("worktrees/a/input");
            let changed = input.clone();
            BEFORE_MARKER.set(Some(Box::new(move || {
                std::fs::write(changed, "different").unwrap()
            })));
            assert!(request(&app).unwrap_err().is::<CheckedOperationRefused>());
            assert!(BEFORE_MARKER.take().is_none());
            assert_eq!(SPAWN_ATTEMPTS.get(), 0);
            let rejected = request(&app)?;
            assert_eq!(rejected["state"], "rejected");
            assert_eq!(rejected["proven_nondelivery"], true);
            let (run, proven) = retry_run(&db, "a")?.unwrap();
            assert!(proven);
            assert_eq!(rejected["check_id"], run);
            std::fs::write(input, "synthetic")?;
            let held = crate::coordinator::tick(&app)?;
            assert_eq!(held["status"], "not_started", "{held}");
            db.execute_batch(
                "UPDATE check_runs SET created_at='2099',finished_at='2099';
                 UPDATE audit_events SET created_at='2099' WHERE event_code='attempt.attention.changed';",
            )?;
            retry_check(&app)?;
            let retry = crate::coordinator::tick(&app)?;
            assert_eq!(retry["action"], "retry_enabled", "{retry}");
            let app = reopen_check(app)?;
            assert_eq!(request(&app)?, rejected);
            assert_eq!(
                db.query_row("SELECT status FROM check_runs WHERE id=?1", [&run], |r| {
                    r.get::<_, String>(0)
                },)?,
                "retry_superseded"
            );
            assert_eq!(
                app.checks.selected_authorized("a", "local")?,
                lifetime == "reusable"
            );
            if lifetime == "once" {
                assert!(app.checks.run_selected("a", "local").is_err());
                assert_eq!(check_counts(&db)?, (1, 1, 0, 0));
                decide_selected(&app, false, "replacement", true, "once")?;
            }
            let result = crate::coordinator::tick(&app)?;
            assert_eq!(result["result"]["exit_code"], 1, "{result}");
            let current =
                crate::coordinator::current_attention_hold(&db, "a", "needs_input")?.unwrap();
            assert_eq!(current.reason, "check_failed");
            let state = crate::workflow::state(&app.store)?;
            let row = state
                .trip_task_verification
                .iter()
                .find(|row| row["check_id"] == "local")
                .unwrap();
            assert_eq!(row["latest_run"]["id"], result["result"]["check_id"]);
            assert_eq!(row["latest_run"]["exit_code"], 1);
            let expected = crate::workflow::desktop_episode_key(
                "fixture",
                &serde_json::json!(["p", "t", ["hold", "a", "check_failed", current.event_id],]),
            );
            let workspace = crate::workflow::desktop_workspace(&app.store, "fixture", "boot")?;
            assert_eq!(
                workspace["notification_waits"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|wait| wait["id"] == expected && wait["kind"] == "blocker")
                    .count(),
                1
            );
            assert!(retry_check(&app).is_err());
            assert_eq!(request(&app)?, rejected);
            crate::coordinator::tick(&app)?;
            assert_eq!(SPAWN_ATTEMPTS.get(), 1);
            assert_eq!(
                check_counts(&db)?,
                (2, if lifetime == "once" { 2 } else { 0 }, 0, 0)
            );
        }
        Ok(())
    }

    #[test]
    fn sealed_single_agent_decisions_name_the_refusal_then_the_exit() -> Result<()> {
        let (root, _cleanup) = temp_root("single-refusal");
        let app = sealed_check(&root, true, "/usr/bin/false", "once")?;
        let db = app.store.admission_connection()?;
        let input = app.paths.artifacts.join("worktrees/a/input");
        let changed = input.clone();
        AFTER_MARKER.set(Some(Box::new(move || {
            std::fs::remove_file(changed).unwrap()
        })));
        let held = crate::coordinator::tick(&app)?;
        assert!(AFTER_MARKER.take().is_none());
        assert_eq!(held["action"], "held", "{held}");
        assert_eq!(SPAWN_ATTEMPTS.get(), 0);
        let refusal: String = db.query_row(
            "SELECT id FROM check_runs WHERE launch_state='proven_nondelivery'",
            [],
            |r| r.get(0),
        )?;
        std::fs::write(input, "synthetic")?;
        let app = reopen_check(app)?;
        let allowed = decide_selected(&app, true, "after-refusal", true, "once")?;
        assert_eq!(allowed.detail["refused_run_id"], refusal);
        let result = crate::coordinator::tick(&app)?;
        assert_eq!(result["result"]["exit_code"], 1, "{result}");
        crate::coordinator::tick(&app)?;
        let rerun = decide_selected(&app, true, "after-failure", true, "once")?;
        assert_eq!(rerun.detail["failed_run_id"], result["result"]["check_id"]);
        assert_eq!(SPAWN_ATTEMPTS.get(), 1);
        assert_eq!(check_counts(&db)?, (2, 2, 0, 0));
        Ok(())
    }

    #[test]
    fn scheduled_check_expired_original_bound_refuses_actual_spawn() {
        let (root, _cleanup) = temp_root("expired-check-spawn");
        let (store, service) = seeded_service(&root, "expired-check");
        store
            .lock()
            .unwrap()
            .execute("UPDATE check_runs SET launch_state='reserved'", [])
            .unwrap();
        let limit = ScheduledCheckLimit {
            occurrence: "occurrence".into(),
            grant: "grant".into(),
            task: "t".into(),
            attempt: "a".into(),
            wall_deadline: Utc::now() + chrono::Duration::seconds(30),
            monotonic_deadline: Instant::now(),
            command_deadline: Instant::now() + Duration::from_secs(30),
        };
        let marker = root.join("spawned");
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "touch \"$1\"", "check"]).arg(&marker);
        let error = service
            .spawn_reserved_check("expired-check", "causal", &mut command, Some(&limit), None)
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("original scheduled runtime allowance has ended"));
        assert!(!marker.exists());
        assert_eq!(
            store
                .lock()
                .unwrap()
                .query_row("SELECT launch_state FROM check_runs", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            "reserved"
        );
    }

    #[test]
    fn scheduled_check_delayed_monitor_entry_cannot_reset_original_deadline() {
        let (root, _cleanup) = temp_root("delayed-check-monitor");
        let (store, service) = seeded_service(&root, "delayed-check");
        let origin = Instant::now();
        let limit = ScheduledCheckLimit {
            occurrence: "occurrence".into(),
            grant: "grant".into(),
            task: "t".into(),
            attempt: "a".into(),
            wall_deadline: Utc::now() + chrono::Duration::seconds(30),
            monotonic_deadline: origin + Duration::from_millis(50),
            command_deadline: origin + Duration::from_secs(30),
        };
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "exit 0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, pgid) = spawn_check_process(&mut command).unwrap();
        let pid = child.id();
        child.wait().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE check_runs SET status='running' WHERE id='delayed-check'",
                [],
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(75));
        let result = service
            .complete_running_check(
                "delayed-check".into(),
                "a".into(),
                "causal".into(),
                CheckSpec {
                    executable: "/bin/sh".into(),
                    arguments: vec!["-c".into(), "exit 0".into()],
                    timeout_seconds: 30,
                    suite_version: 1,
                    cwd: ".".into(),
                },
                Some(limit),
                root.to_string_lossy().into_owned(),
                "candidate".into(),
                "unused-snapshot".into(),
                CheckDirectory::pin(&root.canonicalize().unwrap()).unwrap(),
                pid,
                "exited-check".into(),
                pgid,
                child,
                stdout,
                stderr,
                || Ok(vec![]),
            )
            .unwrap();
        assert_eq!(result["exit_code"], 0);
        assert_eq!(result["passed"], false);
        assert_eq!(result["timed_out"], false);
        assert!(result["evidence"]["schedule_stop_reason"]
            .as_str()
            .unwrap()
            .contains("original scheduled runtime allowance has ended"));
        assert!(origin.elapsed() < Duration::from_secs(5));
        assert_eq!(
            store
                .lock()
                .unwrap()
                .query_row("SELECT freshness_state FROM check_runs", [], |row| row
                    .get::<_, String>(
                    0
                ))
                .unwrap(),
            "failed"
        );
    }

    #[test]
    fn workspace_switch_check_refusal_requires_an_unspawned_reservation() -> Result<()> {
        let (root, _cleanup) = temp_root("refused-before-spawn");
        let (store, service) = seeded_service(&root, "candidate-check");
        let births = || {
            let db = store.lock()?;
            crate::service::shutdown::verify_check_births(&db, "fixture-boot")
        };
        service.finish_unspawned("candidate-check", "precondition_failed", "late failure")?;
        assert_eq!(
            durable_recovery_state(&store, "candidate-check").1,
            "spawning"
        );
        assert!(births().is_err());
        store.lock()?.execute_batch(
            "UPDATE check_runs SET launch_state='reserved',launch_boot_identity=NULL,evidence_json='{}'",
        )?;
        let error = service
            .verify_candidate("missing", "/fixture", "candidate")
            .unwrap_err();
        service.finish_unspawned("candidate-check", "precondition_failed", &error.to_string())?;
        let state = durable_recovery_state(&store, "candidate-check");
        assert_eq!(state.0, "precondition_failed");
        assert_eq!(state.1, "proven_nondelivery");
        births()?;
        crate::recovery::verify_installed_root_quiescent(&store)?;
        assert_eq!(
            store.lock()?.execute(
                "UPDATE check_runs SET status='retry_superseded'
                 WHERE id='candidate-check' AND status='precondition_failed'",
                [],
            )?,
            1
        );
        births()?;
        crate::recovery::verify_installed_root_quiescent(&store)?;
        store
            .lock()?
            .execute("UPDATE check_runs SET recovery_root_pid=123", [])?;
        assert!(births().is_err());
        assert!(crate::recovery::verify_installed_root_quiescent(&store).is_err());
        Ok(())
    }

    #[test]
    fn reservation_conflicts_survive_finish_and_inventory() -> Result<()> {
        for (mode, change) in [
            "evidence_json=json_object('stdout','partial')",
            "evidence_json=json_object('stderr','partial')",
            "evidence_json=json_object('observed_stop',1)",
            "evidence_json=json_object('capture_settlement',json_object('stdout_eof',1))",
            "evidence_json=json_object('capture_incomplete',0)",
            "evidence_json=json_object('delivery','unknown')",
            "evidence_json=json_object('other',1)",
            "elapsed_millis=0",
            "finished_at='then'",
            "exit_code=1",
            "launch_boot_identity='boot'",
            "recovery_root_pid=42",
            "recovery_process_group_id=42",
            "recovery_anchor_json='{}'",
            "freshness_state='current'",
            "freshness_state='failed'",
            "evidence_json='invalid'",
        ]
        .into_iter()
        .flat_map(|change| ["finish", "restart", "inventory"].map(|mode| (mode, change)))
        {
            let (root, _cleanup) = temp_root("conflicting-reservation");
            let (store, service) = seeded_service(&root, "reserved");
            let db = store.admission_connection()?;
            db.execute_batch(
                "UPDATE attempts SET candidate_hash='candidate',selected_checks_revision=1;
                 UPDATE check_runs SET launch_state='reserved',launch_boot_identity=NULL,
                    selected_check_revision=1,evidence_json=json_object('ownership','reserved');",
            )?;
            let edit = format!("UPDATE check_runs SET {change}");
            let evidence = "SELECT json_array(freshness_state,evidence_json,elapsed_millis,finished_at,exit_code,
                launch_boot_identity,recovery_root_pid,recovery_process_group_id,recovery_anchor_json)
                FROM check_runs";
            db.execute(&edit, [])?;
            let expected: String = db.query_row(evidence, [], |r| r.get(0))?;
            if mode == "finish" {
                service.finish_unspawned("reserved", "launch_failed", "refused")?;
            } else if mode == "restart" {
                crate::recovery::reconcile_prior_boot(&store)?;
            } else {
                db.execute_batch("UPDATE check_runs SET evidence_json=json_object('ownership','reserved'),finished_at=NULL,
                    freshness_state='unknown',elapsed_millis=NULL,exit_code=NULL,launch_boot_identity=NULL,recovery_root_pid=NULL,
                    recovery_process_group_id=NULL,recovery_anchor_json=NULL")?;
                let writer = store.admission_connection()?;
                crate::recovery::AFTER_CHECK_INVENTORY.set(Some(Box::new(move || {
                    writer.execute(&edit, []).unwrap();
                })));
                crate::recovery::reconcile_prior_boot(&store)?;
            }
            let reopened = Store::open(Path::new(db.path().unwrap()))?;
            assert!(crate::recovery::reconcile_prior_boot(&reopened)?.is_empty());
            assert_eq!(
                db.query_row(evidence, [], |r| r.get::<_, String>(0))?,
                expected
            );
            assert_eq!(retry_run(&db, "a")?, Some(("reserved".into(), false)));
            assert!(db.query_row(
                "SELECT status='recovery_required' AND (SELECT state FROM claims)='unknown'
                    AND (SELECT count(*) FROM recovery_records WHERE state='attention_required'
                        AND json_extract(detail_json,'$.replacement_allowed')=0)=1 FROM check_runs",
                [],
                |r| r.get::<_, bool>(0),
            )?);
        }
        Ok(())
    }

    #[test]
    fn conflicting_process_publication_rolls_back_and_recovers_once() -> Result<()> {
        let (root, _cleanup) = temp_root("reservation-process");
        let (store, _service) = seeded_service(&root, "reserved");
        let writer = store.admission_connection()?;
        writer.execute_batch(
            "UPDATE check_runs SET launch_state='reserved',launch_boot_identity=NULL,evidence_json='{}';
             INSERT INTO check_processes(check_id,pid,native_start_marker,process_group_id,last_seen_at)
               VALUES('reserved',42,'fixture-start',42,'now');
             CREATE TRIGGER refuse_recovery BEFORE INSERT ON recovery_records
               BEGIN SELECT RAISE(ABORT,'cannot publish hold'); END;",
        )?;
        let initial = durable_recovery_state(&store, "reserved");
        let error = crate::recovery::reconcile_prior_boot(&store).unwrap_err();
        assert!(format!("{error:#}").contains("cannot publish hold"));
        assert_eq!(durable_recovery_state(&store, "reserved"), initial);
        writer.execute_batch("DROP TRIGGER refuse_recovery;")?;
        let recovered = crate::recovery::reconcile_prior_boot(&store)?;
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0]["replacement_allowed"], false);
        assert!(crate::recovery::reconcile_prior_boot(&store)?.is_empty());
        let state = durable_recovery_state(&store, "reserved");
        assert_eq!(state.0, "recovery_required");
        assert_eq!(state.2, "needs_recovery");
        assert_eq!(state.3, "needs_recovery");
        assert_eq!(state.4, "unknown");
        assert_eq!(state.5, 1);
        assert!(writer.query_row(
            "SELECT EXISTS(SELECT 1 FROM check_processes WHERE check_id='reserved'
                AND pid=42 AND native_start_marker='fixture-start')",
            [],
            |r| r.get::<_, bool>(0),
        )?);
        Ok(())
    }

    #[test]
    fn local_check_permission_is_saved_at_reservation_and_ends_with_later_changes() -> Result<()> {
        const DENY: &str = "INSERT INTO trip_check_authorizations(id,attempt_id,check_id,selected_revision,
                exact_command_hash,scope_hash,decision,lifetime,created_at)
             SELECT 'later','a','local',1,detail_json->>'exact_command_hash',detail_json->>'scope_hash',
                'denied','once','2000' FROM audit_events WHERE event_code='task_access.local_check_reserved'";
        for (lifetime, withdrawal) in [
            (
                "once",
                "UPDATE trip_check_authorizations SET consumed_at=NULL",
            ),
            (
                "reusable",
                "UPDATE trip_check_authorizations SET lifetime='once'",
            ),
            (
                "family",
                "UPDATE trip_check_permission_rules SET revoked_at='now',revision=revision+1",
            ),
            ("task", "UPDATE task_access_grants SET state='revoked'"),
        ] {
            let (root, _cleanup) = temp_root("local-check-permission");
            // A family approval refuses the symlink some Linux systems install here.
            let program = Path::new("/usr/bin/true").canonicalize()?;
            let app = sealed_check(&root, false, program.to_str().unwrap(), lifetime)?;
            let mut db = app.store.admission_connection()?;
            // This fixture has no saved task terms for the local choice to reference.
            db.execute_batch(
                "PRAGMA foreign_keys=OFF;
                 INSERT INTO task_local_acceptance(grant_id,task_id,reserved_attempt,task_version,disposition)
                 SELECT 'grant',id,'a',version,'reserved' FROM tasks WHERE id='t';",
            )?;
            let launched = app.checks.run_selected("a", "local");
            // Only macOS can start the isolated command. Its reservation exists either way.
            assert_eq!(launched.is_ok(), cfg!(target_os = "macos"), "{launched:?}");
            assert_eq!(
                local_check_proof(&db, "a")?.is_some(),
                cfg!(target_os = "macos")
            );
            let run: String = db.query_row("SELECT id FROM check_runs", [], |row| row.get(0))?;
            let saved = local_check_permission(&db, "a", &run)?.context("Missing permission")?;
            db.execute_batch(
                "UPDATE attempts SET phase='awaiting_human_review' WHERE id='a';
                 UPDATE task_access_grants SET state='expired';",
            )?;
            assert_eq!(local_check_permission(&db, "a", &run)?, Some(saved));
            for change in [
                withdrawal,
                DENY,
                "UPDATE audit_events SET detail_json=json_set(detail_json,'$.inputs_hash','other')
                 WHERE event_code='task_access.local_check_reserved'",
                "DELETE FROM audit_events WHERE event_code='task_access.local_check_reserved'",
                "UPDATE delivery_workspaces SET generation='replaced'",
                "UPDATE trip_verification_checks SET timeout_seconds=timeout_seconds+1",
            ] {
                let tx = db.transaction()?;
                assert!(tx.execute(change, [])? > 0, "{lifetime}: {change}");
                assert!(
                    local_check_permission(&tx, "a", &run)?.is_none(),
                    "{lifetime}: {change}"
                );
                tx.rollback()?;
            }
        }
        Ok(())
    }

    #[test]
    fn exact_denial_wins_after_rollback_with_other_authority_available() -> Result<()> {
        for lifetime in ["once", "reusable", "family", "task"] {
            let (root, _cleanup) = temp_root("decision-order");
            let app = sealed_check(&root, false, "/usr/bin/false", lifetime)?;
            let db = app.store.admission_connection()?;
            if lifetime == "family" {
                decide_selected(&app, false, "spent", true, "once")?;
                db.execute(
                    "UPDATE trip_check_authorizations SET consumed_at='2099' WHERE lifetime='once'",
                    [],
                )?;
                assert!(app.checks.selected_authorized("a", "local")?);
            }
            db.execute("UPDATE trip_check_authorizations SET created_at='2099'", [])?;
            let peer = app.store.clone();
            crate::trip::BEFORE_CHECK_DECISION.set(Some(Box::new(move || {
                let result = crate::workflow::execute(
                    &peer,
                    &crate::domain::HumanCommand::AddTaskComment {
                        operation_id: "peer-comment".into(),
                        task_id: "b".into(),
                        body: "Independent save".into(),
                    },
                )
                .unwrap();
                assert_eq!(result.state, "comment_added");
            })));
            decide_selected(&app, false, "deny", false, "once")?;
            assert!(crate::trip::BEFORE_CHECK_DECISION.take().is_none());
            let app = reopen_check(app)?;
            decide_selected(&app, false, "deny", false, "once")?;
            assert!(db.query_row(
                "SELECT (SELECT count(*) FROM operation_receipts WHERE operation_id='deny')=1
                  AND (SELECT count(*) FROM trip_check_authorizations WHERE decision='denied')=1
                  AND (SELECT count(*) FROM task_comments WHERE task_id='b')=1",
                [],
                |r| r.get::<_, bool>(0),
            )?);
            db.execute_batch(
                "INSERT INTO trip_check_authorizations(id,attempt_id,check_id,selected_revision,
                    exact_command_hash,scope_hash,decision,lifetime,created_at)
                 SELECT 'other-scope',attempt_id,check_id,selected_revision,exact_command_hash,
                    'another-folder','approved','reusable','2101' FROM trip_check_authorizations WHERE decision='denied';",
            )?;
            for _ in 0..2 {
                crate::coordinator::tick(&app)?;
                assert!(!app.checks.selected_authorized("a", "local")?);
                assert!(app.checks.run_selected("a", "local").is_err());
                assert_eq!(
                    check_counts(&db)?,
                    (0, i64::from(lifetime == "family"), 0, 0)
                );
                assert_eq!(SPAWN_ATTEMPTS.get(), 0);
            }
            db.execute(
                "UPDATE trip_check_authorizations SET created_at='2100' WHERE decision='denied'",
                [],
            )?;
            decide_selected(&app, false, "new-choice", true, "once")?;
            let released = crate::coordinator::tick(&app)?;
            assert_eq!(
                released["action"], "check_approval_hold_released",
                "{released}"
            );
            let result = crate::coordinator::tick(&app)?;
            assert_eq!(result["result"]["exit_code"], 1, "{result}");
            assert_eq!(SPAWN_ATTEMPTS.get(), 1);
            assert_eq!(
                check_counts(&db)?,
                (1, 1 + i64::from(lifetime == "family"), 0, 0)
            );
        }
        Ok(())
    }

    #[test]
    fn decision_admission_serializes_with_a_winning_launch() -> Result<()> {
        for single in [false, true] {
            let (root, _cleanup) = temp_root("decision-admission");
            let app = sealed_check(&root, single, "/usr/bin/false", "once")?;
            let db = app.store.admission_connection()?;
            let peer = app.clone();
            if single {
                // The existing deferred Single agent command cannot replace
                // the approval for a check that is already reserved.
                BEFORE_MARKER.set(Some(Box::new(move || {
                    let error = decide_selected(&peer, true, "late", false, "once").unwrap_err();
                    assert!(
                        format!("{error:#}").contains("Check ownership or recovery changed"),
                        "{error:#}"
                    );
                })));
                assert_eq!(
                    app.checks.run_single_agent_check("a", "local")?["exit_code"],
                    1
                );
                assert!(BEFORE_MARKER.take().is_none());
            } else {
                // Open the authorization connection first. Its read snapshot
                // must end before the independent launch can win the gate.
                crate::trip::BEFORE_CHECK_DECISION.set(Some(Box::new(move || {
                    let result = peer.checks.run_selected("a", "local").unwrap();
                    assert_eq!(result["exit_code"], 1);
                })));
                decide_selected(&app, false, "late", false, "once")?;
                assert!(crate::trip::BEFORE_CHECK_DECISION.take().is_none());
                assert!(!app.checks.selected_authorized("a", "local")?);
            }
            let expected = i64::from(!single);
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM operation_receipts WHERE operation_id='late'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                expected
            );
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM audit_events WHERE operation_id='late'
                AND event_code IN ('trip.command.applied','workflow.command.applied')",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                expected
            );
            assert_eq!(SPAWN_ATTEMPTS.get(), 1);
            assert_eq!(check_counts(&db)?, (1, 1, 0, 0));
        }
        Ok(())
    }

    mod handoff_races {
        use super::*;

        #[derive(Clone, Copy, PartialEq)]
        enum RaceWindow {
            BeforeMarker,
            AfterMarker,
            BeforeFinalFiles,
        }

        fn selected_authority_is_rechecked(
            single: bool,
            window: RaceWindow,
            change: &'static str,
        ) -> Result<()> {
            // Declared first so the slot stays held until the fixture is removed.
            let _permit = CasePermit::acquire();
            let hook = match window {
                RaceWindow::BeforeMarker => &BEFORE_MARKER,
                RaceWindow::AfterMarker => &AFTER_MARKER,
                RaceWindow::BeforeFinalFiles => &BEFORE_FINAL_FILES,
            };
            let lifetime = match change {
                "grant" => "task",
                "rule" => "family",
                _ => "once",
            };
            let (root, _cleanup) = temp_root("marker-race");
            let app = sealed_check(&root, single, "/usr/bin/false", lifetime)?;
            let db = app.store.admission_connection()?;
            let writer = app.store.admission_connection()?;
            let input = app.paths.artifacts.join("worktrees/a/input");
            let store = app.store.clone();
            let last = window == RaceWindow::BeforeFinalFiles;
            let public_deny = change == "deny" && !single && window == RaceWindow::BeforeMarker;
            let retired_before_marker = change == "retired" && window == RaceWindow::BeforeMarker;
            let _marker_reset = retired_before_marker.then(|| {
                AFTER_MARKER.set(Some(Box::new(|| {})));
                HookReset(&AFTER_MARKER)
            });
            let peer = app.clone();
            let _reset = HookReset(hook);
            hook.set(Some(Box::new(move || {
                if last {
                    assert!(store.connection.try_lock().is_err());
                }
                match change {
                    "deny" if public_deny => {
                        decide_selected(&peer, false, "deny-reserved", false, "once").unwrap();
                    }
                    "deny" => {
                        let table = if single { "workflow_check_authorizations" } else { "trip_check_authorizations" };
                        assert_eq!(writer.execute(&format!(
                            "INSERT INTO {table}(id,attempt_id,check_id,selected_revision,
                                       exact_command_hash,scope_hash,decision,lifetime,created_at)
                                     SELECT 'later',attempt_id,check_id,selected_revision,exact_command_hash,
                                        scope_hash,'denied','once','1999' FROM {table} WHERE attempt_id='a'"
                        ), []).unwrap(), 1);
                    }
                    "rule" => assert_eq!(writer.execute(
                        "UPDATE trip_check_permission_rules SET revoked_at='now',revision=revision+1", [],
                    ).unwrap(), 1),
                    "grant" => assert_eq!(writer.execute(
                        "UPDATE task_access_grants SET id='another' WHERE id='grant'", [],
                    ).unwrap(), 1),
                    "selection" => reselect(&writer, single).unwrap(),
                    "end" => writer.execute_batch(
                        "INSERT INTO task_ends(task_id,end_id,version,choice,phase,reason,scope_hash,review_key,updated_at)
                                 VALUES('t','stop',1,'keep','held','End','scope','key','now');",
                    ).unwrap(),
                    // Finished controls do not change the selected check's active controls.
                    "retired" => writer.execute_batch(
                        "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
                                 VALUES('prior','a','main_checkout_verify','finished',1,'{}','now','now');",
                    ).unwrap(),
                    "delete" => std::fs::remove_file(input).unwrap(),
                    "edit" => std::fs::write(input, "different").unwrap(),
                    _ => unreachable!(),
                }
            })));
            let result = crate::coordinator::tick(&app)?;
            assert!(hook.take().is_none(), "{single} {change} {result}");
            assert_eq!(SPAWN_ATTEMPTS.get(), 0, "{change}");
            if retired_before_marker {
                assert!(
                    AFTER_MARKER.take().is_some(),
                    "retired task reached the spawn marker"
                );
            }
            if change == "retired" {
                let reason: String = db.query_row(
                    "SELECT launch_error FROM check_runs WHERE attempt_id='a'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(reason, crate::domain::ORIGINAL_FOLDER_RETIRED);
            }
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM operation_receipts WHERE operation_id='deny-reserved'",
                    [],
                    |r| r.get::<_, i64>(0),
                )?,
                i64::from(public_deny)
            );
            let uses = i64::from(
                lifetime == "once"
                    || (single && change == "grant" && window == RaceWindow::AfterMarker),
            );
            assert_eq!(
                check_counts(&db)?,
                (1, uses, i64::from(change == "rule"), 0),
                "{change}: {result}"
            );
            assert!(db.query_row(
                &format!(
                    "SELECT ({}) FROM check_runs c",
                    crate::recovery::CHECK_UNSPAWNED
                ),
                [],
                |r| r.get::<_, bool>(0),
            )?);
            if change == "deny" {
                let app = reopen_check(app)?;
                for _ in 0..2 {
                    crate::coordinator::tick(&app)?;
                }
                assert_eq!(check_counts(&db)?, (1, 1, 0, 0));
                assert_eq!(SPAWN_ATTEMPTS.get(), 0);
            }
            Ok(())
        }

        #[test]
        fn trip_before_marker_deny() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::BeforeMarker, "deny")
        }

        #[test]
        fn trip_before_marker_rule() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::BeforeMarker, "rule")
        }

        #[test]
        fn trip_before_marker_grant() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::BeforeMarker, "grant")
        }

        #[test]
        fn trip_before_marker_selection() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::BeforeMarker, "selection")
        }

        #[test]
        fn trip_before_marker_end() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::BeforeMarker, "end")
        }

        #[test]
        fn trip_before_marker_delete() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::BeforeMarker, "delete")
        }

        #[test]
        fn trip_before_marker_edit() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::BeforeMarker, "edit")
        }

        #[test]
        fn trip_after_marker_deny() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::AfterMarker, "deny")
        }

        #[test]
        fn trip_after_marker_rule() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::AfterMarker, "rule")
        }

        #[test]
        fn trip_after_marker_grant() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::AfterMarker, "grant")
        }

        #[test]
        fn trip_after_marker_selection() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::AfterMarker, "selection")
        }

        #[test]
        fn trip_after_marker_end() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::AfterMarker, "end")
        }

        #[test]
        fn trip_after_marker_delete() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::AfterMarker, "delete")
        }

        #[test]
        fn trip_after_marker_edit() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::AfterMarker, "edit")
        }

        #[test]
        fn trip_before_final_files_deny() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::BeforeFinalFiles, "deny")
        }

        #[test]
        fn trip_before_marker_retired() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::BeforeMarker, "retired")
        }

        #[test]
        fn trip_after_marker_retired() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::AfterMarker, "retired")
        }

        #[test]
        fn trip_before_final_files_retired() -> Result<()> {
            selected_authority_is_rechecked(false, RaceWindow::BeforeFinalFiles, "retired")
        }

        #[test]
        fn single_before_marker_deny() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::BeforeMarker, "deny")
        }

        #[test]
        fn single_before_marker_grant() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::BeforeMarker, "grant")
        }

        #[test]
        fn single_before_marker_selection() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::BeforeMarker, "selection")
        }

        #[test]
        fn single_before_marker_end() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::BeforeMarker, "end")
        }

        #[test]
        fn single_before_marker_delete() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::BeforeMarker, "delete")
        }

        #[test]
        fn single_before_marker_edit() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::BeforeMarker, "edit")
        }

        #[test]
        fn single_after_marker_deny() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::AfterMarker, "deny")
        }

        #[test]
        fn single_after_marker_grant() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::AfterMarker, "grant")
        }

        #[test]
        fn single_after_marker_selection() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::AfterMarker, "selection")
        }

        #[test]
        fn single_after_marker_end() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::AfterMarker, "end")
        }

        #[test]
        fn single_after_marker_delete() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::AfterMarker, "delete")
        }

        #[test]
        fn single_after_marker_edit() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::AfterMarker, "edit")
        }

        #[test]
        fn single_before_final_files_deny() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::BeforeFinalFiles, "deny")
        }

        #[test]
        fn single_before_marker_retired() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::BeforeMarker, "retired")
        }

        #[test]
        fn single_after_marker_retired() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::AfterMarker, "retired")
        }

        #[test]
        fn single_before_final_files_retired() -> Result<()> {
            selected_authority_is_rechecked(true, RaceWindow::BeforeFinalFiles, "retired")
        }
    }

    #[test]
    fn restart_respects_a_competing_check_finish() -> Result<()> {
        let (root, _cleanup) = temp_root("competing-finish");
        let (store, _service) = seeded_service(&root, "reserved");
        let writer = store.admission_connection()?;
        writer.execute_batch(
            "UPDATE check_runs SET launch_state='reserved',launch_boot_identity=NULL,
            evidence_json='{}'",
        )?;
        crate::recovery::AFTER_CHECK_INVENTORY.set(Some(Box::new(move || {
            writer
                .execute_batch(
                    "UPDATE check_runs SET status='finished',launch_state='finished',
                exit_code=1,finished_at='now'",
                )
                .unwrap();
        })));
        assert!(crate::recovery::reconcile_prior_boot(&store)?.is_empty());
        assert_eq!(durable_recovery_state(&store, "reserved").0, "finished");
        Ok(())
    }

    #[test]
    fn capture_marker_write_failure_prevents_spawn_and_restart_proves_nondelivery() {
        let (root, _cleanup) = temp_root("capture-before-spawn");
        let (store, service) = seeded_service(&root, "unspawned-check");
        store.lock().unwrap().execute_batch(
            "UPDATE check_runs SET launch_state='reserved',launch_boot_identity=NULL,evidence_json='{}';
             CREATE TRIGGER reject_capture_marker BEFORE UPDATE OF evidence_json ON check_runs
             WHEN json_extract(NEW.evidence_json,'$.capture_incomplete')=1
             BEGIN SELECT RAISE(ABORT, 'injected capture marker failure'); END;",
        ).unwrap();
        let started = root.join("spawned");
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "printf spawned > \"$1\"", "check"])
            .arg(&started);
        let error = service
            .spawn_reserved_check("unspawned-check", "causal", &mut command, None, None)
            .unwrap_err();
        assert!(format!("{error:#}").contains("injected capture marker failure"));
        assert!(!started.exists());
        assert_eq!(
            durable_recovery_state(&store, "unspawned-check").1,
            "reserved"
        );
        store
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER reject_capture_marker")
            .unwrap();
        drop(service);
        crate::recovery::reconcile_prior_boot(&store).unwrap();
        let state = durable_recovery_state(&store, "unspawned-check");
        assert_eq!(state.0, "launch_failed");
        assert_eq!(state.1, "proven_nondelivery");
        assert_eq!(state.4, "running");
        assert_eq!(state.5, 0);
    }

    #[test]
    fn proven_spawn_refusal_clears_provisional_capture_ownership() {
        let (root, _cleanup) = temp_root("spawn-refused");
        let (store, service) = seeded_service(&root, "refused-check");
        store.lock().unwrap().execute_batch(
            "UPDATE check_runs SET launch_state='reserved',launch_boot_identity=NULL,evidence_json='{}'",
        ).unwrap();
        let mut command = Command::new(root.join("missing-executable"));
        assert!(service
            .spawn_reserved_check("refused-check", "causal", &mut command, None, None)
            .is_err());
        let capture: Option<bool> = store.lock().unwrap().query_row(
            "SELECT json_extract(evidence_json,'$.capture_incomplete') FROM check_runs WHERE id='refused-check'",
            [], |row| row.get(0),
        ).unwrap();
        assert!(store
            .lock()
            .unwrap()
            .query_row(
                &format!(
                    "SELECT ({}) FROM check_runs c WHERE id='refused-check'",
                    crate::recovery::CHECK_UNSPAWNED
                ),
                [],
                |r| r.get::<_, bool>(0),
            )
            .unwrap());
        assert_ne!(capture, Some(true));
        drop(service);
        crate::recovery::reconcile_prior_boot(&store).unwrap();
        let state = durable_recovery_state(&store, "refused-check");
        assert_eq!(state.0, "launch_failed");
        assert_eq!(state.4, "running");
        assert_eq!(state.5, 0);
    }

    #[test]
    fn restart_before_completion_preserves_pre_spawn_capture_ownership() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};

        let (root, _cleanup) = temp_root("restart-before-completion");
        let (store, service) = seeded_service(&root, "interrupted-check");
        store.lock().unwrap().execute_batch(
            "UPDATE check_runs SET launch_state='reserved',launch_boot_identity=NULL,evidence_json='{}'",
        ).unwrap();
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "read -r release"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, pgid, _) = service
            .spawn_reserved_check("interrupted-check", "causal", &mut command, None, None)
            .unwrap();
        let pid = child.id();
        let start = service
            .start_marker(pid, Instant::now() + PROCESS_INSPECTION_TIMEOUT)
            .unwrap();
        record_current_anchor(&store, "interrupted-check", pid, pgid, &start);
        service
            .record_process("interrupted-check", pid, &start, pgid, std::process::id())
            .unwrap();
        store.lock().unwrap().execute("UPDATE check_runs SET status='running',launch_state='started' WHERE id='interrupted-check'", []).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        let (reader, writer) = UnixStream::pair().unwrap();
        // Model the descriptor inherited by an escaped writer before any
        // completion/cleanup path has recorded an EOF observation.
        child.stdout = Some(ChildStdout::from(OwnedFd::from(reader)));
        drop(child);
        drop(service);
        crate::recovery::reconcile_prior_boot(&store).unwrap();
        let error =
            crate::workflow::execute(&store, &recovery_command(&store, "interrupted-check"))
                .unwrap_err();
        assert!(error.to_string().contains("Check output may still be open"));
        assert_eq!(
            durable_recovery_state(&store, "interrupted-check").4,
            "unknown"
        );
        drop(writer);
        assert!(crate::recovery::verify_check_quiescent(&store, "interrupted-check").is_err());
    }

    #[test]
    fn early_execution_and_cleanup_errors_retain_output_until_durable_eof() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};

        for fail_at in [0, 1] {
            let (root, _cleanup) = temp_root("early-capture-error");
            let (store, service) = seeded_service(&root, "early-check");
            let (mut child, pid, pgid, start) = spawned_owned_child();
            record_current_anchor(&store, "early-check", pid, pgid, &start);
            child.kill().unwrap();
            child.wait().unwrap();
            store
                .lock()
                .unwrap()
                .execute(
                    "UPDATE check_runs SET status='running' WHERE id='early-check'",
                    [],
                )
                .unwrap();
            let (stdout, writer) = UnixStream::pair().unwrap();
            let (stderr, stderr_writer) = UnixStream::pair().unwrap();
            // Signal EOF even if a concurrent fork briefly inherits a writer.
            stderr_writer.shutdown(std::net::Shutdown::Write).unwrap();
            let mut observations = 0;
            let error = service
                .complete_running_check(
                    "early-check".into(),
                    "a".into(),
                    "causal".into(),
                    CheckSpec {
                        executable: "/bin/sh".into(),
                        arguments: vec![],
                        timeout_seconds: 1,
                        suite_version: 1,
                        cwd: ".".into(),
                    },
                    None,
                    root.to_string_lossy().into_owned(),
                    "candidate".into(),
                    "unused-snapshot".into(),
                    CheckDirectory::pin(&root.canonicalize().unwrap()).unwrap(),
                    pid,
                    start,
                    pgid,
                    child,
                    ChildStdout::from(OwnedFd::from(stdout)),
                    ChildStderr::from(OwnedFd::from(stderr)),
                    || {
                        let current = observations;
                        observations += 1;
                        if current == fail_at {
                            bail!("injected check inventory failure")
                        }
                        service.process_inventory()
                    },
                )
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("injected check inventory failure"));
            assert_eq!(observations, fail_at + 1);
            assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
            assert_eq!(
                durable_recovery_state(&store, "early-check").0,
                "recovery_required"
            );
            assert!(crate::recovery::verify_check_quiescent(&store, "early-check").is_err());
            let command = recovery_command(&store, "early-check");
            assert!(crate::workflow::execute(&store, &command).is_err());
            service.reap_pending_children().unwrap();
            assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
            writer.shutdown(std::net::Shutdown::Write).unwrap();
            service.reap_pending_children().unwrap();
            assert!(service.pending_captures.lock().unwrap().is_empty());
            let verified = crate::recovery::verify_check_quiescent(&store, "early-check").unwrap();
            assert_eq!(
                verified["capture_settlement"]["source"],
                "retained_output_eof"
            );
            crate::workflow::execute(&store, &command).unwrap();
            assert_eq!(durable_recovery_state(&store, "early-check").4, "running");
        }
    }

    #[test]
    fn spawned_group_survives_root_exit_before_completion() {
        use std::io::Write;

        let (root, _cleanup) = temp_root("fast-exit");
        let (store, service) = seeded_service(&root, "fast-check");
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "read -r release; printf 'finished'; exit 7"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, pgid) = spawn_check_process(&mut command).unwrap();
        let pid = child.id();
        let start = service
            .start_marker(pid, Instant::now() + PROCESS_INSPECTION_TIMEOUT)
            .unwrap();
        assert_eq!(unsafe { libc::getpgid(pid as libc::pid_t) }, pgid);
        let mut input = child.stdin.take().unwrap();
        writeln!(input, "finish").unwrap();
        drop(input);
        assert_eq!(child.wait().unwrap().code(), Some(7));
        assert!(unsafe { libc::getpgid(pid as libc::pid_t) } < 0);
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        service
            .record_process("fast-check", pid, &start, pgid, std::process::id())
            .unwrap();
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE check_runs SET status='running' WHERE id='fast-check'",
                [],
            )
            .unwrap();

        let result = service
            .complete_running_check(
                "fast-check".into(),
                "a".into(),
                "causal".into(),
                CheckSpec {
                    executable: "/bin/sh".into(),
                    arguments: vec![],
                    timeout_seconds: 1,
                    suite_version: 1,
                    cwd: ".".into(),
                },
                None,
                root.to_string_lossy().into_owned(),
                "candidate".into(),
                "unused-snapshot".into(),
                CheckDirectory::pin(&root.canonicalize().unwrap()).unwrap(),
                pid,
                start,
                pgid,
                child,
                stdout,
                stderr,
                || service.process_inventory(),
            )
            .unwrap();
        assert_eq!(result["exit_code"], 7);
        assert_eq!(result["passed"], false);
        assert_eq!(result["recovery_required"], false);
        assert_eq!(result["evidence"]["stdout"], "finished");
        assert_eq!(result["evidence"]["process_group_id"], pgid);
        let settlement: String = store.lock().unwrap().query_row(
            "SELECT json_extract(evidence_json,'$.capture_settlement.source') FROM check_runs WHERE id='fast-check'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(settlement, "retained_output_eof");
        assert!(service.pending_captures.lock().unwrap().is_empty());
        // The minimal fixture has no valid candidate, which must still fail
        // validation without turning a fully reaped check into unknown ownership.
        assert_eq!(result["evidence"]["candidate_unchanged"], false);
        assert_eq!(
            durable_recovery_state(&store, "fast-check"),
            (
                "finished".into(),
                "finished".into(),
                "running".into(),
                "none".into(),
                "running".into(),
                0,
            )
        );
        assert!(service.active_status().unwrap().is_empty());
    }

    #[test]
    fn process_inspection_bounds_hanging_children_and_rejects_incomplete_inventory() {
        let (root, _cleanup) = temp_root("inspection-bounds");
        let (_, service) = seeded_service(&root, "inspection-check");
        let began = Instant::now();
        let error = service
            .inspect_process_output(
                Command::new("/bin/sh").args(["-c", "printf 'partial'; exec sleep 30"]),
                Instant::now() + Duration::from_millis(100),
            )
            .unwrap_err();
        assert!(error.to_string().contains("deadline elapsed"));
        assert!(began.elapsed() < Duration::from_secs(3));
        service.reap_pending_children().unwrap();
        assert!(service.pending_children.lock().unwrap().is_empty());
        let oversized = service
            .inspect_process_output(
                Command::new("/bin/sh").args(["-c", "exec /usr/bin/yes inventory-output"]),
                Instant::now() + Duration::from_secs(5),
            )
            .unwrap_err();
        assert!(oversized.to_string().contains("output exceeded its limit"));
        assert!(parse_process_inventory(b"123 1 malformed".to_vec()).is_err());
        assert!(parse_process_inventory(vec![0xff]).is_err());
        assert!(parse_process_inventory(Vec::new()).is_err());
    }

    #[test]
    fn shared_pending_child_registry_reaps_late_exits_after_another_observation_error() {
        let (root, _cleanup) = temp_root("pending-children");
        let (_, service) = seeded_service(&root, "pending-check");
        let clone = service.clone();
        let first = Command::new("/bin/sh")
            .args(["-c", "exec sleep 0.1"])
            .spawn()
            .unwrap();
        let first_pid = first.id();
        let mut second = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        second.wait().unwrap();
        service.retain_child(first);
        service.retain_child(second);
        {
            let mut children = clone.pending_children.lock().unwrap();
            let result = reap_children_with(&mut children, |child| {
                if child.id() == first_pid {
                    Err(std::io::Error::other("injected wait failure"))
                } else {
                    child.try_wait()
                }
            });
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("could not reap retained check child"));
            assert_eq!(children.len(), 1);
            assert_eq!(children[0].id(), first_pid);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            clone.reap_pending_children().unwrap();
            if service.pending_children.lock().unwrap().is_empty() {
                break;
            }
            assert!(Instant::now() < deadline, "late child was not reaped");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn retained_output_writer_finishes_capture_with_a_durable_recovery_hold() {
        use std::{
            io::Write,
            os::{fd::OwnedFd, unix::net::UnixStream},
        };
        let (root, _cleanup) = temp_root("retained-writer");
        let (store, service) = seeded_service(&root, "retained-check");
        let (mut child, pid, pgid, start) = spawned_owned_child();
        record_current_anchor(&store, "retained-check", pid, pgid, &start);
        child.kill().unwrap();
        child.wait().unwrap();
        let (stdout_reader, mut stdout_writer) = UnixStream::pair().unwrap();
        let (stderr_reader, stderr_writer) = UnixStream::pair().unwrap();
        stdout_writer
            .write_all(b"output before the retained pipe")
            .unwrap();
        // Concurrent subprocesses can briefly inherit the writer. Signal EOF explicitly.
        stderr_writer.shutdown(std::net::Shutdown::Write).unwrap();
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE check_runs SET status='running' WHERE id='retained-check'",
                [],
            )
            .unwrap();
        let began = Instant::now();
        let result = service
            .complete_running_check(
                "retained-check".into(),
                "a".into(),
                "causal".into(),
                CheckSpec {
                    executable: "/bin/sh".into(),
                    arguments: vec![],
                    timeout_seconds: 1,
                    suite_version: 1,
                    cwd: ".".into(),
                },
                None,
                root.to_string_lossy().into_owned(),
                "candidate".into(),
                "unused-snapshot".into(),
                CheckDirectory::pin(&root.canonicalize().unwrap()).unwrap(),
                pid,
                start,
                pgid,
                child,
                ChildStdout::from(OwnedFd::from(stdout_reader)),
                ChildStderr::from(OwnedFd::from(stderr_reader)),
                || service.process_inventory(),
            )
            .unwrap();
        assert!(began.elapsed() < Duration::from_secs(10));
        assert_eq!(result["passed"], false);
        assert_eq!(result["recovery_required"], true);
        assert_eq!(result["evidence"]["capture_incomplete"], true);
        assert_eq!(
            result["evidence"]["stdout"],
            "output before the retained pipe"
        );
        assert_eq!(
            durable_recovery_state(&store, "retained-check"),
            (
                "recovery_required".into(),
                "cleanup_unknown".into(),
                "needs_recovery".into(),
                "needs_recovery".into(),
                "unknown".into(),
                1,
            )
        );
        assert_eq!(service.active_status().unwrap().len(), 1);
        let paths = crate::config::InstancePaths::resolve(Some(root.join("app"))).unwrap();
        paths.create().unwrap();
        let app = crate::operations::Application::new(
            paths,
            store.clone(),
            std::env::current_exe().unwrap(),
        )
        .unwrap();
        let coordinator_result = crate::coordinator::settle_selected_check_result(
            &app,
            "t",
            "a",
            "retained-check",
            result,
            None,
        )
        .unwrap();
        assert_eq!(coordinator_result["result"]["recovery_required"], true);
        assert_eq!(
            durable_recovery_state(&store, "retained-check").2,
            "needs_recovery"
        );
        assert_eq!(
            durable_recovery_state(&store, "retained-check").3,
            "needs_recovery"
        );
        let command = recovery_command(&store, "retained-check");
        assert!(crate::workflow::execute(&store, &command)
            .unwrap_err()
            .to_string()
            .contains("Check output may still be open"));
        assert_eq!(
            durable_recovery_state(&store, "retained-check").4,
            "unknown"
        );
        let clone = service.clone();
        clone.settle_pending_captures().unwrap();
        assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
        assert!(crate::recovery::verify_check_quiescent(&store, "retained-check").is_err());
        stdout_writer.shutdown(std::net::Shutdown::Write).unwrap();
        store.lock().unwrap().execute_batch(
            "CREATE TRIGGER reject_capture_settlement BEFORE UPDATE OF detail_json ON recovery_records
             BEGIN SELECT RAISE(ABORT, 'injected settlement failure'); END;",
        ).unwrap();
        assert!(clone
            .settle_pending_captures()
            .unwrap_err()
            .to_string()
            .contains("injected settlement failure"));
        assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
        assert!(crate::recovery::verify_check_quiescent(&store, "retained-check").is_err());
        store
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER reject_capture_settlement")
            .unwrap();
        clone.settle_pending_captures().unwrap();
        assert!(service.pending_captures.lock().unwrap().is_empty());
        let verified = crate::recovery::verify_check_quiescent(&store, "retained-check").unwrap();
        assert_eq!(
            verified["verification"]["source"],
            "generation_anchor_and_group_absent"
        );
        assert_eq!(
            verified["capture_settlement"]["source"],
            "retained_output_eof"
        );
        crate::workflow::execute(&store, &command).unwrap();
        assert_eq!(
            durable_recovery_state(&store, "retained-check").0,
            "reconciled_interrupted"
        );
        assert_eq!(
            durable_recovery_state(&store, "retained-check").4,
            "running"
        );
        assert_eq!(durable_recovery_state(&store, "retained-check").5, 0);
        let db = store.lock().unwrap();
        assert!(settled_check(&db, "a", "candidate", "retained-check").unwrap());
        assert!(!trip_checks_passed(&db, "a", "candidate").unwrap());
    }

    #[test]
    fn capture_write_failure_reaps_after_human_retry_supersedes_the_check() -> Result<()> {
        // Keep the regression name. A launched check cannot be superseded by Retry.
        let (root, _cleanup) = temp_root("capture-retry");
        let app = sealed_check(&root, false, "/usr/bin/true", "once")?;
        let db = app.store.admission_connection()?;
        let writer = app.store.admission_connection()?;
        let artifacts = app.checks.root.clone();
        BEFORE_MARKER.set(Some(Box::new(move || {
            let run: String = writer
                .query_row(
                    "SELECT id FROM check_runs WHERE status='launch_reserved'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            std::fs::create_dir(artifacts.join(run).join("stdout.log")).unwrap();
        })));
        let error = app.checks.run_selected("a", "local").unwrap_err();
        assert!(BEFORE_MARKER.take().is_none());
        assert!(
            error
                .to_string()
                .contains("check process ended but output capture failed"),
            "{error:#}"
        );
        let proof = |db: &rusqlite::Connection| -> Result<(String, String, String)> {
            Ok(db.query_row(
                "SELECT c.id,c.launch_error,c.recovery_anchor_json FROM check_runs c
                 JOIN attempts a ON a.id=c.attempt_id AND a.phase='checks'
                    AND a.candidate_hash=c.candidate_hash AND a.selected_checks_revision=c.selected_check_revision
                 WHERE c.check_id='local' AND c.status='finished' AND c.launch_state='capture_failed'
                   AND c.exit_code IS NULL AND c.freshness_state='failed' AND c.finished_at IS NOT NULL
                   AND json_extract(c.evidence_json,'$.capture_failure')=c.launch_error
                   AND c.launch_boot_identity IS NOT NULL
                   AND EXISTS(SELECT 1 FROM check_processes p WHERE p.check_id=c.id AND p.pid=c.recovery_root_pid)
                   AND (SELECT count(*) FROM trip_check_authorizations WHERE consumed_at IS NOT NULL)=1",
                [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        };
        let saved = proof(&db)?;
        assert!(format!("{error:#}").contains(saved.1.as_str()));
        assert_eq!(retry_run(&db, "a")?, Some((saved.0.clone(), false)));
        {
            let captures = app.checks.pending_captures.lock().unwrap();
            assert_eq!(captures.len(), 1);
            assert_eq!(captures[0].check_id, saved.0);
            assert!(captures[0].stdout.as_ref().unwrap().eof);
            assert!(captures[0].stderr.as_ref().unwrap().eof);
        }
        let held = crate::coordinator::tick(&app)?;
        assert_eq!(held["status"], "uncertain", "{held}");
        assert!(retry_check(&app).is_err());
        let mut writer = app.store.admission_connection()?;
        let tx = writer.transaction()?;
        assert!(apply_retry(&tx, "a", Some(&saved.0)).is_err());
        tx.rollback()?;
        app.checks.reap_pending_children()?;
        assert!(app.checks.pending_captures.lock().unwrap().is_empty());
        assert_eq!(app.drain_status()?["quiescent"], true);
        let app = reopen_check(app)?;
        crate::coordinator::tick(&app)?;
        assert_eq!(proof(&*app.store.lock()?)?, saved);
        assert_eq!(SPAWN_ATTEMPTS.get(), 1);
        assert_eq!(
            db.query_row("SELECT count(*) FROM check_runs", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        Ok(())
    }

    #[test]
    fn superseded_check_retains_output_until_both_readers_observe_eof() -> Result<()> {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};

        let (root, _cleanup) = temp_root("superseded-open-output");
        let paths = crate::config::InstancePaths::resolve(Some(root.join("instance")))?;
        paths.create()?;
        let (store, service) = seeded_service(&root.join("instance/state"), "superseded-check");
        let mut app = Application::new(paths, store.clone(), std::env::current_exe()?)?;
        app.checks = service.clone();
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE check_runs SET status='retry_superseded' WHERE id='superseded-check'",
                [],
            )
            .unwrap();
        let (stdout, stdout_writer) = UnixStream::pair().unwrap();
        let (stderr, stderr_writer) = UnixStream::pair().unwrap();
        service.retain_capture(PendingCapture {
            check_id: "superseded-check".into(),
            stdout: Some(PipeCapture::new(
                ChildStdout::from(OwnedFd::from(stdout)),
                0,
            )),
            stderr: Some(PipeCapture::new(
                ChildStderr::from(OwnedFd::from(stderr)),
                0,
            )),
            completion_error: None,
            unpersisted_processes: Vec::new(),
        });
        assert_eq!(app.drain_status()?["quiescent"], false);
        service.reap_pending_children()?;
        assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
        stdout_writer.shutdown(std::net::Shutdown::Write)?;
        service.reap_pending_children()?;
        assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
        assert_eq!(app.drain_status()?["quiescent"], false);
        stderr_writer.shutdown(std::net::Shutdown::Write)?;
        service.reap_pending_children()?;
        assert!(service.pending_captures.lock().unwrap().is_empty());
        assert_eq!(app.drain_status()?["quiescent"], true);
        Ok(())
    }

    #[test]
    fn retained_completion_failure_becomes_actionable_recovery_without_restart() {
        use std::io::Write;

        for failure in ["initial_eof", "final_completion"] {
            let (root, _cleanup) = temp_root(failure);
            let (store, service) = seeded_service(&root, "unsaved-check");
            let marker = root.join("executions");
            let mut command = Command::new("/bin/sh");
            command
                .args([
                    "-c",
                    "printf 'ran\\n' >> \"$1\"; read -r release; printf completed; exit 0",
                    "check",
                ])
                .arg(&marker)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let (mut child, pgid) = spawn_check_process(&mut command).unwrap();
            let pid = child.id();
            let start = service
                .start_marker(pid, Instant::now() + PROCESS_INSPECTION_TIMEOUT)
                .unwrap();
            record_current_anchor(&store, "unsaved-check", pid, pgid, &start);
            service
                .record_process("unsaved-check", pid, &start, pgid, std::process::id())
                .unwrap();
            store.lock().unwrap().execute(
                "UPDATE check_runs SET status='running',launch_state='started' WHERE id='unsaved-check'",
                [],
            ).unwrap();
            let mut input = child.stdin.take().unwrap();
            writeln!(input, "finish").unwrap();
            drop(input);
            assert_eq!(child.wait().unwrap().code(), Some(0));
            let stdout = child.stdout.take().unwrap();
            let stderr = child.stderr.take().unwrap();
            let trigger = if failure == "initial_eof" {
                "CREATE TRIGGER reject_completion BEFORE UPDATE OF evidence_json ON check_runs
                 WHEN json_extract(NEW.evidence_json,'$.capture_settlement.source')='retained_output_eof'
                 BEGIN SELECT RAISE(ABORT, 'injected completion persistence failure'); END;"
            } else {
                "CREATE TRIGGER reject_completion BEFORE UPDATE OF status ON check_runs
                 WHEN NEW.status IN ('finished','recovery_required')
                 BEGIN SELECT RAISE(ABORT, 'injected completion persistence failure'); END;"
            };
            store.lock().unwrap().execute_batch(trigger).unwrap();
            let error = service
                .complete_running_check(
                    "unsaved-check".into(),
                    "a".into(),
                    "causal".into(),
                    CheckSpec {
                        executable: "/bin/sh".into(),
                        arguments: vec![],
                        timeout_seconds: 1,
                        suite_version: 1,
                        cwd: ".".into(),
                    },
                    None,
                    root.to_string_lossy().into_owned(),
                    "candidate".into(),
                    "unused-snapshot".into(),
                    CheckDirectory::pin(&root.canonicalize().unwrap()).unwrap(),
                    pid,
                    start,
                    pgid,
                    child,
                    stdout,
                    stderr,
                    || service.process_inventory(),
                )
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("injected completion persistence failure"));
            assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
            let before_repair = durable_recovery_state(&store, "unsaved-check");
            assert_eq!(before_repair.0, "running");
            assert_eq!(before_repair.5, 0);

            // The completion caller performs no repair, as in the detached
            // browser worker. A failed reaper transaction must retain ownership.
            assert!(service
                .reap_pending_children()
                .unwrap_err()
                .to_string()
                .contains("injected completion persistence failure"));
            assert_eq!(
                durable_recovery_state(&store, "unsaved-check"),
                before_repair
            );
            assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
            store
                .lock()
                .unwrap()
                .execute_batch("DROP TRIGGER reject_completion")
                .unwrap();
            service.reap_pending_children().unwrap();
            assert!(service.pending_captures.lock().unwrap().is_empty());
            assert_eq!(
                durable_recovery_state(&store, "unsaved-check"),
                (
                    "recovery_required".into(),
                    "cleanup_unknown".into(),
                    "needs_recovery".into(),
                    "needs_recovery".into(),
                    "unknown".into(),
                    1,
                )
            );
            let (exit, freshness): (Option<i32>, String) = store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT exit_code,freshness_state FROM check_runs WHERE id='unsaved-check'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert!(exit.is_none());
            assert_eq!(freshness, "failed");
            let verified =
                crate::recovery::verify_check_quiescent(&store, "unsaved-check").unwrap();
            assert_eq!(
                verified["capture_settlement"]["source"],
                "retained_output_eof"
            );
            assert_eq!(service.active_status().unwrap().len(), 1);
            crate::workflow::execute(&store, &recovery_command(&store, "unsaved-check")).unwrap();
            assert_eq!(
                durable_recovery_state(&store, "unsaved-check").0,
                "reconciled_interrupted"
            );
            assert_eq!(durable_recovery_state(&store, "unsaved-check").4, "running");
            service.reap_pending_children().unwrap();
            assert!(service.active_status().unwrap().is_empty());
            assert_eq!(std::fs::read_to_string(marker).unwrap(), "ran\n");
        }
    }

    #[test]
    fn restarted_service_cannot_settle_lost_output_readers_on_the_same_boot() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};
        for fail_hold in [false, true] {
            let (root, _cleanup) = temp_root("lost-capture-owner");
            let (store, service) = seeded_service(&root, "lost-check");
            let (mut child, pid, pgid, start) = spawned_owned_child();
            record_current_anchor(&store, "lost-check", pid, pgid, &start);
            child.kill().unwrap();
            child.wait().unwrap();
            let (stdout, writer) = UnixStream::pair().unwrap();
            let (stderr, stderr_writer) = UnixStream::pair().unwrap();
            drop(stderr_writer);
            store
                .lock()
                .unwrap()
                .execute(
                    "UPDATE check_runs SET status='running' WHERE id='lost-check'",
                    [],
                )
                .unwrap();
            if fail_hold {
                store
                    .lock()
                    .unwrap()
                    .execute_batch(
                        "CREATE TRIGGER reject_cleanup_hold BEFORE UPDATE OF attention ON tasks
                     BEGIN SELECT RAISE(ABORT, 'injected final hold failure'); END;",
                    )
                    .unwrap();
            }
            let completion = service.complete_running_check(
                "lost-check".into(),
                "a".into(),
                "causal".into(),
                CheckSpec {
                    executable: "/bin/sh".into(),
                    arguments: vec![],
                    timeout_seconds: 1,
                    suite_version: 1,
                    cwd: ".".into(),
                },
                None,
                root.to_string_lossy().into_owned(),
                "candidate".into(),
                "unused-snapshot".into(),
                CheckDirectory::pin(&root.canonicalize().unwrap()).unwrap(),
                pid,
                start,
                pgid,
                child,
                ChildStdout::from(OwnedFd::from(stdout)),
                ChildStderr::from(OwnedFd::from(stderr)),
                || service.process_inventory(),
            );
            if fail_hold {
                assert!(completion
                    .unwrap_err()
                    .to_string()
                    .contains("injected final hold failure"));
                assert_eq!(durable_recovery_state(&store, "lost-check").0, "running");
                store
                    .lock()
                    .unwrap()
                    .execute_batch("DROP TRIGGER reject_cleanup_hold")
                    .unwrap();
            } else {
                assert_eq!(completion.unwrap()["recovery_required"], true);
            }
            assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
            drop(service);
            crate::recovery::reconcile_prior_boot(&store).unwrap();
            let restarted = CheckService::new(
                store.clone(),
                Supervisor::new(store.clone(), root.join("transcripts")),
                root.join("artifacts"),
            );
            restarted.reap_pending_children().unwrap();
            let error = crate::workflow::execute(&store, &recovery_command(&store, "lost-check"))
                .unwrap_err();
            assert!(error.to_string().contains("Check output may still be open"));
            drop(writer);
            restarted.reap_pending_children().unwrap();
            assert!(crate::recovery::verify_check_quiescent(&store, "lost-check").is_err());
            assert_eq!(durable_recovery_state(&store, "lost-check").4, "unknown");
        }
    }

    #[test]
    fn surviving_check_completion_keeps_ownership_and_rolls_back_hold_failures() {
        let (root, _cleanup) = temp_root("survivor-completion");
        let (store, service) = seeded_service(&root, "survivor-check");
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE check_runs SET status='running' WHERE id='survivor-check'",
                [],
            )
            .unwrap();
        let (mut child, pid, pgid, start) = spawned_owned_child();
        record_current_anchor(&store, "survivor-check", pid, pgid, &start);
        service
            .record_process("survivor-check", pid, &start, pgid, std::process::id())
            .unwrap();
        let mut evidence =
            serde_json::json!({"descendants_remained_after_kill":true,"capture_incomplete":false});
        store.lock().unwrap().execute_batch("CREATE TRIGGER reject_cleanup_hold BEFORE UPDATE OF attention ON tasks BEGIN SELECT RAISE(ABORT, 'injected hold failure'); END;").unwrap();
        let failed = service.persist_completion(
            "survivor-check",
            "a",
            None,
            true,
            &mut evidence,
            Duration::from_secs(3),
            None,
        );
        assert!(format!("{:#}", failed.unwrap_err()).contains("injected hold failure"));
        assert_eq!(
            durable_recovery_state(&store, "survivor-check").0,
            "running"
        );
        store
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER reject_cleanup_hold")
            .unwrap();
        service
            .persist_completion(
                "survivor-check",
                "a",
                Some(0),
                true,
                &mut evidence,
                Duration::from_secs(3),
                None,
            )
            .unwrap();
        let active = service.active_status().unwrap();
        let live = active[0]["live_pids"].as_array().unwrap();
        assert!(live
            .iter()
            .any(|value| value.as_u64() == Some(u64::from(pid))));
        let (exit, finished): (Option<i32>, Option<String>) = store
            .lock()
            .unwrap()
            .query_row(
                "SELECT exit_code,finished_at FROM check_runs WHERE id='survivor-check'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(exit.is_none() && finished.is_none());
        assert_eq!(
            durable_recovery_state(&store, "survivor-check").4,
            "unknown"
        );
        assert!(crate::recovery::verify_check_quiescent(&store, "survivor-check").is_err());
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
        child.wait().unwrap();
        assert!(crate::recovery::verify_check_quiescent(&store, "survivor-check").is_ok());
    }

    #[test]
    fn batch_rollback_cleanup_stops_observed_descendant_after_reparenting() -> Result<()> {
        use std::os::unix::process::ExitStatusExt;

        let (root, _cleanup) = temp_root("rollback-descendant");
        let (store, service) = seeded_service(&root, "rollback-check");
        let (mut child, group) = spawn_check_process(
            Command::new("/bin/sleep")
                .arg("10")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )?;
        let (mut descendant, new_group) =
            spawn_check_process(Command::new("/bin/sleep").arg("10"))?;
        let pid = child.id();
        let descendant_pid = descendant.id();
        assert_ne!(new_group, group);
        let start = crate::supervisor::native_start_marker(pid)?;
        let descendant_start = crate::supervisor::native_start_marker(descendant_pid)?;
        store.lock()?.execute_batch(&format!(
            "CREATE TEMP TRIGGER fail_process_batch BEFORE INSERT ON check_processes
             WHEN NEW.pid={descendant_pid} AND NEW.parent_pid={pid}
             BEGIN SELECT RAISE(ABORT,'batch rejected'); END;",
        ))?;
        let stdout = child.stdout.take().context("fixture stdout missing")?;
        let stderr = child.stderr.take().context("fixture stderr missing")?;
        let mut first_inventory = true;
        let completion = service.complete_running_check(
            "rollback-check".into(),
            "a".into(),
            "causal".into(),
            CheckSpec {
                executable: "/bin/sleep".into(),
                arguments: vec!["10".into()],
                timeout_seconds: 5,
                suite_version: 1,
                cwd: ".".into(),
            },
            None,
            root.to_string_lossy().into_owned(),
            "candidate".into(),
            "unused-snapshot".into(),
            CheckDirectory::pin(&root.canonicalize().unwrap()).unwrap(),
            pid,
            start.clone(),
            group,
            child,
            stdout,
            stderr,
            || {
                if !std::mem::take(&mut first_inventory) {
                    return service.process_inventory();
                }
                Ok(vec![
                    ProcessInfo {
                        pid,
                        start: start.clone(),
                        pgid: group,
                        ppid: std::process::id(),
                    },
                    // Only the first observation links this PID to the check. Cleanup uses real ps.
                    ProcessInfo {
                        pid: descendant_pid,
                        start: descendant_start.clone(),
                        pgid: group,
                        ppid: pid,
                    },
                ])
            },
        );
        let exit = reap_until(&mut descendant, Instant::now() + Duration::from_secs(1))?;
        if !exit {
            descendant.kill()?;
        }
        let status = descendant.wait()?;
        assert!(
            exit,
            "cleanup missed the observed PID outside the original group"
        );
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        assert!(format!("{:#}", completion.unwrap_err()).contains("batch rejected"));
        Ok(())
    }

    #[test]
    fn desktop_check_reservation_rechecks_the_reviewed_candidate() -> Result<()> {
        let (root, _cleanup) = temp_root("desktop-check-candidate");
        let (store, service) = seeded_service(&root, "seed-check");
        let request = CheckLaunchReceipt {
            rerun: None,
            launch: BrowserLaunchReceipt {
                operation_id: "reviewed-check",
                operation_kind: "check_run",
                input_hash: "input",
                entity_id: "selected",
            },
            attempt_id: "a",
            expected_candidate_hash: Some("reviewed"),
        };
        {
            let connection = store.lock()?;
            connection.execute(
                "UPDATE attempts SET candidate_hash='reviewed' WHERE id='a'",
                [],
            )?;
            request.require_candidate(&connection, "a")?;
            connection.execute(
                "UPDATE attempts SET candidate_hash='changed' WHERE id='a'",
                [],
            )?;
        }
        let spec = serde_json::from_value(serde_json::json!({"executable":"/usr/bin/true"}))?;
        let Err(error) = service.reserve("a", "selected", &spec, "new", None, Some(request)) else {
            bail!("a replacement candidate was accepted")
        };
        assert!(error.to_string().contains("candidate changed"));
        assert!(store
            .browser_launch_receipt("reviewed-check", "check_run", "input")?
            .is_none());
        assert_eq!(
            store.lock()?.query_row(
                "SELECT count(*) FROM check_runs WHERE id='new'",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            0
        );
        Ok(())
    }

    #[test]
    fn desktop_check_success_binds_selection_and_run_on_exact_replay() -> Result<()> {
        let (root, _cleanup) = temp_root("desktop-check-success");
        let (store, service) = seeded_service(&root, "seed-check");
        let mut previous = None;
        for (operation, selected, run) in [("one", "lint", "run-1"), ("two", "unit", "run-2")] {
            let hash = crate::store::json_hash(&serde_json::json!({
                "attempt_id":"a","check_id":selected,"expected_candidate_hash":"candidate"
            }))?;
            let request = CheckLaunchReceipt {
                rerun: None,
                launch: BrowserLaunchReceipt {
                    operation_id: operation,
                    operation_kind: "check_run",
                    input_hash: &hash,
                    entity_id: selected,
                },
                attempt_id: "a",
                expected_candidate_hash: Some("candidate"),
            };
            {
                let mut connection = store.lock()?;
                let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                reserve_browser_launch_receipt_in(
                    &tx,
                    request.launch,
                    serde_json::json!({
                        "attempt_id":"a","candidate_hash":"candidate",
                        "check_id":selected,"check_run_id":run
                    }),
                    &Utc::now().to_rfc3339(),
                )?;
                tx.commit()?;
            }
            let raw = running_check_result(run, "a", "candidate");
            assert!(raw.get("operation_id").is_none());
            assert!(raw.get("selected_check_id").is_none());
            let fresh = request.finalize_started(&store, raw.clone())?;
            assert_eq!(fresh["operation_id"], operation);
            assert_eq!(fresh["selected_check_id"], selected);
            assert_eq!(fresh["check_id"], run);
            assert_eq!(fresh["attempt_id"], "a");
            assert_eq!(fresh["candidate_hash"], "candidate");
            assert_eq!(service.replay_browser_check_receipt(request, raw)?, fresh);
            let replay =
                service.run_selected_with_receipt(operation, "a", selected, Some("candidate"))?;
            assert_eq!(replay, fresh);
            if let Some(other) = previous {
                assert!(service
                    .replay_browser_check_receipt(request, other)
                    .is_err());
                let swapped_run = running_check_result("run-1", "a", "candidate");
                assert!(service
                    .replay_browser_check_receipt(request, swapped_run)
                    .is_err());
                let mut wrong_selection = replay;
                wrong_selection["selected_check_id"] = "lint".into();
                assert!(service
                    .replay_browser_check_receipt(request, wrong_selection)
                    .is_err());
            }
            previous = Some(fresh);
        }
        assert_eq!(
            store
                .lock()?
                .query_row("SELECT count(*) FROM check_runs", [], |row| {
                    row.get::<_, i64>(0)
                })?,
            1
        );
        Ok(())
    }

    #[test]
    fn browser_check_replay_reports_only_proven_preflight_nondelivery() -> Result<()> {
        let (root, _cleanup) = temp_root("browser-check-replay");
        let (store, service) = seeded_service(&root, "seed-check");
        let check = "unselected-check";
        let preflight = "preflight-check";
        assert!(service.run_selected_browser(preflight, "a", check).is_err());
        let refused = service.run_selected_browser(preflight, "a", check)?;
        assert_eq!(refused["state"], "rejected");
        assert_eq!(refused["operation_id"], preflight);
        assert_eq!(refused["proven_nondelivery"].as_bool(), Some(true));

        let after_reservation = "reserved-check";
        let request_hash = crate::store::json_hash(&serde_json::json!({
            "attempt_id":"a","check_id":check,
        }))?;
        {
            let mut connection = store.lock()?;
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            assert!(matches!(
                reserve_browser_launch_receipt_in(
                    &tx,
                    BrowserLaunchReceipt {
                        operation_id: after_reservation,
                        operation_kind: "check_run",
                        input_hash: &request_hash,
                        entity_id: check,
                    },
                    serde_json::json!({"check_run_id":"seed-check"}),
                    &Utc::now().to_rfc3339(),
                )?,
                BrowserLaunchReservation::Reserved
            ));
            tx.commit()?;
        }
        store.finalize_browser_launch_receipt(
            after_reservation,
            "check_run",
            &request_hash,
            None,
            Some("failure after reservation".into()),
        )?;
        let uncertain = service.run_selected_browser(after_reservation, "a", check)?;
        assert_eq!(uncertain["state"], "rejected");
        assert_eq!(uncertain["reason"], "failure after reservation");
        assert_eq!(uncertain["operation_id"], after_reservation);
        assert_eq!(uncertain["proven_nondelivery"].as_bool(), Some(false));
        Ok(())
    }

    #[test]
    fn retained_capture_waits_for_descendant_discovered_in_second_cleanup_inventory() -> Result<()>
    {
        let (root, _cleanup) = temp_root("rollback-new-cleanup-descendant");
        let (store, service) = seeded_service(&root, "rollback-check");
        let (mut child, group) = spawn_check_process(
            Command::new("/bin/sleep")
                .arg("15")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )?;
        let (mut original, original_group) =
            spawn_check_process(Command::new("/bin/sleep").arg("15"))?;
        let (mut additional, escaped_group) =
            spawn_check_process(Command::new("/bin/sleep").arg("15"))?;
        let pid = child.id();
        let original_pid = original.id();
        let additional_pid = additional.id();
        assert_ne!(escaped_group, group);
        let start = crate::supervisor::native_start_marker(pid)?;
        let original_start = crate::supervisor::native_start_marker(original_pid)?;
        let additional_start = crate::supervisor::native_start_marker(additional_pid)?;
        store.lock()?.execute_batch(&format!(
            "CREATE TEMP TRIGGER fail_initial_batch BEFORE INSERT ON check_processes
             WHEN NEW.pid={original_pid} BEGIN SELECT RAISE(ABORT,'initial batch rejected'); END;",
        ))?;
        let stdout = child.stdout.take().context("fixture stdout missing")?;
        let stderr = child.stderr.take().context("fixture stderr missing")?;
        let mut cleanup_calls = 0;
        let completion = service.complete_running_check_with_cleanup_inventory(
            "rollback-check".into(), "a".into(), "causal".into(),
            CheckSpec {
                executable: "/bin/sleep".into(), arguments: vec!["15".into()],
                timeout_seconds: 5, suite_version: 1, cwd: ".".into(),
            },
            None, root.to_string_lossy().into_owned(), "candidate".into(),
            "unused-snapshot".into(), CheckDirectory::pin(&root.canonicalize()?)?, pid, start.clone(), group,
            child, stdout, stderr,
            || Ok(vec![ProcessInfo {
                pid: original_pid, start: original_start.clone(), pgid: group, ppid: pid,
            }]),
            || {
                cleanup_calls += 1;
                if cleanup_calls == 1 {
                    store.lock()?.execute_batch(&format!(
                        "DROP TRIGGER fail_initial_batch;
                         CREATE TEMP TRIGGER fail_additional_process BEFORE INSERT ON check_processes
                         WHEN NEW.pid={additional_pid}
                         BEGIN SELECT RAISE(ABORT,'additional process rejected'); END;
                         CREATE TEMP TRIGGER require_both_for_eof BEFORE UPDATE OF evidence_json ON check_runs
                         WHEN NEW.id='rollback-check'
                          AND json_extract(NEW.evidence_json,'$.capture_settlement') IS NOT NULL
                          AND (SELECT COUNT(*) FROM check_processes WHERE check_id=NEW.id
                               AND pid IN ({original_pid},{additional_pid})) != 2
                         BEGIN SELECT RAISE(ABORT,'EOF requires both process identities'); END;",
                    ))?;
                    bail!("first cleanup inventory unavailable")
                }
                Ok(vec![
                    ProcessInfo {
                        pid: original_pid, start: original_start.clone(),
                        pgid: original_group, ppid: std::process::id(),
                    },
                    ProcessInfo {
                        pid: additional_pid, start: additional_start.clone(),
                        pgid: escaped_group, ppid: original_pid,
                    },
                ])
            },
        );
        assert_eq!(cleanup_calls, 2);
        assert!(format!("{:#}", completion.unwrap_err()).contains("additional process rejected"));

        let mut owned_child = service
            .pending_children
            .lock()
            .unwrap()
            .pop()
            .context("retained check child missing")?;
        owned_child.kill()?;
        owned_child.wait()?;
        assert!(service.settle_pending_captures().is_err());
        assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
        let capture_settled = || -> Result<bool> {
            Ok(store.lock()?.query_row(
                "SELECT json_extract(evidence_json,'$.capture_settlement') IS NOT NULL
                 FROM check_runs WHERE id='rollback-check'",
                [],
                |row| row.get(0),
            )?)
        };
        assert!(!capture_settled()?);
        assert_eq!(
            durable_recovery_state(&store, "rollback-check").0,
            "recovery_required"
        );
        store
            .lock()?
            .execute_batch("DROP TRIGGER fail_additional_process")?;
        service.settle_pending_captures()?;
        assert!(service.pending_captures.lock().unwrap().is_empty());
        assert!(capture_settled()?);
        {
            let connection = store.lock()?;
            for (member, marker, pgid) in [
                (original_pid, &original_start, original_group),
                (additional_pid, &additional_start, escaped_group),
            ] {
                let (recorded, recorded_group): (String, i32) = connection.query_row(
                    "SELECT native_start_marker,process_group_id FROM check_processes
                     WHERE check_id='rollback-check' AND pid=?1",
                    [member],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert!(same_process_start(&recorded, marker));
                assert_eq!(recorded_group, pgid);
            }
        }
        original.kill()?;
        original.wait()?;
        let recovery = crate::recovery::verify_check_quiescent(&store, "rollback-check");
        additional.kill()?;
        additional.wait()?;
        let detail = recovery.unwrap_err().to_string();
        assert!(detail.contains("recorded check process identities remain live"));
        assert!(detail.contains(&format!("[{additional_pid},")));
        Ok(())
    }

    #[test]
    fn batch_rollback_preserves_descendant_when_both_cleanup_inventories_fail() -> Result<()> {
        for deny_persistence_retry in [false, true] {
            let (root, _cleanup) = temp_root("rollback-no-inventory");
            let (store, service) = seeded_service(&root, "rollback-check");
            let (mut child, group) = spawn_check_process(
                Command::new("/bin/sleep")
                    .arg("15")
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
            )?;
            let (mut descendant, escaped_group) =
                spawn_check_process(Command::new("/bin/sleep").arg("15"))?;
            let pid = child.id();
            let descendant_pid = descendant.id();
            assert_ne!(escaped_group, group);
            let start = crate::supervisor::native_start_marker(pid)?;
            let descendant_start = crate::supervisor::native_start_marker(descendant_pid)?;
            store.lock()?.execute_batch(&format!(
                "CREATE TEMP TRIGGER fail_process_batch BEFORE INSERT ON check_processes
                 WHEN NEW.pid={descendant_pid} BEGIN SELECT RAISE(ABORT,'batch rejected'); END;",
            ))?;
            let stdout = child.stdout.take().context("fixture stdout missing")?;
            let stderr = child.stderr.take().context("fixture stderr missing")?;
            let mut cleanup_calls = 0;
            let completion = service.complete_running_check_with_cleanup_inventory(
                "rollback-check".into(),
                "a".into(),
                "causal".into(),
                CheckSpec {
                    executable: "/bin/sleep".into(),
                    arguments: vec!["15".into()],
                    timeout_seconds: 5,
                    suite_version: 1,
                    cwd: ".".into(),
                },
                None,
                root.to_string_lossy().into_owned(),
                "candidate".into(),
                "unused-snapshot".into(),
                CheckDirectory::pin(&root.canonicalize().unwrap()).unwrap(),
                pid,
                start.clone(),
                group,
                child,
                stdout,
                stderr,
                || {
                    Ok(vec![
                        ProcessInfo {
                            pid,
                            start: start.clone(),
                            pgid: group,
                            ppid: std::process::id(),
                        },
                        ProcessInfo {
                            pid: descendant_pid,
                            start: descendant_start.clone(),
                            pgid: group,
                            ppid: pid,
                        },
                    ])
                },
                || {
                    cleanup_calls += 1;
                    if cleanup_calls == 1 {
                        let connection = store.lock()?;
                        assert_eq!(
                            connection.query_row(
                                "SELECT COUNT(*) FROM check_processes WHERE pid=?1",
                                [descendant_pid],
                                |row| row.get::<_, i64>(0),
                            )?,
                            0
                        );
                        if !deny_persistence_retry {
                            connection.execute_batch("DROP TRIGGER fail_process_batch")?;
                        }
                    }
                    bail!("injected cleanup inventory failure")
                },
            );
            let descendant_alive = descendant.try_wait()?.is_none();
            let root_alive = {
                let mut pending = service.pending_children.lock().unwrap();
                let child = pending
                    .first_mut()
                    .context("unverified child was not retained")?;
                let alive = child.try_wait()?.is_none();
                if alive {
                    child.kill()?;
                }
                child.wait()?;
                alive
            };
            if deny_persistence_retry {
                assert_eq!(
                    durable_recovery_state(&store, "rollback-check").0,
                    "recovery_required"
                );
                assert!(service.settle_pending_captures().is_err());
                let connection = store.lock()?;
                assert!(connection.query_row(
                    "SELECT json_extract(evidence_json,'$.capture_incomplete')
                     FROM check_runs WHERE id='rollback-check'",
                    [],
                    |row| row.get::<_, bool>(0),
                )?);
                connection.execute_batch("DROP TRIGGER fail_process_batch")?;
                drop(connection);
                service.settle_pending_captures()?;
            }
            let recovery = crate::recovery::verify_check_quiescent(&store, "rollback-check");
            if descendant_alive {
                descendant.kill()?;
            }
            descendant.wait()?;
            assert!(
                root_alive && descendant_alive,
                "cleanup signalled a process without fresh identity"
            );
            assert_eq!(cleanup_calls, 2);
            assert!(format!("{:#}", completion.unwrap_err()).contains("batch rejected"));
            let recovery_error = format!("{:#}", recovery.unwrap_err());
            assert!(recovery_error.contains("recorded check process identities remain live"));
            assert!(recovery_error.contains(&descendant_pid.to_string()));
            assert_eq!(
                durable_recovery_state(&store, "rollback-check"),
                (
                    "recovery_required".into(),
                    "delivery_unknown".into(),
                    "needs_recovery".into(),
                    "needs_recovery".into(),
                    "unknown".into(),
                    1,
                )
            );
            let connection = store.lock()?;
            let persisted: (String, i32, u32) = connection.query_row(
                "SELECT native_start_marker,process_group_id,parent_pid FROM check_processes
                 WHERE check_id='rollback-check' AND pid=?1",
                [descendant_pid],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(
                persisted,
                (canonical_start_marker(&descendant_start), group, pid)
            );
            let inspection: (String, String, bool) = connection.query_row(
                "SELECT json_extract(evidence_json,'$.pre_cleanup_inventory'),
                        json_extract(evidence_json,'$.post_cleanup_inventory'),
                        json_extract(evidence_json,'$.quiescence_verified')
                 FROM check_runs WHERE id='rollback-check'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(inspection, ("unknown".into(), "unknown".into(), false));
        }
        Ok(())
    }

    #[test]
    fn record_known_commits_matching_members_as_one_batch() -> Result<()> {
        let (root, _cleanup) = temp_root("batched-processes");
        let (store, service) = seeded_service(&root, "batched-check");
        let observed = parse_process_inventory(
            b"123 1 123 Mon Jan  5 09:08:07 2026\n124 123 123 Mon Jan  5 09:08:08 2026\n125 1 125 Mon Jan  5 09:08:09 2026\n".to_vec(),
        )?;
        let known = observed[..2]
            .iter()
            .map(|process| (process.pid, process.start.clone()))
            .collect();
        store.lock()?.execute_batch(
            "CREATE TEMP TRIGGER fail_process_batch BEFORE INSERT ON check_processes
             WHEN NEW.pid=124 BEGIN SELECT RAISE(ABORT,'batch rejected'); END;",
        )?;
        assert!(service
            .record_known("batched-check", &known, &observed)
            .is_err());
        assert_eq!(
            store
                .lock()?
                .query_row("SELECT COUNT(*) FROM check_processes", [], |row| row
                    .get::<_, i64>(0))?,
            0
        );
        store
            .lock()?
            .execute_batch("DROP TRIGGER fail_process_batch")?;
        service.record_known("batched-check", &known, &observed)?;
        let connection = store.lock()?;
        assert_eq!(
            connection.query_row(
                "SELECT group_concat(pid,',') FROM (SELECT pid FROM check_processes ORDER BY pid)",
                [],
                |row| row.get::<_, String>(0),
            )?,
            "123,124"
        );
        Ok(())
    }

    #[test]
    fn recording_process_reconciles_whitespace_without_merging_generations() {
        let (root, _cleanup) = temp_root("canonical-process");
        let (store, service) = seeded_service(&root, "canonical-check");
        let padded = "Mon Jan  5 09:08:07 2026";
        let canonical = "Mon Jan 5 09:08:07 2026";
        let different = "Mon Jan 5 09:08:08 2026";
        let observed =
            parse_process_inventory(format!("123 1 123 {padded}\n").into_bytes()).unwrap();
        assert_eq!(observed[0].start, canonical);

        service
            .record_process("canonical-check", 123, padded, 123, 1)
            .unwrap();
        service
            .record_process("canonical-check", 123, &observed[0].start, 123, 1)
            .unwrap();
        let rows = || {
            let connection = store.lock().unwrap();
            let mut statement = connection.prepare(
                "SELECT pid,native_start_marker,process_group_id,parent_pid,last_seen_at
                 FROM check_processes WHERE check_id='canonical-check' ORDER BY pid,native_start_marker",
            ).unwrap();
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i32>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            rows
        };
        let initial = rows();
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].1, canonical);
        {
            let connection = store.lock().unwrap();
            for (pid, marker) in [(123, padded), (123, different), (456, padded)] {
                connection.execute(
                    "INSERT INTO check_processes(check_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
                     VALUES('canonical-check',?1,?2,10,2,'historic')",
                    params![pid, marker],
                ).unwrap();
            }
            connection
                .execute_batch(
                    "CREATE TRIGGER reject_process_insert BEFORE INSERT ON check_processes
                 BEGIN SELECT RAISE(ABORT, 'injected process insert failure'); END;",
                )
                .unwrap();
        }
        let historic = rows();
        let error = service
            .record_process("canonical-check", 123, canonical, 321, 3)
            .unwrap_err();
        assert!(format!("{error:#}").contains("injected process insert failure"));
        assert_eq!(rows(), historic);
        store
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER reject_process_insert;")
            .unwrap();

        service
            .record_process("canonical-check", 123, canonical, 321, 3)
            .unwrap();
        let reconciled = rows();
        assert_eq!(reconciled.len(), 3);
        assert_eq!(reconciled[0].0, 123);
        assert_eq!(reconciled[0].1, canonical);
        assert_eq!(reconciled[0].2, 321);
        assert_eq!(reconciled[0].3, 3);
        assert_ne!(reconciled[0].4, "historic");
        assert_eq!(
            reconciled[1],
            (123, different.into(), 10, 2, "historic".into())
        );
        assert_eq!(
            reconciled[2],
            (456, padded.into(), 10, 2, "historic".into())
        );
    }

    #[test]
    fn fail_spawned_reconciles_process_generations_with_recovery_transaction() {
        let padded = "Mon Jan  5 09:08:07 2026";
        let canonical = "Mon Jan 5 09:08:07 2026";
        let different = "Mon Jan 5 09:08:08 2026";
        for rollback in [false, true] {
            let (root, _cleanup) = temp_root("canonical-failure");
            let (store, service) = seeded_service(&root, "failure-check");
            let (mut child, root_pid, pgid, _) = spawned_owned_child();
            {
                let connection = store.lock().unwrap();
                for marker in [padded, canonical, different] {
                    connection.execute(
                        "INSERT INTO check_processes(check_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
                         VALUES('failure-check',?1,?2,10,2,'historic')",
                        params![i64::from(root_pid), marker],
                    ).unwrap();
                }
                if rollback {
                    connection.execute_batch(
                        "CREATE TRIGGER reject_check_attention BEFORE UPDATE OF attention ON tasks
                         BEGIN SELECT RAISE(ABORT, 'injected transaction failure'); END;",
                    ).unwrap();
                }
            }
            let observations = std::cell::Cell::new(0);
            let error = service
                .fail_spawned_with_inventory(
                    "failure-check",
                    "a",
                    &mut child,
                    root_pid,
                    pgid,
                    None,
                    anyhow!("injected post-spawn failure"),
                    &HashMap::new(),
                    &mut Vec::new(),
                    || {
                        let call = observations.get();
                        observations.set(call + 1);
                        // Only the post-cleanup observation reaches the recovery transaction.
                        Ok(if call == 0 {
                            Vec::new()
                        } else {
                            vec![ProcessInfo {
                                pid: root_pid,
                                ppid: 3,
                                pgid,
                                start: padded.into(),
                            }]
                        })
                    },
                )
                .unwrap_err();
            assert_eq!(observations.get(), 2);
            assert!(child.try_wait().unwrap().is_some());
            let processes = {
                let connection = store.lock().unwrap();
                let mut statement = connection.prepare(
                    "SELECT native_start_marker,process_group_id,parent_pid,last_seen_at
                     FROM check_processes WHERE check_id='failure-check' AND pid=?1 ORDER BY native_start_marker",
                ).unwrap();
                let rows = statement
                    .query_map(params![i64::from(root_pid)], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i32>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, String>(3)?,
                        ))
                    })
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap();
                rows
            };
            if rollback {
                assert!(format!("{error:#}").contains("injected transaction failure"));
                assert_eq!(
                    processes,
                    vec![
                        (padded.into(), 10, 2, "historic".into()),
                        (canonical.into(), 10, 2, "historic".into()),
                        (different.into(), 10, 2, "historic".into()),
                    ]
                );
                assert_eq!(
                    durable_recovery_state(&store, "failure-check"),
                    (
                        "launch_reserved".into(),
                        "spawning".into(),
                        "running".into(),
                        "none".into(),
                        "running".into(),
                        0,
                    )
                );
            } else {
                assert!(error.to_string().contains("injected post-spawn failure"));
                assert_eq!(processes.len(), 2);
                assert_eq!(processes[0].0, canonical);
                assert_eq!(processes[0].1, pgid);
                assert_eq!(processes[0].2, 3);
                assert_ne!(processes[0].3, "historic");
                assert_eq!(processes[1], (different.into(), 10, 2, "historic".into()));
                assert_eq!(
                    durable_recovery_state(&store, "failure-check"),
                    (
                        "recovery_required".into(),
                        "delivery_unknown".into(),
                        "needs_recovery".into(),
                        "needs_recovery".into(),
                        "unknown".into(),
                        1,
                    )
                );
            }
        }
    }

    #[test]
    fn fail_spawned_commits_recovery_hold_atomically_when_inventory_is_unknown() {
        let (committed_root, _committed_cleanup) = temp_root("recovery");
        let (committed_store, committed_service) =
            seeded_service(&committed_root, "committed-check");
        let (mut child, root_pid, pgid, start) = spawned_owned_child();
        let error = committed_service
            .fail_spawned_with_inventory(
                "committed-check",
                "a",
                &mut child,
                root_pid,
                pgid,
                Some(&start),
                anyhow!("injected post-spawn failure"),
                &HashMap::new(),
                &mut Vec::new(),
                || Err(anyhow!("injected inventory failure")),
            )
            .unwrap_err();
        assert!(error.to_string().contains("injected post-spawn failure"));
        assert!(child.try_wait().unwrap().is_some());
        assert_eq!(
            durable_recovery_state(&committed_store, "committed-check"),
            (
                "recovery_required".into(),
                "delivery_unknown".into(),
                "needs_recovery".into(),
                "needs_recovery".into(),
                "unknown".into(),
                1,
            )
        );
        let detail: serde_json::Value = serde_json::from_str(
            &committed_store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT detail_json FROM recovery_records WHERE attempt_id='a'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(detail["kind"], "configured_check_delivery_unknown");

        let (rolled_back_root, _rolled_back_cleanup) = temp_root("recovery-rollback");
        let (rolled_back_store, rolled_back_service) =
            seeded_service(&rolled_back_root, "rolled-back-check");
        {
            let connection = rolled_back_store.lock().unwrap();
            connection
                .execute_batch(
                    "CREATE TRIGGER reject_check_attention
                 BEFORE UPDATE OF attention ON tasks
                 BEGIN
                   SELECT RAISE(ABORT, 'injected transaction failure');
                 END;",
                )
                .unwrap();
        }
        let (mut child, root_pid, pgid, start) = spawned_owned_child();
        let error = rolled_back_service
            .fail_spawned_with_inventory(
                "rolled-back-check",
                "a",
                &mut child,
                root_pid,
                pgid,
                Some(&start),
                anyhow!("injected post-spawn failure"),
                &HashMap::new(),
                &mut Vec::new(),
                || Err(anyhow!("injected inventory failure")),
            )
            .unwrap_err();
        assert!(format!("{error:#}").contains("injected transaction failure"));
        assert!(child.try_wait().unwrap().is_some());
        assert_eq!(
            durable_recovery_state(&rolled_back_store, "rolled-back-check"),
            (
                "launch_reserved".into(),
                "spawning".into(),
                "running".into(),
                "none".into(),
                "running".into(),
                0,
            )
        );
    }
}
