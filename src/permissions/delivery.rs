use super::{
    permission_lifecycle_event, provider_response, release_after_native_resolution, PermissionCall,
};
use crate::store::Store;
use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

pub fn expire_prior_boot(store: &Store, service_boot_id: &str) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ids = {
        let mut statement = transaction.prepare(
            "SELECT id FROM permission_requests
             WHERE service_boot_id!=?1 AND delivery_state NOT IN ('delivered','unknown','expired','not_delivered')",
        )?;
        let rows = statement
            .query_map(params![service_boot_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut changed = 0;
    for id in ids {
        changed += expire_request(
            &transaction,
            &id,
            "service restarted before local response delivery",
            &now,
            Some("expired"),
        )?;
    }
    transaction.commit()?;
    Ok(changed)
}

pub fn expire_deadlines(store: &Store) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ids = {
        let mut statement = transaction.prepare(
            "SELECT id FROM permission_requests
             WHERE deadline_at<=?1 AND delivery_state NOT IN ('delivered','unknown','expired','not_delivered','deny_required')",
        )?;
        let rows = statement
            .query_map(params![now], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut changed = 0;
    for id in ids {
        changed += expire_request(
            &transaction,
            &id,
            "permission request deadline elapsed",
            &now,
            None,
        )?;
    }
    transaction.commit()?;
    Ok(changed)
}

pub fn expire_session(store: &Store, session_id: &str, reason: &str) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ids = permission_ids(
        &transaction,
        "SELECT id FROM permission_requests WHERE session_id=?1 AND delivery_state NOT IN ('delivered','unknown','expired','not_delivered','deny_required')",
        session_id,
    )?;
    let mut changed = 0;
    for id in ids {
        changed += expire_request(&transaction, &id, reason, &now, None)?;
    }
    transaction.commit()?;
    Ok(changed)
}

pub fn expire_connection(store: &Store, connection_nonce: &str, reason: &str) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ids = permission_ids(
        &transaction,
        "SELECT id FROM permission_requests WHERE connection_nonce=?1 AND delivery_state NOT IN ('delivered','unknown','expired','not_delivered')",
        connection_nonce,
    )?;
    let mut changed = 0;
    for id in ids {
        changed += expire_request(&transaction, &id, reason, &now, Some("not_delivered"))?;
    }
    transaction.commit()?;
    Ok(changed)
}

pub fn expire_generation(
    transaction: &Transaction<'_>,
    generation_id: &str,
    reason: &str,
) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    let ids = permission_ids(
        transaction,
        "SELECT id FROM permission_requests WHERE role_generation_id=?1 AND delivery_state NOT IN ('delivered','unknown','expired','not_delivered','deny_required')",
        generation_id,
    )?;
    let mut changed = 0;
    for id in ids {
        changed += expire_request(transaction, &id, reason, &now, None)?;
    }
    Ok(changed)
}

pub fn expire_session_in_transaction(
    transaction: &Transaction<'_>,
    session_id: &str,
    reason: &str,
) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    let ids = permission_ids(
        transaction,
        "SELECT id FROM permission_requests WHERE session_id=?1 AND delivery_state NOT IN ('delivered','unknown','expired','not_delivered','deny_required')",
        session_id,
    )?;
    let mut changed = 0;
    for id in ids {
        changed += expire_request(transaction, &id, reason, &now, None)?;
    }
    Ok(changed)
}

