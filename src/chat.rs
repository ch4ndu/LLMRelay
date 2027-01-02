mod launch;
pub(crate) mod mobile;
mod native;
mod native_terminal;
mod native_workspace;
mod protection;
mod protocol;
mod recording;
mod sessions;
mod store;
mod terminal;
#[cfg(test)]
mod tests;

use crate::operations::Application;
use anyhow::{ensure, Context, Result};
pub(crate) use native_workspace::project_hold;
pub(crate) use protection::{check_folders, Folder, FolderChecks};
use serde_json::{json, Value};
pub(crate) use sessions::{drain, owns_peer, recover, workers_quiet};
pub(crate) use store::{active, projection, require_closed};
pub(crate) use terminal::{apply_observation_status, Runtime};

// Only known pre-commit refusals carry a message safe for the desktop journal.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct Refused(pub(crate) &'static str);

fn service_ready(app: &Application) -> Result<()> {
    ensure!(
        app.dispatch_enabled() && !app.is_draining(),
        "Finish service recovery before opening Chat."
    );
    Ok(())
}

pub(crate) fn available(app: &Application) -> Result<()> {
    service_ready(app)?;
    protection::eligible(&app.store)?;
    Ok(())
}

pub(crate) fn desktop_projection(
    db: &rusqlite::Connection,
    access: Result<()>,
    verified: &[Folder],
) -> Result<Value> {
    let mut chat = projection(db, Some(access))?;
    // Both reads use the desktop snapshot. Never apply an earlier success
    // to a new version, a changed physical folder, or a closing conversation.
    let current = protection::open_folders_in(db)?;
    if let Some(rows) = chat["rows"].as_array_mut() {
        for row in rows {
            row["folder_unverified"] = json!(current
                .iter()
                .any(|folder| row["id"] == folder.id && !verified.contains(folder)));
        }
    }
    Ok(chat)
}

fn parse_command(body: &Value) -> Option<protocol::Command> {
    serde_json::from_value::<protocol::Command>(body.clone())
        .ok()
        .filter(|command| {
            command.valid_scope()
                && uuid::Uuid::parse_str(command.id()).is_ok_and(|id| !id.is_nil())
        })
}

pub(crate) fn valid_command(body: &Value) -> bool {
    parse_command(body).is_some()
}

pub(crate) fn native_command(body: &Value) -> bool {
    parse_command(body).is_some_and(|command| command.native())
}

fn close_target(body: &Value) -> Option<protocol::Target> {
    let protocol::Command::Close(target) = parse_command(body)? else {
        return None;
    };
    let valid_id = |id: &str| {
        !id.is_empty()
            && id.len() <= 128
            && !id.chars().any(|c| c.is_control() || c.is_whitespace())
    };
    (valid_id(&target.chat_id)
        && valid_id(&target.epoch)
        && (0..i64::MAX).contains(&target.expected_version))
    .then_some(target)
}

pub(crate) fn close_operation_id(body: &Value) -> Option<String> {
    close_target(body).map(|target| target.operation_id)
}

impl Application {
    // Hold a real probe past the deadline while the synthetic contract
    // fixture exercises admission, verified Close and the next queue tick.
    #[doc(hidden)]
    pub fn synthetic_chat_folder_interleaving_for_tests<T>(
        &self,
        stalled: &str,
        healthy: &str,
        run: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        ensure!(
            self.store.compatibility_bundles.is_synthetic(),
            "Synthetic chat required"
        );
        let checks = &self.scheduler.folders;
        let (started, release) = checks.pause_next(stalled);
        let before = crate::server::desktop::desktop_state(self, Ok(()))?;
        started.recv_timeout(std::time::Duration::from_secs(5))?;
        let find = |state: &Value, id: &str| -> Result<Value> {
            state["chat"]["rows"]
                .as_array()
                .and_then(|rows| rows.iter().find(|row| row["id"] == id))
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Missing synthetic chat"))
        };
        let target = find(&before, healthy)?;
        store::command(
            self,
            json!({
                "kind":"pause", "operation_id":uuid::Uuid::new_v4().to_string(),
                "chat_id":healthy, "epoch":target["epoch"], "expected_version":target["version"]
            }),
        )?;
        let during = crate::server::desktop::desktop_state(self, Ok(()))?;
        ensure!(
            find(&during, stalled)?["folder_unverified"] == true
                && find(&during, healthy)?["folder_unverified"] == false,
            "Only the stalled folder should be held"
        );
        let result = run()?;
        let after = crate::server::desktop::desktop_state(self, Ok(()))?;
        ensure!(
            find(&after, stalled)?["state"] == "closed"
                && find(&after, healthy)?["folder_unverified"] == false
                && !checks.quiet(),
            "Lost folder verification or outstanding worker ownership"
        );
        release.send(())?;
        Ok(result)
    }

