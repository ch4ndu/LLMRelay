use super::Store;
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
#[error("operation ID was already used with different input")]
pub(crate) struct ReceiptInputMismatch;

impl Store {
    pub fn operation_receipt(
        &self,
        operation_id: &str,
        actor_key: &str,
        operation_kind: &str,
        request_hash: &str,
    ) -> Result<Option<Value>> {
        let connection = self.lock()?;
        Self::operation_receipt_in(
            &connection,
            operation_id,
            actor_key,
            operation_kind,
            request_hash,
        )
    }

    pub(crate) fn operation_receipt_in(
        connection: &Connection,
        operation_id: &str,
        actor_key: &str,
        operation_kind: &str,
        request_hash: &str,
    ) -> Result<Option<Value>> {
        let receipt = connection.query_row(
            "SELECT request_hash, result_json FROM operation_receipts WHERE operation_id = ?1 AND actor_key = ?2 AND operation_kind = ?3",
            params![operation_id, actor_key, operation_kind],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ).optional()?;
        let Some((stored_hash, result)) = receipt else {
            return Ok(None);
        };
        ensure!(stored_hash == request_hash, ReceiptInputMismatch);
        Ok(Some(serde_json::from_str(&result)?))
    }
}
