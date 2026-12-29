use super::{json_hash, valid_cmux_uuid, HistoryPaneRefused, Store};
use crate::domain::{HistoryPaneView, HistoryPaneViewState};
use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

pub(crate) struct HistoryPaneRequest<'a> {
    pub(crate) operation_id: &'a str,
    pub(crate) session_id: &'a str,
    pub(crate) transcript_epoch: &'a str,
    pub(crate) acknowledged_unknown_view_id: Option<&'a str>,
}

pub(crate) enum HistoryPaneReservation {
    Reserved(HistoryPaneView),
    Replayed(HistoryPaneView),
}

pub(crate) enum HistoryPaneFinish<'a> {
    Opened {
        workspace_id: &'a str,
        surface_id: &'a str,
    },
    Unknown {
        reason: &'a str,
    },
    FailedBeforeDelivery {
        reason: &'a str,
        retry_allowed: bool,
    },
}

const HISTORY_PANE_VIEW_COLUMNS: &str =
    "id,operation_id,session_id,role_generation_id,transcript_epoch,
    high_water_sequence,export_hash,service_boot_id,workspace_id,surface_id,state,failure_reason,
    retry_allowed,created_at,updated_at";

fn history_pane_view_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryPaneView> {
    let conversion = |index: usize, error: String| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, error.into())
    };
    Ok(HistoryPaneView {
        id: row.get(0)?,
        operation_id: row.get(1)?,
        session_id: row.get(2)?,
        role_generation_id: row.get(3)?,
        transcript_epoch: row.get(4)?,
        high_water_sequence: u64::try_from(row.get::<_, i64>(5)?)
            .map_err(|error| conversion(5, error.to_string()))?,
        export_hash: row.get(6)?,
        service_boot_id: row.get(7)?,
        workspace_id: row.get(8)?,
        surface_id: row.get(9)?,
        state: row
            .get::<_, String>(10)?
            .parse()
            .map_err(|error: String| conversion(10, error))?,
        failure_reason: row.get(11)?,
        retry_allowed: row.get(12)?,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
    })
}

fn history_pane_view_where(
    connection: &Connection,
    condition: &str,
    params: impl rusqlite::Params,
) -> Result<Option<HistoryPaneView>> {
    Ok(connection
        .query_row(
            &format!(
                "SELECT {HISTORY_PANE_VIEW_COLUMNS} FROM history_pane_views WHERE {condition}"
            ),
            params,
            history_pane_view_row,
        )
        .optional()?)
}

impl Store {
    /// A prior boot's in-flight history pane request may have reached cmux; it
    /// stays visible as unknown instead of being silently forgotten.
    pub(crate) fn retire_prior_boot_history_views(&self, service_boot_id: &str) -> Result<usize> {
        valid_cmux_uuid("history service boot", service_boot_id)?;
        let connection = self.lock()?;
        Ok(connection.execute(
            "UPDATE history_pane_views SET state='unknown',
                    failure_reason='AgentPane restarted before it recorded whether this history pane opened. Check cmux before opening another history pane.',
                    updated_at=?1
              WHERE service_boot_id<>?2 AND state='reserved'",
            params![Utc::now().to_rfc3339(), service_boot_id],
        )?)
    }

