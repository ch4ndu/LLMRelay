use super::Application;
use crate::mobile::access::Scope;
use crate::mobile::actions;
use crate::mobile::transport::{Action, Change, Failure, Peer, Tool};
use crate::store::Store;
use crate::supervisor::ProcessSnapshot;
use anyhow::{ensure, Result};
use serde_json::Value;

fn check_permission_boot(store: &Store, target: &Tool, boot: &str) -> Result<()> {
    ensure!(target.request_boot == boot, Failure::Replaced);
    let current = crate::permissions::request_matches_boot(store, &target.request, boot)
        .map_err(|_| Failure::Unknown)?;
    ensure!(current, Failure::Replaced);
    Ok(())
}

impl Application {
    pub(crate) fn require_delivery_available(&self, task: &str) -> Result<()> {
        Self::require_mobile_settled(&*self.store.lock()?, Some(task))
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
            check_permission_boot(&self.store, target, self.service_boot_id())?;
        }
        let result = crate::workflow::mobile::execute(self, scope, action, observe)?;
        if result.entity_kind == "permission_request" {
            self.permission_notify.notify_waiters();
        }
        if let Change::Reply { recipient, .. } = &action.change {
            if recipient.binding.is_some() {
                self.supervisor
                    .notify_manager_notice(&recipient.session)
                    .map_err(|_| Failure::Unknown)?;
            }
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

#[cfg(test)]
#[test]
fn permission_boot_read_failure_is_not_replacement() -> Result<()> {
    let store = Store::open(std::path::Path::new(":memory:"))?;
    let target = Tool {
        attempt: "attempt".into(),
        generation: 1,
        session: "session".into(),
        request: "request".into(),
        request_boot: "boot".into(),
        revision: 1,
    };
    let failure = |boot| {
        check_permission_boot(&store, &target, boot)
            .unwrap_err()
            .downcast::<Failure>()
    };
    assert_eq!(failure("boot")?, Failure::Replaced);
    store
        .lock()?
        .execute("CREATE TEMP TABLE permission_requests(id TEXT)", [])?;
    assert_eq!(failure("next")?, Failure::Replaced);
    assert_eq!(failure("boot")?, Failure::Unknown);
    Ok(())
}
