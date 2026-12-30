use super::Application;
use anyhow::{bail, Context, Result};
use std::sync::Arc;

pub(crate) struct PermissionOwner<'a> {
    pub(crate) app: &'a Application,
    pub(crate) call: Arc<crate::permissions::PermissionCall>,
    owners: &'a crate::permissions::PermissionOwners,
}

impl Drop for PermissionOwner<'_> {
    fn drop(&mut self) {
        self.call.cancel();
        self.owners.remove(&self.call);
    }
}

impl<'a> PermissionOwner<'a> {
    pub(crate) fn admit(app: &'a Application, started: std::time::Instant) -> Result<Self> {
        let lifetime = app
            .permission_sessions
            .clone()
            .try_acquire_owned()
            .context("Permission connection capacity unavailable. No decision was made.")?;
        let owners = app
            .store
            .permission_owners
            .as_deref()
            .context("Permission ownership unavailable")?;
        let call = Arc::new(crate::permissions::PermissionCall::new(
            lifetime,
            started,
            app.draining.clone(),
        ));
        owners.register(&call)?;
        Ok(Self { app, call, owners })
    }

    pub(crate) async fn work<T: Send + 'static>(
        &self,
        stage: Option<crate::diagnostics::baseline::Stage>,
        work: impl FnOnce(&Application) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run(false, stage, move |app, _| work(app)).await
    }

    async fn run<T: Send + 'static>(
        &self,
        phase: bool,
        stage: Option<crate::diagnostics::baseline::Stage>,
        work: impl FnOnce(&Application, &crate::permissions::PermissionCall) -> Result<T>
            + Send
            + 'static,
    ) -> Result<T> {
        let app = self.app;
        let admission = async {
            if phase {
                let (permit, turn) = app
                    .permission_turn(false, || self.call.current())
                    .await?
                    .context("Permission admission failed")?;
                Ok::<_, anyhow::Error>((permit, Some(turn)))
            } else {
                let timer = stage.map(|stage| stage.start());
                let permit = app.blocking_operations.clone().acquire_owned().await;
                let permit = match timer {
                    Some(timer) => timer.result(permit)?,
                    None => permit?,
                };
                Ok((permit, None))
            }
        };
        let capacity = tokio::select! {
            biased;
            _ = self.call.cancelled() => bail!("Permission connection ended"),
            _ = app.permission_closed() => bail!("Permission admission closed"),
            result = admission => result?,
        };
        self.call.start_phase()?;
        let app = app.clone();
        let call = self.call.clone();
        // Only admission is cancellable. The socket owner joins even after loss.
        tokio::task::spawn_blocking(move || {
            let _capacity = capacity;
            anyhow::ensure!(call.current(), "Permission connection ended");
            work(&app, &call)
        })
        .await?
    }

    pub(crate) async fn settle(&self, flushed: Option<&'static str>) -> Result<()> {
        if self.call.needs_settlement() {
            let permit = self.app.blocking_operations.clone().acquire_owned().await?;
            let store = self.app.store.clone();
            let call = self.call.clone();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                call.settle(&store, flushed)
            })
            .await??;
        }
        Ok(())
    }

    pub(crate) async fn request(
        &self,
        context: crate::permissions::PermissionActor,
        credential: String,
        payload: serde_json::Value,
        nonce: String,
        hook: Option<String>,
    ) -> Result<serde_json::Value> {
        use crate::permissions::{self, BridgeStart, SavedPermissionHook};
        let actor = Arc::new((context, credential, nonce));
        let initial = actor.clone();
        let start = self
            .run(true, None, move |app, call| {
                let (context, credential, nonce) = &*initial;
                permissions::begin_permission(
                    &app.store,
                    context,
                    &payload,
                    app.service_boot_id(),
                    nonce,
                    hook.as_deref()
                        .map(|id| SavedPermissionHook { id, credential }),
                    Some(call),
                )
            })
            .await?;
        let request_id = match start {
            BridgeStart::Immediate(response) => return Ok(response),
            BridgeStart::Pending { request_id } => request_id,
        };
        loop {
            let id = request_id.clone();
            let native = self
                .run(true, None, move |app, call| {
                    permissions::native_response(&app.store, &id, Some(call))
                })
                .await?;
            if let Some(response) = native {
                return Ok(response);
            }
            let id = request_id.clone();
            let expected = actor.clone();
            let ready = self.run(true, None, move |app, call| {
                let (context, credential, nonce) = &*expected;
                match app.permission_actor(credential) {
                    Ok(current) if current == *context => permissions::consume_permission(
                        &app.store, &id, app.service_boot_id(), nonce, credential, &current, Some(call),
                    ),
                    Ok(_) => call.credential_denial(
                        &app.store,
                        "role credential context changed before permission response consumption",
                        "Role authority changed before the permission decision was delivered",
                    ).map(Some),
                    Err(_) => call.credential_denial(
                        &app.store,
                        "role credential was revoked or became stale before permission response consumption",
                        "Role authority is no longer current; no action was authorized",
                    ).map(Some),
                }
            }).await?;
            if let Some(response) = ready {
                return Ok(response);
            }
            tokio::select! {
                biased;
                _ = self.call.cancelled() => bail!("Permission connection ended"),
                _ = self.app.permission_closed() => bail!("Permission admission closed"),
                _ = self.app.permission_notify.notified() => {}
                _ = tokio::time::sleep(std::time::Duration::from_millis(250)) => {}
            }
        }
    }
}
