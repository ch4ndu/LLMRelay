use super::RECURRENCE_CAP;
use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::collections::BTreeMap;

/// A consumed plan or candidate report of this exact attempt, role and lane after
/// `after` (and before `before`), proven by the freeze that published it. Duplicate
/// and role-switch retirement also set `consumed_at` but complete no freeze.
pub(super) fn published_progress(
    connection: &Connection,
    attempt_id: &str,
    role: &str,
    lane_id: &str,
    after: i64,
    before: Option<i64>,
) -> Result<Option<(String, i64, String)>> {
    Ok(connection
        .query_row(
            "SELECT progress.id,progress.rowid,freeze.id FROM role_results progress
             JOIN role_generations rg ON rg.id=progress.role_generation_id
             JOIN freeze_intents freeze ON freeze.attempt_id=rg.attempt_id
               AND freeze.source_role_generation_id=progress.role_generation_id
               AND freeze.kind=CASE progress.outcome WHEN 'plan_ready' THEN 'plan' ELSE 'candidate' END
               AND freeze.state='complete' AND freeze.updated_at=progress.consumed_at
             JOIN snapshots published ON published.id=freeze.result_snapshot_id
               AND published.attempt_id=freeze.attempt_id AND published.kind=freeze.kind
               AND published.complete=1
             WHERE rg.attempt_id=?1 AND rg.role=?2 AND rg.lane_id=?3
               AND progress.outcome IN ('plan_ready','candidate_ready')
               AND progress.consumed_at IS NOT NULL AND progress.rowid>?4
               AND (?5 IS NULL OR progress.rowid<?5)
               AND NOT EXISTS(SELECT 1 FROM role_result_supersessions superseded
                              WHERE superseded.role_result_id=progress.id)
               AND NOT EXISTS(SELECT 1 FROM audit_events retired
                 WHERE retired.event_code='role_result.superseded'
                   AND retired.entity_kind='role_result' AND retired.entity_id=progress.id)
             ORDER BY progress.rowid DESC LIMIT 1",
            params![attempt_id, role, lane_id, after, before],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?)
}

pub(super) fn record_progress_reset(
    transaction: &Transaction<'_>,
    observation_id: &str,
    (result_id, result_rowid, freeze_intent_id): &(String, i64, String),
    now: &str,
) -> Result<()> {
    transaction.execute(
        "UPDATE attention_observations SET recurrence_count=0,reset_watermark_rowid=?1,
                reset_evidence_json=?2,last_seen_at=?3
         WHERE id=?4",
        params![
            result_rowid,
            serde_json::json!({
                "progress_result_id":result_id,
                "progress_result_rowid":result_rowid,
                "freeze_intent_id":freeze_intent_id,
            })
            .to_string(),
            now,
            observation_id
        ],
    )?;
    Ok(())
}

/// Whether the attempt is still held by a report of this exact role, lane and
/// outcome from that role's current binding; missing source evidence is unknown.
pub(super) fn current_block(
    connection: &Connection,
    attempt_id: &str,
    role: &str,
    lane_id: &str,
    outcome: &str,
) -> Result<Option<bool>> {
    let reason = if outcome == "needs_input" {
        "role_needs_input"
    } else {
        "role_blocked"
    };
    let source: Option<(String, String, Option<String>, Option<String>)> = connection
        .query_row(
            "SELECT t.attention,a.status,json_extract(hold.detail_json,'$.reason'),held.id
         FROM attempts a JOIN tasks t ON t.id=a.task_id
         LEFT JOIN audit_events hold ON hold.id=(SELECT latest.id FROM audit_events latest
             WHERE latest.event_code='attempt.attention.changed' AND latest.entity_kind='attempt'
               AND latest.entity_id=a.id ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
         LEFT JOIN role_results held ON held.id=json_extract(hold.detail_json,'$.result_id')
         WHERE a.id=?1",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((attention, status, hold_reason, held_result)) = source else {
        return Ok(None);
    };
    if attention != "needs_input" || status != "needs_input" {
        return Ok(Some(false));
    }
    if hold_reason.is_none() || (hold_reason.as_deref() == Some(reason) && held_result.is_none()) {
        return Ok(None);
    }
    Ok(Some(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
           JOIN audit_events hold ON hold.id=(
             SELECT latest.id FROM audit_events latest
             WHERE latest.event_code='attempt.attention.changed' AND latest.entity_kind='attempt'
               AND latest.entity_id=a.id
             ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
           JOIN role_results held ON held.id=json_extract(hold.detail_json,'$.result_id')
             AND held.role_generation_id=json_extract(hold.detail_json,'$.role_generation_id')
           JOIN role_generations rg ON rg.id=held.role_generation_id AND rg.attempt_id=a.id
           WHERE a.id=?1 AND t.attention='needs_input' AND a.status='needs_input'
             AND hold.created_at>=a.updated_at
             AND json_extract(hold.detail_json,'$.attention')='needs_input'
             AND json_extract(hold.detail_json,'$.reason')=?5
             AND rg.role=?2 AND rg.lane_id=?3 AND held.outcome=?4
             AND rg.status NOT IN ('replaced','revoked')
             AND NOT EXISTS(SELECT 1 FROM role_generations newer
               WHERE newer.attempt_id=rg.attempt_id AND newer.role=rg.role
                 AND newer.lane_id=rg.lane_id AND newer.generation>rg.generation))",
        params![attempt_id, role, lane_id, outcome, reason],
        |row| row.get(0),
    )?))
}

/// Counts this effective hold and earlier uncounted holds inside the transaction
/// consuming `result_id`; source watermarks prevent replays from counting again.
pub(crate) fn count_blocking_episode(
    connection: &Connection,
    result_id: &str,
    now: &str,
) -> Result<()> {
    if connection.is_autocommit() {
        bail!("blocking observations require the effective hold transaction")
    }
    let (attempt_id, role, lane_id, outcome, result_rowid): (String, String, String, String, i64) =
        connection.query_row(
            "SELECT rg.attempt_id,rg.role,rg.lane_id,rr.outcome,rr.rowid
         FROM role_results rr JOIN role_generations rg ON rg.id=rr.role_generation_id
         WHERE rr.id=?1",
            params![result_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
    reconcile_audited_blocking_episodes(
        connection,
        &attempt_id,
        Some((&role, &lane_id, &outcome)),
        Some(result_rowid),
        now,
    )
}

/// The hold audit, not consumption alone, proves an effective episode. A later
/// successful count folds older pending episodes before advancing its watermark.
pub(super) fn reconcile_audited_blocking_episodes(
    connection: &Connection,
    attempt_id: &str,
    key: Option<(&str, &str, &str)>,
    through: Option<i64>,
    now: &str,
) -> Result<()> {
    type Episode = (String, i64, String);
    let mut by_key: BTreeMap<(String, String, String), Vec<Episode>> = BTreeMap::new();
    {
        let mut statement = connection.prepare(
            "SELECT rg.role,rg.lane_id,rr.outcome,rr.id,rr.rowid,rg.id
             FROM audit_events hold INDEXED BY audit_events_entity
             JOIN role_results rr ON rr.id=json_extract(hold.detail_json,'$.result_id')
             JOIN role_generations rg ON rg.id=rr.role_generation_id
             LEFT JOIN attention_observations observation
               ON observation.entity_kind='role_lane' AND observation.kind='recurring_block'
               AND observation.entity_key=rg.attempt_id||':'||rg.role||':'||rg.lane_id||':'||rr.outcome
             WHERE hold.entity_kind='attempt' AND hold.entity_id=?1
               AND hold.event_code='attempt.attention.changed'
               AND json_extract(hold.detail_json,'$.attention')='needs_input'
               AND json_extract(hold.detail_json,'$.role_generation_id')=rg.id
               AND json_extract(hold.detail_json,'$.reason')=
                   CASE rr.outcome WHEN 'blocked' THEN 'role_blocked' ELSE 'role_needs_input' END
               AND rg.attempt_id=?1 AND rr.outcome IN ('blocked','needs_input')
               AND rr.consumed_at IS NOT NULL AND hold.created_at=rr.consumed_at
               AND (?2 IS NULL OR (rg.role=?2 AND rg.lane_id=?3 AND rr.outcome=?4))
               AND rr.rowid>MAX(COALESCE(observation.last_counted_result_rowid,0),
                               COALESCE(observation.reset_watermark_rowid,0))
               AND (?5 IS NULL OR rr.rowid<=?5)
             ORDER BY rr.rowid",
        )?;
        let rows = statement.query_map(
            params![
                attempt_id,
                key.map(|key| key.0),
                key.map(|key| key.1),
                key.map(|key| key.2),
                through
            ],
            |row| {
                Ok((
                    (
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ),
                    (
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, String>(5)?,
                    ),
                ))
            },
        )?;
        for row in rows {
            let (key, episode) = row?;
            by_key.entry(key).or_default().push(episode);
        }
    }
    for ((role, lane_id, outcome), episodes) in by_key {
        let entity_key = format!("{attempt_id}:{role}:{lane_id}:{outcome}");
        let stored: Option<(String, i64, Option<i64>, Option<i64>)> = connection
            .query_row(
                "SELECT id,recurrence_count,last_counted_result_rowid,reset_watermark_rowid
             FROM attention_observations WHERE entity_kind='role_lane'
               AND entity_key=?1 AND kind='recurring_block'",
                params![entity_key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let mut count = stored.as_ref().map_or(0, |row| row.1);
        let mut watermark = stored
            .as_ref()
            .and_then(|row| row.2.max(row.3))
            .unwrap_or_default();
        let mut reset: Option<(String, i64, String)> = None;
        for (_, rowid, _) in &episodes {
            if let Some(progress) = published_progress(
                connection,
                attempt_id,
                &role,
                &lane_id,
                watermark,
                Some(*rowid),
            )? {
                count = 0;
                reset = Some(progress);
            }
            count = (count + 1).min(RECURRENCE_CAP);
            watermark = *rowid;
        }
        let (result_id, result_rowid, generation_id) = episodes
            .last()
            .ok_or_else(|| anyhow!("audited episode group is empty"))?;
        let reset_rowid = reset.as_ref().map(|progress| progress.1);
        let reset_evidence = reset.as_ref().map(|(id, rowid, freeze)| {
            serde_json::json!({
                "progress_result_id":id,"progress_result_rowid":rowid,"freeze_intent_id":freeze,
            })
            .to_string()
        });
        if let Some((id, _, _, _)) = stored {
            connection.execute(
                "UPDATE attention_observations SET recurrence_count=?1,last_counted_result_id=?2,
                    last_counted_result_rowid=?3,evidence_fingerprint=?2,role_generation_id=?4,
                    last_seen_at=?5,reset_watermark_rowid=COALESCE(?7,reset_watermark_rowid),
                    reset_evidence_json=CASE WHEN ?7 IS NULL THEN reset_evidence_json ELSE ?8 END
                 WHERE id=?6",
                params![
                    count,
                    result_id,
                    result_rowid,
                    generation_id,
                    now,
                    id,
                    reset_rowid,
                    reset_evidence
                ],
            )?;
        } else {
            let task_id: String = connection.query_row(
                "SELECT task_id FROM attempts WHERE id=?1",
                params![attempt_id],
                |row| row.get(0),
            )?;
            connection.execute(
                "INSERT INTO attention_observations(id,entity_kind,entity_key,kind,task_id,attempt_id,
                    role,lane_id,role_generation_id,state,evidence_fingerprint,evidence_json,
                    first_seen_at,last_seen_at,observed_since,recurrence_count,last_counted_result_id,
                    last_counted_result_rowid,reset_watermark_rowid,reset_evidence_json)
                 VALUES(?1,'role_lane',?2,'recurring_block',?3,?4,?5,?6,?7,'candidate',?8,?9,?10,?10,?10,
                        ?11,?8,?12,?13,?14)", params![uuid::Uuid::new_v4().to_string(),entity_key,task_id,
                    attempt_id,role,lane_id,generation_id,result_id,serde_json::json!({"outcome":outcome}).to_string(),
                    now,count,result_rowid,reset_rowid,reset_evidence],
            )?;
        }
    }
    Ok(())
}
