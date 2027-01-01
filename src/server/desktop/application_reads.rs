use super::{invalid_request, Application, DesktopRequest, IntoResponse, Json, Response};
use crate::control::{DesktopPeer, DesktopRelease, VerifiedPeer};
use crate::operations::application_reads::{admin, named_fields, ReadRefusal};
use anyhow::Result;
use axum::http::StatusCode;
use serde_json::json;

pub(crate) fn decide_reads(
    app: &Application,
    peer: DesktopPeer<'_>,
    actor: Result<VerifiedPeer>,
    request: DesktopRequest,
) -> Response {
    if request.method != "POST" || request.incarnation != app.service_boot_id() {
        return invalid_request();
    }
    let Ok(actor) = actor else {
        return refused(ReadRefusal::Unavailable);
    };
    if actor.identity() != peer.identity() {
        return refused(ReadRefusal::Unavailable);
    }
    let Ok(command) = named_fields(request.body) else {
        return invalid_request();
    };
    match admin(app, &actor, command) {
        Ok((reply, None)) => Json(reply).into_response(),
        Ok((reply, Some(handoff))) => {
            let mut response = Json(reply).into_response();
            response
                .extensions_mut()
                .insert(DesktopRelease::new(handoff, actor));
            response
        }
        Err(refusal) => refused(refusal),
    }
}

fn refused(refusal: ReadRefusal) -> Response {
    let body = json!({"error":refusal.to_string(),"code":refusal.code()});
    (StatusCode::CONFLICT, Json(body)).into_response()
}
