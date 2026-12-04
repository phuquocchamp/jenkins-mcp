use jenkins_core::model::*;
use rmcp::{Json, handler::server::wrapper::Parameters, tool, tool_router};

use crate::{error::ToolFailure, server::JenkinsServer};

#[tool_router(router = read_router, vis = "pub(crate)")]
impl JenkinsServer {
    #[tool(
        description = "Check the connection: the Jenkins user the token authenticates as, the base URL, the server's tier and job globs.",
        annotations(
            title = "Who am I",
            read_only_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn whoami(&self) -> Result<Json<WhoamiOut>, ToolFailure> {
        Ok(Json(self.core.whoami().await?))
    }

    #[tool(
        description = "Discover jobs: lists direct children of a folder or multibranch project (root if empty) with path, kind and status color.",
        annotations(
            title = "List jobs",
            read_only_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn job_list(
        &self,
        Parameters(p): Parameters<JobListIn>,
    ) -> Result<Json<JobListOut>, ToolFailure> {
        Ok(Json(self.core.job_list(&p).await?))
    }

    #[tool(
        description = "Inspect a job before building: kind, last build numbers and parameter definitions (names, defaults, choices).",
        annotations(
            title = "Get job",
            read_only_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn job_get(&self, Parameters(p): Parameters<JobIn>) -> Result<Json<Job>, ToolFailure> {
        Ok(Json(self.core.job_get(&p).await?))
    }

    #[tool(
        description = "Check a build: result, building flag, duration, causes, parameters, revision and changes. include_stages=true adds the pipeline stages with status, error and failing step; first_failed names the stage to read.",
        annotations(
            title = "Get build",
            read_only_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn build_get(
        &self,
        Parameters(p): Parameters<BuildGetIn>,
    ) -> Result<Json<Build>, ToolFailure> {
        Ok(Json(self.core.build_get(&p).await?))
    }

    #[tool(
        description = "Start here for a failed build: one call returns the result, the first failing stage and step (command + error), the end of that step's log with error highlights, failed tests and SCM changes. Defaults to the last failed build.",
        annotations(
            title = "Diagnose build",
            read_only_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn build_diagnose(
        &self,
        Parameters(p): Parameters<DiagnoseIn>,
    ) -> Result<Json<Diagnosis>, ToolFailure> {
        Ok(Json(self.core.build_diagnose(&p).await?))
    }

    #[tool(
        description = "Read the end of a build log: whole console, one stage (stage=name or id), or only the failing step (step=failed). ANSI codes and timestamps are stripped; output is capped at 64 KiB.",
        annotations(
            title = "Build log",
            read_only_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn build_log(
        &self,
        Parameters(p): Parameters<BuildLogIn>,
    ) -> Result<Json<BuildLogOut>, ToolFailure> {
        Ok(Json(self.core.build_log(&p).await?))
    }

    #[tool(
        description = "Grep a build's console log by regex without downloading it; returns matching lines with line numbers and context.",
        annotations(
            title = "Search log",
            read_only_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn log_search(
        &self,
        Parameters(p): Parameters<LogSearchIn>,
    ) -> Result<Json<LogSearchOut>, ToolFailure> {
        Ok(Json(self.core.log_search(&p).await?))
    }

    #[tool(
        description = "List failed JUnit test cases of a build with trimmed error details; has_report=false when there is no report.",
        annotations(
            title = "Failed tests",
            read_only_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn test_failed(
        &self,
        Parameters(p): Parameters<TestFailedIn>,
    ) -> Result<Json<TestFailedOut>, ToolFailure> {
        Ok(Json(self.core.test_failed(&p).await?))
    }
}
