mod launch;
pub(crate) mod mobile;
mod protection;
mod protocol;
mod recording;
mod sessions;
mod store;
mod terminal;
#[cfg(test)]
mod tests;

use crate::operations::Application;
use anyhow::{ensure, Result};
pub(crate) use protection::check_folders;
use serde_json::{json, Value};
pub(crate) use sessions::{drain, owns_peer, recover, workers_quiet};
pub(crate) use store::{active, projection, require_closed};
pub(crate) use terminal::Runtime;

// Only known pre-commit refusals carry a message safe for the desktop journal.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct Refused(pub(crate) &'static str);

// A protected PTY can display output without proving which conversation would receive input.
fn require_interactive_chat() -> Result<()> {
    anyhow::bail!(Refused(
        "New chats are unavailable because the terminal can’t confirm the current Claude conversation and account."
    ))
}

pub(crate) fn available(app: &Application) -> Result<()> {
    ensure!(
        app.dispatch_enabled() && !app.is_draining(),
        "Finish service recovery before opening Chat."
    );
    require_interactive_chat()?;
    protection::eligible(&app.store)?;
    Ok(())
}

pub(crate) fn valid_command(body: &Value) -> bool {
    serde_json::from_value::<protocol::Command>(body.clone()).is_ok_and(|command| {
        command.valid_scope() && uuid::Uuid::parse_str(command.id()).is_ok_and(|id| !id.is_nil())
    })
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
                ensure!(
                    matches!(body["kind"].as_str(), Some("attach" | "input"))
                        || body.get("expected_output").is_none(),
                    "Unexpected output cursor."
                );
                terminal::send(app, &exact, serde_json::from_value(body).map_err(invalid)?)
            }
        }
        _ => anyhow::bail!("Unknown chat action."),
    }
}
