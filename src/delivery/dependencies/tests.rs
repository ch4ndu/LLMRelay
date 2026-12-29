use super::*;
use crate::checks::{seeded_drain_service, temp_root};
use target::{wire, OperationState};

#[test]
fn inspection_or_unsaved_record_cannot_release_the_claim() -> Result<()> {
    let (root, _cleanup) = temp_root("integration-claim");
    let (store, _checks) = seeded_drain_service(&root, "ordinary");
    let db = store.admission_connection()?;
    let tx = db.unchecked_transaction()?;
    for decision in [
        json!({"action":"inspect_integration"}),
        json!({"action":"record_integration","inspection_id":Uuid::new_v4().to_string()}),
    ] {
        let request = wire::command(
            wire::COMMAND,
            &json!({
                "kind":"target_review","operation_id":Uuid::new_v4().to_string(),
                "target":{"project_id":"p","task_id":"t","attempt_id":"a","task_version":1},
                "proposal_id":Uuid::new_v4().to_string(),"authorization":"a".repeat(64),
                "decision":decision
            }),
        )?;
        let receipt = wire::Receipt {
            request,
            state: OperationState::Applied,
            reason: None,
        };
        assert!(reconcile::release_local(&tx, &receipt).is_err());
        assert!(target::integration::recorded(&tx, &receipt.request.target)?.is_none());
    }
    assert_eq!(
        tx.query_row("SELECT state FROM claims WHERE id='claim'", [], |r| r
            .get::<_, String>(0))?,
        "running"
    );
    Ok(())
}
