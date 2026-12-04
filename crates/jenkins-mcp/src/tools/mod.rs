//! One module per tier group. Each defines a named router; `JenkinsServer::new` sums them.

mod read;
mod watch;
mod write;

use rmcp::{
    RoleServer,
    service::{ElicitationMode, RequestContext},
};

/// The server is capped below 2026-07-28, so only the client capability matters.
pub(crate) fn can_elicit(ctx: &RequestContext<RoleServer>) -> bool {
    ctx.peer
        .supported_elicitation_modes()
        .contains(&ElicitationMode::Form)
}