    /// Reserves one history pane request before any cmux call. Replaying the
    /// same operation returns its record and can never create another pane.
    /// While an earlier pane has an unknown outcome, a new request must name
    /// that exact record, so a second pane is always a deliberate choice.
    pub(crate) fn reserve_history_pane_view(
        &self,
        request: &HistoryPaneRequest<'_>,
        service_boot_id: &str,
    ) -> Result<HistoryPaneReservation> {
        valid_cmux_uuid("history operation", request.operation_id)?;
        valid_cmux_uuid("history session", request.session_id)?;
        valid_cmux_uuid("history epoch", request.transcript_epoch)?;
        if let Some(acknowledged) = request.acknowledged_unknown_view_id {
            valid_cmux_uuid("acknowledged history pane", acknowledged)?;
        }
        let request_hash = json_hash(&serde_json::json!({
            "session_id": request.session_id,
            "transcript_epoch": request.transcript_epoch,
            "acknowledged_unknown_view_id": request.acknowledged_unknown_view_id,
        }))?;
        let now = Utc::now().to_rfc3339();
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(existing) = history_pane_view_where(
            &transaction,
            "operation_id=?1",
            params![request.operation_id],
        )? {
            let stored_hash: String = transaction.query_row(
                "SELECT request_hash FROM history_pane_views WHERE id=?1",
                params![existing.id],
                |row| row.get(0),
            )?;
            if stored_hash != request_hash {
                bail!("operation ID was already used with different input")
            }
            return Ok(HistoryPaneReservation::Replayed(existing));
        }
        let role_generation_id: Option<String> = transaction
            .query_row(
                "SELECT role_generation_id FROM sessions WHERE id=?1",
                params![request.session_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow!("unknown session {}", request.session_id))?;
        if let Some(pending) = history_pane_view_where(
            &transaction,
            "session_id=?1 AND transcript_epoch=?2 AND state='reserved' ORDER BY created_at DESC,rowid DESC LIMIT 1",
            params![request.session_id, request.transcript_epoch],
        )? {
            bail!(HistoryPaneRefused(format!(
                "History pane request {} is still opening. Wait for it to finish before opening another.",
                pending.id
            )))
        }
        if let Some(unknown) = history_pane_view_where(
            &transaction,
            "session_id=?1 AND transcript_epoch=?2 AND state='unknown' ORDER BY created_at DESC,rowid DESC LIMIT 1",
            params![request.session_id, request.transcript_epoch],
        )? {
            if request.acknowledged_unknown_view_id != Some(unknown.id.as_str()) {
                bail!(HistoryPaneRefused(
                    "An earlier history pane may already be open. Check cmux before opening another history pane, then choose Open another history pane.".to_owned()
                ))
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        transaction.execute(
            "INSERT INTO history_pane_views(id,operation_id,request_hash,session_id,role_generation_id,transcript_epoch,
                high_water_sequence,service_boot_id,state,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,0,?7,'reserved',?8,?8)",
            params![
                id,
                request.operation_id,
                request_hash,
                request.session_id,
                role_generation_id,
                request.transcript_epoch,
                service_boot_id,
                now
            ],
        )?;
        let view = history_pane_view_where(&transaction, "id=?1", params![id])?
            .ok_or_else(|| anyhow!("reserved history pane disappeared"))?;
        transaction.commit()?;
        Ok(HistoryPaneReservation::Reserved(view))
    }

    pub(crate) fn bind_history_view_export(
        &self,
        view_id: &str,
        export_hash: &str,
        high_water_sequence: u64,
    ) -> Result<HistoryPaneView> {
        let connection = self.lock()?;
        let changed = connection.execute(
            "UPDATE history_pane_views SET export_hash=?1,high_water_sequence=?2,updated_at=?3
             WHERE id=?4 AND state='reserved'",
            params![
                export_hash,
                i64::try_from(high_water_sequence)?,
                Utc::now().to_rfc3339(),
                view_id
            ],
        )?;
        if changed != 1 {
            bail!("history pane reservation is no longer open")
        }
        history_pane_view_where(&connection, "id=?1", params![view_id])?
            .ok_or_else(|| anyhow!("unknown history pane {view_id}"))
    }

    /// Records the one outcome of a reserved pane request. Only a failure
    /// proven to precede delivery may offer a retry.
    pub(crate) fn finish_history_pane_view(
        &self,
        view_id: &str,
        outcome: HistoryPaneFinish<'_>,
    ) -> Result<HistoryPaneView> {
        let (state, workspace_id, surface_id, reason, retry_allowed) = match outcome {
            HistoryPaneFinish::Opened {
                workspace_id,
                surface_id,
            } => (
                HistoryPaneViewState::Opened,
                Some(workspace_id),
                Some(surface_id),
                None,
                false,
            ),
            HistoryPaneFinish::Unknown { reason } => (
                HistoryPaneViewState::Unknown,
                None,
                None,
                Some(reason),
                false,
            ),
            HistoryPaneFinish::FailedBeforeDelivery {
                reason,
                retry_allowed,
            } => (
                HistoryPaneViewState::Failed,
                None,
                None,
                Some(reason),
                retry_allowed,
            ),
        };
        let connection = self.lock()?;
        let changed = connection.execute(
            "UPDATE history_pane_views SET state=?1,workspace_id=?2,surface_id=?3,failure_reason=?4,
                    retry_allowed=?5,updated_at=?6
             WHERE id=?7 AND state='reserved'",
            params![
                state.as_str(),
                workspace_id,
                surface_id,
                reason,
                retry_allowed,
                Utc::now().to_rfc3339(),
                view_id
            ],
        )?;
        if changed != 1 {
            bail!("history pane outcome was already recorded")
        }
        history_pane_view_where(&connection, "id=?1", params![view_id])?
            .ok_or_else(|| anyhow!("unknown history pane {view_id}"))
    }

    pub(crate) fn history_pane_view(&self, view_id: &str) -> Result<HistoryPaneView> {
        valid_cmux_uuid("history pane", view_id)?;
        let connection = self.lock()?;
        history_pane_view_where(&connection, "id=?1", params![view_id])?
            .ok_or_else(|| anyhow!("unknown history pane {view_id}"))
    }

    pub(crate) fn history_pane_views(
        &self,
        session_id: &str,
        transcript_epoch: &str,
    ) -> Result<Vec<HistoryPaneView>> {
        let connection = self.lock()?;
        let mut statement = connection.prepare(&format!(
            "SELECT {HISTORY_PANE_VIEW_COLUMNS} FROM history_pane_views
             WHERE session_id=?1 AND transcript_epoch=?2 ORDER BY created_at DESC,rowid DESC LIMIT 20"
        ))?;
        let views = statement
            .query_map(params![session_id, transcript_epoch], history_pane_view_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(views)
    }
}
