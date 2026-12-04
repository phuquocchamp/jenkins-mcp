use jenkins_core::{CoreError, model::*, needs_confirmation};
use rmcp::{
    Json, RoleServer,
    handler::server::wrapper::Parameters,
    service::{ElicitationError, RequestContext},
    tool, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;

use super::can_elicit;
use crate::{error::ToolFailure, server::JenkinsServer};

#[derive(Debug, Deserialize, JsonSchema)]
struct Confirm {
    /// Approve this action.
    confirm: bool,
}

rmcp::elicit_safe!(Confirm);

#[tool_router(router = write_router, vis = "pub(crate)")]
impl JenkinsServer {
    #[tool(
        description = "Start a build. Unknown parameter names and invalid choice values are rejected. Returns the queue id and `next`: call build_watch with it. Supports dry_run.",
        annotations(
            title = "Trigger build",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn build_trigger(
        &self,
        Parameters(p): Parameters<BuildTriggerIn>,
    ) -> Result<Json<BuildTriggerOut>, ToolFailure> {
        Ok(Json(self.core.build_trigger(&p).await?))
    }
}

#[tool_router(router = danger_router, vis = "pub(crate)")]
impl JenkinsServer {
    #[tool(
        description = "Abort a running build. The human confirms in a dialog when the client supports it; otherwise NEEDS_CONFIRMATION is returned with the plan, and confirm=true may be passed only after the user approved.",
        annotations(
            title = "Stop build",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn build_stop(
        &self,
        Parameters(p): Parameters<BuildStopIn>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<BuildStopOut>, ToolFailure> {
        let plan = self.core.plan_stop(&p).await?;
        if can_elicit(&ctx) {
            // The human is asked even when confirm=true: an agent must not approve its own action.
            match ctx.peer.elicit::<Confirm>(plan.prompt()).await {
                Ok(Some(Confirm { confirm: true })) => {}
                Ok(_) | Err(ElicitationError::UserDeclined | ElicitationError::UserCancelled) => {
                    return Err(CoreError::denied(format!(
                        "the user declined stopping build {} of '{}'",
                        plan.number, plan.job
                    ))
                    .hint("do not retry; ask the user what to do instead")
                    .into());
                }
                // Fail closed: a broken dialog never falls back to the agent's confirm flag.
                Err(e) => {
                    return Err(
                        needs_confirmation(&plan, &format!("the dialog failed: {e}")).into(),
                    );
                }
            }
        } else if !p.confirm {
            return Err(
                needs_confirmation(&plan, "the client cannot show a confirmation dialog").into(),
            );
        }
        Ok(Json(self.core.stop(&plan).await?))
    }
}
