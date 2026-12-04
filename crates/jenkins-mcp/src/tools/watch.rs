use std::time::{Duration, Instant};

use jenkins_core::{WatchOpts, model::*};
use rmcp::{
    Json, RoleServer,
    handler::server::wrapper::Parameters,
    model::ProgressNotificationParam,
    service::{ElicitationError, RequestContext},
    tool, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;

use super::can_elicit;
use crate::{error::ToolFailure, server::JenkinsServer};

/// Poll interval for a running build.
const BUILD_POLL: Duration = Duration::from_secs(5);
const ASK_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Deserialize, JsonSchema)]
struct NextStep {
    /// What should happen next? The choice is passed to Claude; nothing runs automatically.
    action: NextAction,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum NextAction {
    Diagnose,
    StopBuild,
    Ignore,
}

rmcp::elicit_safe!(NextStep);

#[tool_router(router = watch_router, vis = "pub(crate)")]
impl JenkinsServer {
    #[tool(
        description = "Wait for a queued (queue_id) or running (ref) build on the server. Sends progress, and returns as soon as a stage fails (status failed_stage_while_running, the build still runs) or the build ends, with the diagnosis built in. Long calls move to the background in Claude Code and report back when done. On timed_out, call again with `next`.",
        annotations(
            title = "Watch build",
            read_only_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn build_watch(
        &self,
        Parameters(p): Parameters<BuildWatchIn>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<WatchOut>, ToolFailure> {
        let max = self.core.watch_limit(p.timeout_seconds);
        let opts = WatchOpts {
            max,
            poll: BUILD_POLL,
            fail_fast: p.fail_fast,
        };

        // One drain task, so progress values reach the client in order.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (peer, token, t0) = (
            ctx.peer.clone(),
            ctx.meta.get_progress_token(),
            Instant::now(),
        );
        let drain = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if let Some(tok) = &token {
                    let param =
                        ProgressNotificationParam::new(tok.clone(), t0.elapsed().as_secs_f64())
                            .with_total(max.as_secs_f64())
                            .with_message(msg);
                    let _ = peer.notify_progress(param).await;
                }
            }
        });
        let res = self.core.build_watch(&p, opts, &ctx.ct, tx).await;
        let _ = drain.await;
        let mut out = res?;

        let failed = matches!(
            out.status,
            WatchStatus::Failed | WatchStatus::FailedStageWhileRunning
        );
        if failed && p.ask_on_failure && can_elicit(&ctx) {
            let stage = out
                .diagnosis
                .as_ref()
                .and_then(|d| d.failure.as_ref())
                .map(|f| f.stage.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "?".into());
            let prompt = format!(
                "Jenkins build {} #{} failed at stage '{stage}'{}.\nWhat should happen next?",
                out.job,
                out.number.unwrap_or_default(),
                if out.building {
                    " and is still running"
                } else {
                    ""
                },
            );
            // Only recorded: a stop still goes through build_stop and its own confirmation.
            out.user_choice = Some(
                match ctx
                    .peer
                    .elicit_with_timeout::<NextStep>(prompt, Some(ASK_TIMEOUT))
                    .await
                {
                    Ok(Some(s)) => format!("{:?}", s.action).to_lowercase(),
                    Ok(None)
                    | Err(ElicitationError::UserDeclined | ElicitationError::UserCancelled) => {
                        "dismissed".into()
                    }
                    Err(e) => {
                        out.warnings.push(format!("could not ask the user: {e}"));
                        "not_asked".into()
                    }
                },
            );
        }
        Ok(Json(out))
    }
}