    // The fixture supplies child/EOF evidence. An occupied group keeps Close
    // retryable, while a worker fault interrupts the recording.
    #[doc(hidden)]
    pub fn synthetic_chat_close_interleaving_for_tests(
        &self,
        id: &str,
        epoch: &str,
        version: i64,
        while_closing: impl FnOnce() -> Result<()>,
        observe_exit: impl FnOnce() -> Result<bool> + Send + 'static,
    ) -> Result<()> {
        ensure!(
            self.store.compatibility_bundles.is_synthetic(),
            "Synthetic chat required"
        );
        let (release, wait) = std::sync::mpsc::channel();
        let (finished, result) = std::sync::mpsc::channel();
        {
            let mut workers = self
                .chats
                .workers
                .lock()
                .map_err(|_| anyhow::anyhow!("Chat worker inventory unavailable."))?;
            ensure!(!workers.contains_key(id), "Chat already has a worker");
            let store = self.store.clone();
            let chat = id.to_owned();
            let worker_epoch = epoch.to_owned();
            let thread = std::thread::spawn(move || {
                if let Ok(version) = wait.recv() {
                    let observation = observe_exit();
                    if observation.is_err() {
                        let _ = sessions::interrupt_synthetic_close(
                            &store,
                            &chat,
                            &worker_epoch,
                            version,
                        );
                    }
                    let exit = observation.and_then(|exit_proven| {
                        if exit_proven {
                            return Ok(());
                        }
                        let db = store.lock()?;
                        let changed = sessions::hold_for_exit(
                            &db,
                            &chat,
                            &worker_epoch,
                            version,
                            sessions::WAIT,
                        )?;
                        ensure!(changed == 1, "Synthetic chat changed before the hold");
                        Ok(())
                    });
                    let _ = finished.send(exit);
                }
            });
            workers.insert(
                id.to_owned(),
                sessions::Worker {
                    epoch: epoch.to_owned(),
                    close: Default::default(),
                    thread,
                },
            );
        }
        let action = (|| -> Result<()> {
            let receipt = store::command(
                self,
                json!({
                    "kind":"close", "operation_id":uuid::Uuid::new_v4().to_string(),
                    "chat_id":id, "epoch":epoch, "expected_version":version
                }),
            )?;
            ensure!(receipt.state == "closing", "Close was refused");
            while_closing()?;
            release.send(receipt.version.context("Missing Close version")?)?;
            Ok(())
        })();
        drop(release);
        let outcome = result.recv();
        let worker = self
            .chats
            .workers
            .lock()
            .map_err(|_| anyhow::anyhow!("Chat worker inventory unavailable."))?
            .remove(id)
            .ok_or_else(|| anyhow::anyhow!("Missing synthetic chat worker"))?;
        worker
            .thread
            .join()
            .map_err(|_| anyhow::anyhow!("Synthetic worker failed"))?;
        action?;
        outcome?
    }
}

// Only the authenticated desktop frame supplies a retained native peer.
pub(crate) fn request(
    app: &Application,
    proof: crate::control::DesktopPeer<'_>,
    path: &str,
    body: Value,
) -> Result<Value> {
    let peer = proof.identity();
    if path == "/api/chat/command" {
        return Ok(json!({"result":store::command(app,body)?}));
    }
    ensure!(
        serde_json::to_vec(&body)?.len() <= 32 * 1024,
        "Chat request is too large."
    );
    let invalid =
        |_: serde_json::Error| anyhow::anyhow!("Invalid chat request. Refresh and try again.");
    match path {
        "/api/chat/native-review" => native::review(app, body),
        "/api/chat/close-receipt" => store::close_receipt(app, &body),
        "/api/chat/limits" => recording::limits(
            &*app.store.lock()?,
            &serde_json::from_value(body).map_err(invalid)?,
            None,
        ),
        "/api/chat/read" | "/api/chat/terminal" => {
            // Across short-lived desktop connections bind to the kernel birth, not a rounded date.
            let exact = crate::domain::PeerProcessIdentity {
                pid: peer.pid,
                native_start_marker: crate::supervisor::paired_generation_start(peer.pid)?,
            };
            if path == "/api/chat/read" {
                terminal::read(app, &exact, serde_json::from_value(body).map_err(invalid)?)
            } else {
                terminal::send(app, &exact, protocol::Terminal::parse(body)?)
            }
        }
        _ => anyhow::bail!("Unknown chat action."),
    }
}
