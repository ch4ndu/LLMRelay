use super::{invalid_request, Application, DesktopRequest, IntoResponse, Json, Response};
use crate::control::DesktopPeer;

pub(super) fn admin(app: &Application, peer: DesktopPeer<'_>, request: DesktopRequest) -> Response {
    // desktop_frame has already checked the retained native proof and instance binding.
    if request.incarnation != app.service_boot_id()
        || app
            .supervisor
            .peer_is_managed_or_descendant(peer.identity())
            .unwrap_or(true)
    {
        return invalid_request();
    }
    match app.mobile.admin(app, request.body) {
        Ok(status) => Json(status).into_response(),
        Err(_) => invalid_request(),
    }
}
