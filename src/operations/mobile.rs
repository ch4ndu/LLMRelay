use super::Application;
use crate::mobile::access::Scope;
use crate::mobile::actions;
use crate::mobile::transport::{Action, Change, Failure, Peer};
use crate::supervisor::ProcessSnapshot;
use anyhow::{ensure, Result};
use serde_json::Value;

impl Application {
    pub(crate) fn require_delivery_available(&self, task: &str) -> Result<()> {
        let pending = self.store.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_kind=?1
             AND json_extract(result_json,'$.detail.mobile.key.feature') IN ('publish','merge')
             AND json_extract(result_json,'$.detail.mobile.key.target.task')=?2
             AND json_extract(result_json,'$.state') IN ('mobile_pending','mobile_uncertain'))",
            rusqlite::params![crate::mobile::receipts::KIND, task],
            |row| row.get::<_, bool>(0),
        )?;
        ensure!(
            !pending,
            "Check outcome in Mobile access for this task first."
        );
        Ok(())
    }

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

impl crate::mobile::companion::Call<'_> {
    pub(crate) fn command(
        &self,
        command: crate::domain::HumanCommand,
        verify: impl Fn(&rusqlite::Transaction<'_>) -> Result<crate::workflow::mobile::Marker>,
    ) -> Result<Value> {
        use crate::domain::HumanCommand;
        let intent = self.write()?;
        (self.check_peer)()?;
        drop(self.scope.authorize()?);
        ensure!(!self.app.is_draining(), Failure::Blocked);
        if matches!(
            command,
            HumanCommand::StartTask { .. }
                | HumanCommand::Control { .. }
                | HumanCommand::ResolveRecovery { .. }
        ) {
            ensure!(
                matches!(
                    self.app.supervisor.reconcile_inventory()?,
                    crate::supervisor::ProcessInventory::Observed
                ),
                Failure::Blocked
            );
        }
        let runtime = crate::trip::CapabilityRuntime::from_store(
            &self.app.store,
            self.app.hooks.clone(),
            self.app.paths.role_socket.clone(),
            self.app.executable.clone(),
        );
        let _intake = if matches!(command, HumanCommand::StartTask { .. }) {
            let guard = self.app.intake_lock.lock().map_err(|_| Failure::Blocked)?;
            ensure!(
                self.app.dispatch_enabled() && !self.app.is_draining(),
                Failure::Blocked
            );
            Some(guard)
        } else {
            None
        };
        crate::workflow::mobile::execute_companion(self, &command, &verify, &runtime).map_err(
            |error| {
                if error.is::<rusqlite::Error>() {
                    Failure::Unknown.into()
                } else {
                    error
                }
            },
        )?;
        if let HumanCommand::ResolveRecovery {
            session_id: Some(session),
            recovery_id,
            ..
        } = command
        {
            self.app
                .store
                .preserve_proven_nondelivery_recovery_detail(&session, &recovery_id)
                .map_err(|_| Failure::Unknown)?;
        }
        intent
            .existing(self.app, self.scope)
            .map_err(|_| Failure::Unknown)?
            .ok_or_else(|| Failure::Unknown.into())
    }
}
