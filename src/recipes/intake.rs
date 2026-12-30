#[cfg(test)]
use super::TEST_BEFORE_FIRE;
use super::{
    active_pin, materialize, recipe_family, single_agent_selection, validate_checks,
    validate_roles, visible_project,
};
use crate::store::Store;
use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub(super) fn parse_utc(input: &str) -> Result<DateTime<Utc>> {
    let parsed = DateTime::parse_from_rfc3339(input)
        .map_err(|_| anyhow!("UTC time must be a valid whole-second RFC3339 instant"))?
        .with_timezone(&Utc);
    if parsed.to_rfc3339_opts(SecondsFormat::Secs, true) != input {
        bail!("UTC time must use canonical YYYY-MM-DDTHH:MM:SSZ form")
    }
    Ok(parsed)
}

pub(super) fn period(cadence: &str) -> Result<Duration> {
    match cadence {
        "daily" => Ok(Duration::days(1)),
        "weekly" => Ok(Duration::weeks(1)),
        _ => bail!("cadence must be daily or weekly"),
    }
}

pub(super) fn next_after(
    anchor: DateTime<Utc>,
    cadence: &str,
    now: DateTime<Utc>,
) -> Result<String> {
    let step = period(cadence)?.num_seconds();
    let delta = now.signed_duration_since(anchor).num_seconds();
    let intervals = if now < anchor {
        0
    } else {
        delta
            .div_euclid(step)
            .checked_add(1)
            .ok_or_else(|| anyhow!("schedule time overflow"))?
    };
    let seconds = intervals
        .checked_mul(step)
        .ok_or_else(|| anyhow!("schedule time overflow"))?;
    let next = anchor
        .checked_add_signed(Duration::seconds(seconds))
        .ok_or_else(|| anyhow!("schedule time overflow"))?;
    Ok(next.to_rfc3339_opts(SecondsFormat::Secs, true))
}

pub(super) fn latest_fire(
    connection: &Connection,
    schedule_id: &str,
) -> Result<Option<DateTime<Utc>>> {
    connection
        .query_row(
            "SELECT MAX(scheduled_for_utc) FROM recipe_schedule_fires WHERE schedule_id=?1",
            [schedule_id],
            |row| row.get::<_, Option<String>>(0),
        )?
        .as_deref()
        .map(parse_utc)
        .transpose()
}

fn at_offset(first: DateTime<Utc>, step_seconds: i64, intervals: i64) -> Result<DateTime<Utc>> {
    let seconds = step_seconds
        .checked_mul(intervals)
        .ok_or_else(|| anyhow!("schedule time overflow"))?;
    first
        .checked_add_signed(Duration::seconds(seconds))
        .ok_or_else(|| anyhow!("schedule time overflow"))
}

fn expected_ineligibility(
    error: anyhow::Error,
    reason: &'static str,
) -> Result<Option<&'static str>> {
    if error.chain().any(|cause| cause.is::<rusqlite::Error>()) {
        Err(error)
    } else {
        Ok(Some(reason))
    }
}