fn permission_ids(connection: &Connection, sql: &str, value: &str) -> Result<Vec<String>> {
    let mut statement = connection.prepare(sql)?;
    let rows = statement
        .query_map(params![value], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub(super) fn expire_request(
    connection: &Connection,
    request_id: &str,
    reason: &str,
    now: &str,
    terminal_delivery: Option<&str>,
) -> Result<usize> {
    // A natively answered request awaits nothing more, so no AgentPane expiry or
    // decision is ever written over its observed resolution.
    let delivery: Option<String> = connection
        .query_row(
            "SELECT delivery_state FROM permission_requests pr WHERE pr.id=?1
               AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions native
                              WHERE native.permission_request_id=pr.id)",
            params![request_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(delivery) = delivery else {
        return Ok(0);
    };
    let (next_delivery, event_code) = if delivery == "reserved" {
        ("unknown", "permission.response.delivery_unknown")
    } else if delivery == "not_reserved"
        || (delivery == "deny_required" && terminal_delivery.is_some())
    {
        match terminal_delivery {
            Some("not_delivered") => ("not_delivered", "permission.response.not_delivered"),
            Some(_) => ("expired", "permission.response.expired"),
            None => ("deny_required", "permission.response.deny_required"),
        }
    } else {
        return Ok(0);
    };
    let changed = connection.execute(
        "UPDATE permission_requests SET
           state=CASE WHEN state='pending' THEN 'expired' ELSE state END,
           decision_kind=CASE WHEN state='pending' THEN COALESCE(decision_kind,'expired') ELSE decision_kind END,
           decision_actor=CASE WHEN state='pending' THEN COALESCE(decision_actor,'service_policy') ELSE decision_actor END,
           decision_reason=CASE WHEN state='pending' THEN COALESCE(decision_reason,?1) ELSE decision_reason END,
           decided_at=CASE WHEN state='pending' THEN COALESCE(decided_at,?2) ELSE decided_at END,
           delivery_state=?3,delivery_unknown_at=CASE WHEN ?3='unknown' THEN ?2 ELSE delivery_unknown_at END,
           delivery_reason=?1,revision=revision+1,updated_at=?2
         WHERE id=?4 AND delivery_state=?5",
        params![reason, now, next_delivery, request_id, delivery],
    )?;
    if changed == 1 {
        permission_lifecycle_event(
            connection,
            request_id,
            event_code,
            serde_json::json!({
                "delivery_state":next_delivery,
                "reason":reason,
                "local_transport_only":true
            }),
            now,
        )?;
    }
    Ok(changed)
}

// Invalidation changes delivery ownership, never an already recorded human decision.
pub(crate) fn invalidate_schedule_in(
    connection: &Connection,
    occurrence: &str,
    reason: &str,
    now: &str,
) -> Result<()> {
    let ids = permission_ids(
        connection,
        "SELECT pr.id FROM permission_requests pr JOIN sessions s ON s.id=pr.session_id
         JOIN attempts run ON run.id=pr.attempt_id
         JOIN recipe_schedule_fires f ON f.id=?1
         WHERE (s.schedule_occurrence_id=f.id OR run.task_id=f.task_id)
           AND pr.delivery_state IN ('not_reserved','reserved')",
        occurrence,
    )?;
    for id in ids {
        expire_request(connection, &id, reason, now, None)?;
    }
    Ok(())
}

impl PermissionCall {
    pub(crate) fn credential_denial(
        &self,
        store: &Store,
        reason: &str,
        message: &str,
    ) -> Result<serde_json::Value> {
        Self::check(Some(self))?;
        let mut db = store.lock()?;
        Self::check(Some(self))?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::check(Some(self))?;
        let row = self.delivery(&tx)?.context("Permission request missing")?;
        let now = Utc::now().to_rfc3339();
        if row.native {
            let response = release_after_native_resolution(&tx, &self.id, &now)?
                .context("Native permission already settled")?;
            Self::commit(Some(self), tx, None)?;
            return Ok(response);
        }
        anyhow::ensure!(
            reserve_denial_in(&tx, &self.id, reason, &now)? == 1,
            "Permission request already settled"
        );
        Self::commit(Some(self), tx, Some("deny"))?;
        Ok(provider_response(false, Some(message)))
    }

    pub(crate) fn reservation(&self) -> Option<&'static str> {
        self.effect().reservation.map(|(_, behavior)| behavior)
    }

    pub(crate) fn settle(&self, store: &Store, flushed: Option<&str>) -> Result<()> {
        let mut db = store.admission_connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(row) = self.delivery(&tx)? else {
            return Ok(());
        };
        let reserved = self.effect().reservation;
        if row.state == "unknown" || row.state == "delivered" {
            let (revision, behavior) = reserved.context("Unexpected prior permission delivery")?;
            anyhow::ensure!(
                row.revision == revision + 1
                    && row.behavior.as_deref() == Some(behavior)
                    && (row.state == "unknown" || flushed == Some(behavior)),
                "Prior permission delivery changed"
            );
            return Ok(());
        }
        if row.native || matches!(row.state.as_str(), "expired" | "not_delivered") {
            anyhow::ensure!(
                row.behavior.is_none() && flushed.is_none(),
                "Permission response already settled"
            );
            return Ok(());
        }
        let now = Utc::now().to_rfc3339();
        let terminal = if row.state == "reserved" {
            let (revision, behavior) = reserved.context("Unexpected permission reservation")?;
            anyhow::ensure!(
                revision == row.revision && row.behavior.as_deref() == Some(behavior),
                "Permission reservation changed"
            );
            if flushed == Some(behavior) {
                anyhow::ensure!(
                    delivered_in(&tx, &self.id, behavior, &now)? == 1,
                    "Permission acknowledgement lost"
                );
                "delivered"
            } else {
                "unknown"
            }
        } else {
            anyhow::ensure!(
                matches!(row.state.as_str(), "not_reserved" | "deny_required"),
                "Unexpected permission delivery state"
            );
            "not_delivered"
        };
        if terminal != "delivered" {
            anyhow::ensure!(
                expire_request(
                    &tx,
                    &self.id,
                    "Permission connection ended without confirmed delivery",
                    &now,
                    Some("not_delivered")
                )? == 1,
                "Permission settlement lost"
            );
        }
        if tx.commit().is_err() {
            drop(db);
            let reader = store.independent_reader()?;
            let db = reader.lock()?;
            let after = self
                .delivery(&db)?
                .context("Missing permission settlement")?;
            anyhow::ensure!(
                after.state == terminal
                    && after.revision == row.revision + 1
                    && after.behavior == row.behavior,
                "Unconfirmed permission settlement"
            );
        }
        Ok(())
    }
}

pub fn reserve_connection_denial(
    store: &Store,
    connection_nonce: &str,
    reason: &str,
) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let request: Option<String> = transaction
        .query_row(
            "SELECT id FROM permission_requests pr
             WHERE connection_nonce=?1 AND delivery_state IN ('not_reserved','deny_required')
               AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions native
                              WHERE native.permission_request_id=pr.id)
             ORDER BY created_at DESC LIMIT 1",
            params![connection_nonce],
            |row| row.get(0),
        )
        .optional()?;
    let Some(request_id) = request else {
        transaction.commit()?;
        return Ok(0);
    };
    let changed = reserve_denial_in(&transaction, &request_id, reason, &now)?;
    transaction.commit()?;
    Ok(changed)
}

