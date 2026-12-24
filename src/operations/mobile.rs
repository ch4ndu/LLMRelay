use super::Application;
use crate::mobile::access::Scope;
use crate::mobile::actions;
use crate::mobile::transport::{Action, Change, Failure, Peer};
use crate::supervisor::ProcessSnapshot;
use anyhow::{ensure, Result};
use serde_json::Value;

impl Application {
    pub(crate) fn cancel_switched_mobile_guidance(&self, intent: &str) -> Result<()> {
        // The replacement is already reserved. Admission rejects both an open
        // switch and a newer generation, including between this write and transfer.
        // Service cancellation preserves the authored revision and human ledger.
        self.store.lock()?.execute(
            "UPDATE guidance_messages AS m SET state='cancelled',reason=?2
             WHERE m.state='queued' AND EXISTS(
               SELECT 1 FROM switch_intents si
               WHERE si.id=?1 AND si.role='manager' AND si.old_generation_id=m.role_generation_id
                 AND si.attempt_id=m.attempt_id AND si.new_generation_id IS NULL
                 AND si.state IN ('ready_for_dispatch','validation_reserved'))
             AND EXISTS(SELECT 1 FROM operation_receipts r
               WHERE r.operation_kind='human_command' AND r.actor_key GLOB 'mobile:*'
                 AND json_extract(r.result_json,'$.state')='guidance_queued'
                 AND json_extract(r.result_json,'$.detail.guidance')=m.id)",
            [intent, actions::MANAGER_REPLACED],
        )?;
        Ok(())
    }

    pub(crate) fn mobile_action(
        &self,
        scope: &Scope,
        action: &Action,
        peer: &Peer,
    ) -> Result<Value> {
        self.apply_mobile(scope, action, &|| {
            peer.check()?;
            self.supervisor.process_snapshot()
        })
    }

    pub(crate) fn apply_mobile(
        &self,
        scope: &Scope,
        action: &Action,
        observe: &dyn Fn() -> Result<ProcessSnapshot>,
    ) -> Result<Value> {
        actions::check_key(scope, &action.key)?;
        {
            let _authorized = scope.authorize()?;
            ensure!(!self.is_draining(), Failure::Blocked);
        }
        if let Change::Decide { target, .. } = &action.change {
            ensure!(
                target.request_boot == self.service_boot_id(),
                Failure::Replaced
            );
            crate::permissions::validate_request_boot(
                &self.store,
                &target.request,
                self.service_boot_id(),
            )
            .map_err(|_| Failure::Replaced)?;
        }
        let result = crate::workflow::mobile::execute(self, scope, action, observe)?;
        if result.entity_kind == "permission_request" {
            self.permission_notify.notify_waiters();
        }
        actions::status(self, scope, &action.key).map_err(|_| Failure::Unknown.into())
    }
}