pub(super) fn fire_ineligible(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    project_id: &str,
    revision_id: &str,
) -> Result<Option<&'static str>> {
    if let Err(error) = visible_project(connection, project_id) {
        return expected_ineligibility(error, "project_unavailable");
    }
    if recipe_family(connection, revision_id)? == "single_agent" {
        return match single_agent_selection(connection, project_id, revision_id) {
            Ok(_) => Ok(None),
            Err(error) => expected_ineligibility(error, "single_agent_recipe_pins_unavailable"),
        };
    }
    let current = match active_pin(connection, project_id) {
        Ok(pin) => pin,
        Err(error) => return expected_ineligibility(error, "project_configuration_inactive"),
    };
    let pin: Option<(String,String,String,String,String,String,String,String)> = connection.query_row(
        "SELECT rr.config_revision_id,rr.configuration_hash,rr.workflow_version,rr.workflow_hash,pr.config_revision_id,pr.configuration_hash,rr.required_check_ids_json,pr.roles_json
         FROM task_recipe_revisions rr JOIN task_recipes r ON r.id=rr.recipe_id
         JOIN project_profile_set_revisions pr ON pr.id=rr.profile_revision_id
         JOIN project_profile_sets p ON p.id=pr.profile_set_id
         WHERE rr.id=?1 AND r.project_id=?2 AND p.project_id=?2 AND r.archived_at IS NULL AND p.archived_at IS NULL",
        params![revision_id,project_id],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?)),
    ).optional()?;
    let Some((
        recipe_config,
        recipe_hash,
        version,
        workflow_hash,
        profile_config,
        profile_hash,
        checks,
        roles,
    )) = pin
    else {
        return Ok(Some("recipe_or_profile_unavailable"));
    };
    if current != (recipe_config.clone(), recipe_hash.clone())
        || current != (profile_config, profile_hash)
        || version != crate::workflow_resources::WORKFLOW_VERSION
        || workflow_hash != crate::workflow_resources::workflow_hash()
    {
        return Ok(Some("configuration_or_workflow_stale"));
    }
    let check_ids: Vec<String> = serde_json::from_str(&checks)?;
    if let Err(error) = validate_checks(connection, project_id, &recipe_config, &check_ids) {
        return expected_ineligibility(error, "required_check_unavailable");
    }
    let roles: Value = serde_json::from_str(&roles)?;
    if validate_roles(&roles).is_err() {
        return Ok(Some("profile_invalid"));
    }
    if !crate::trip::scheduled_team_current(connection, project_id, bundles)? {
        return Ok(Some("project_setup_required"));
    }
    if !crate::workflow::project_setup::matches_team(connection, project_id, &roles)? {
        return Ok(Some("project_team_changed"));
    }
    Ok(None)
}

pub fn scheduled_intake_tick(
    store: &Store,
    now: DateTime<Utc>,
    started_at: DateTime<Utc>,
) -> Result<usize> {
    scheduled_intake_tick_inner(store, now, started_at, None)
}

pub(crate) fn scheduled_intake_tick_gated(
    store: &Store,
    now: DateTime<Utc>,
    started_at: DateTime<Utc>,
    intake_lock: &Mutex<()>,
    dispatch_enabled: &AtomicBool,
    draining: &AtomicBool,
) -> Result<usize> {
    scheduled_intake_tick_inner(
        store,
        now,
        started_at,
        Some((intake_lock, dispatch_enabled, draining)),
    )
}