fn reserve_denial_in(
    transaction: &Transaction<'_>,
    request_id: &str,
    reason: &str,
    now: &str,
) -> Result<usize> {
    let changed = transaction.execute(
        "UPDATE permission_requests SET
           state=CASE WHEN state='pending' THEN 'expired' ELSE state END,
           decision_kind=CASE WHEN state='pending' THEN 'credential_invalidated' ELSE decision_kind END,
           decision_actor=CASE WHEN state='pending' THEN 'service_policy' ELSE decision_actor END,
           decision_reason=CASE WHEN state='pending' THEN ?1 ELSE decision_reason END,
           decided_at=CASE WHEN state='pending' THEN ?2 ELSE decided_at END,
           delivery_state='reserved',delivery_reserved_at=?2,reserved_behavior='deny',
           delivery_reason=?1,consumed_at=?2,revision=revision+1,updated_at=?2
         WHERE id=?3 AND delivery_state IN ('not_reserved','deny_required')",
        params![reason, now, request_id],
    )?;
    if changed == 1 {
        permission_lifecycle_event(
            &transaction,
            &request_id,
            "permission.response.reserved",
            serde_json::json!({
                "behavior":"deny",
                "reason":reason,
                "one_shot":true,
                "local_delivery_pending":true,
                "native_command_execution_proven":false
            }),
            &now,
        )?;
    }
    Ok(changed)
}

pub fn mark_response_delivered(store: &Store, connection_nonce: &str) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let request: Option<(String, String)> = transaction
        .query_row(
            "SELECT id,COALESCE(reserved_behavior,'deny') FROM permission_requests
             WHERE connection_nonce=?1 AND delivery_state='reserved'
             ORDER BY created_at DESC LIMIT 1",
            params![connection_nonce],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((request_id, behavior)) = request else {
        transaction.commit()?;
        return Ok(0);
    };
    let changed = delivered_in(&transaction, &request_id, &behavior, &now)?;
    transaction.commit()?;
    Ok(changed)
}

fn delivered_in(
    transaction: &Transaction<'_>,
    request_id: &str,
    behavior: &str,
    now: &str,
) -> Result<usize> {
    let changed = transaction.execute(
        "UPDATE permission_requests SET delivery_state='delivered',delivered_at=?1,
                delivery_reason='response bytes written and flushed to the authenticated local hook connection; native command execution is not proven',
                revision=revision+1,updated_at=?1 WHERE id=?2 AND delivery_state='reserved'",
        params![now, request_id],
    )?;
    if changed == 1 {
        permission_lifecycle_event(
            &transaction,
            &request_id,
            "permission.response.local_transport_delivered",
            serde_json::json!({
                "behavior":behavior,
                "socket_write_flushed":true,
                "native_command_execution_proven":false
            }),
            &now,
        )?;
    }
    Ok(changed)
}

pub fn mark_response_delivery_unknown(
    store: &Store,
    connection_nonce: &str,
    reason: &str,
) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let request: Option<String> = transaction
        .query_row(
            "SELECT id FROM permission_requests
             WHERE connection_nonce=?1 AND delivery_state='reserved'
             ORDER BY created_at DESC LIMIT 1",
            params![connection_nonce],
            |row| row.get(0),
        )
        .optional()?;
    let Some(request_id) = request else {
        transaction.commit()?;
        return Ok(0);
    };
    let changed = transaction.execute(
        "UPDATE permission_requests SET delivery_state='unknown',delivery_unknown_at=?1,
                delivery_reason=?2,revision=revision+1,updated_at=?1
         WHERE id=?3 AND delivery_state='reserved'",
        params![now, reason, request_id],
    )?;
    if changed == 1 {
        permission_lifecycle_event(
            &transaction,
            &request_id,
            "permission.response.delivery_unknown",
            serde_json::json!({
                "reason":reason,
                "replay_allowed":false,
                "native_command_execution_proven":false
            }),
            &now,
        )?;
    }
    transaction.commit()?;
    Ok(changed)
}