fn scheduled_intake_tick_inner(
    store: &Store,
    now: DateTime<Utc>,
    started_at: DateTime<Utc>,
    gate: Option<(&Mutex<()>, &AtomicBool, &AtomicBool)>,
) -> Result<usize> {
    store.require_execution_unheld("scheduled intake")?;
    let now_text = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    {
        let _intake = gate
            .map(|(lock, _, _)| lock.lock().map_err(|_| anyhow!("intake mutex is poisoned")))
            .transpose()?;
        if let Some((_, enabled, draining)) = gate {
            if !enabled.load(Ordering::SeqCst) || draining.load(Ordering::SeqCst) {
                return Ok(0);
            }
        }
        let mut connection = store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let held: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required')",
            [], |row| row.get(0),
        )?;
        if held {
            return Ok(0);
        }
        tx.commit()?;
    }
    let schedule_ids = {
        let connection = store.lock()?;
        let mut statement = connection.prepare(
            "SELECT s.id FROM recipe_schedules s JOIN projects p ON p.id=s.project_id
             WHERE p.internal_purpose IS NULL AND s.archived_at IS NULL AND s.paused=0
               AND s.mode='create_draft' AND s.active_authorization_id IS NULL
               AND s.next_fire_utc IS NOT NULL AND s.next_fire_utc<=?1
             ORDER BY s.next_fire_utc,s.id LIMIT 32",
        )?;
        let ids = statement
            .query_map([&now_text], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids
    };
    let mut processed = 0;
    for (_index, schedule_id) in schedule_ids.into_iter().enumerate() {
        #[cfg(test)]
        TEST_BEFORE_FIRE.with(|slot| {
            if let Some(hook) = slot.borrow_mut().as_mut() {
                hook(_index);
            }
        });
        let _intake = gate
            .map(|(lock, _, _)| lock.lock().map_err(|_| anyhow!("intake mutex is poisoned")))
            .transpose()?;
        if let Some((_, enabled, draining)) = gate {
            if !enabled.load(Ordering::SeqCst) || draining.load(Ordering::SeqCst) {
                break;
            }
        }
        let mut connection = store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The hold and fire now share SQLite's writer order, including holds committed after discovery.
        let held: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required')",
            [],
            |row| row.get(0),
        )?;
        if held {
            break;
        }
        let schedule: Option<(String, String, String, String)> = tx.query_row(
            "SELECT s.project_id,s.recipe_revision_id,s.cadence,s.next_fire_utc FROM recipe_schedules s JOIN projects p ON p.id=s.project_id
             WHERE s.id=?1 AND p.internal_purpose IS NULL AND s.paused=0 AND s.archived_at IS NULL AND s.mode='create_draft' AND s.active_authorization_id IS NULL AND s.next_fire_utc<=?2",
            params![schedule_id, now_text],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).optional()?;
        let Some((project_id, revision_id, cadence, next_text)) = schedule else {
            continue;
        };
        let first = parse_utc(&next_text)?;
        let step = period(&cadence)?.num_seconds();
        let due_count = now
            .signed_duration_since(first)
            .num_seconds()
            .div_euclid(step)
            .checked_add(1)
            .ok_or_else(|| anyhow!("schedule occurrence overflow"))?;
        let newest = at_offset(first, step, due_count - 1)?;
        let future = at_offset(first, step, due_count)?.to_rfc3339_opts(SecondsFormat::Secs, true);
        let eligible = newest >= started_at;
        let missed_count = if eligible { due_count - 1 } else { due_count };
        let missed_last = if missed_count > 0 {
            Some(
                at_offset(first, step, missed_count - 1)?
                    .to_rfc3339_opts(SecondsFormat::Secs, true),
            )
        } else {
            None
        };
        let fire_time = newest.to_rfc3339_opts(SecondsFormat::Secs, true);
        let missed_first = (missed_count > 0).then_some(next_text.as_str());
        let reason = if eligible {
            fire_ineligible(&tx, &store.compatibility_bundles, &project_id, &revision_id)?
        } else {
            Some("before_service_start")
        };
        let provisional = tx.execute(
            "INSERT INTO recipe_schedule_fires(schedule_id,scheduled_for_utc,recipe_revision_id,outcome,reason,missed_first_utc,missed_last_utc,missed_count,created_at)
             VALUES(?1,?2,?3,'missed',?4,?5,?6,?7,?8) ON CONFLICT(schedule_id,scheduled_for_utc) DO NOTHING",
            params![schedule_id,fire_time,revision_id,reason,missed_first,missed_last,missed_count,now_text],
        )?;
        if provisional == 1 {
            let (outcome, task_id) = if !eligible {
                ("missed".to_owned(), None)
            } else if reason.is_some() {
                ("skipped_ineligible".to_owned(), None)
            } else {
                (
                    "task_created".to_owned(),
                    Some(materialize(
                        &tx,
                        &store.compatibility_bundles,
                        &project_id,
                        &revision_id,
                        Some((&schedule_id, &fire_time)),
                        &now_text,
                    )?),
                )
            };
            tx.execute("UPDATE recipe_schedule_fires SET outcome=?1,task_id=?2 WHERE schedule_id=?3 AND scheduled_for_utc=?4",params![outcome,task_id,schedule_id,fire_time])?;
            let operation_id = format!("recipe-fire:{schedule_id}:{fire_time}");
            tx.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                VALUES(?1,?2,'service','recipe.schedule.fire','recipe_schedule',?3,?4,?5)",params![uuid::Uuid::new_v4().to_string(),operation_id,schedule_id,json!({"outcome":outcome,"task_id":task_id,"scheduled_for_utc":fire_time,"missed_count":missed_count}).to_string(),now_text])?;
        }
        tx.execute("UPDATE recipe_schedules SET next_fire_utc=?1,version=version+1,updated_at=?2 WHERE id=?3 AND next_fire_utc=?4",params![future,now_text,schedule_id,next_text])?;
        tx.commit()?;
        processed += 1;
    }
    Ok(processed)
}
