//! `jenkins-mcp`: MCP server over stdio for Jenkins.
//!
//! stdout carries JSON-RPC only; all logs go to stderr.

mod error;
mod server;
mod tools;

use std::{process::ExitCode, sync::Arc};

use jenkins_core::{Config, Core};
use rmcp::{ServiceExt, transport::stdio};
use tracing_subscriber::EnvFilter;

const HELP: &str = "jenkins-mcp: MCP server (stdio) for Jenkins

USAGE:
    jenkins-mcp            serve MCP over stdin/stdout
    jenkins-mcp --check    validate JENKINS_* env and the token, list the tools, then exit
    jenkins-mcp --version

ENV:
    JENKINS_URL             base URL, e.g. https://jenkins.example.com            (required)
    JENKINS_USER            Jenkins user id                                       (required)
    JENKINS_API_TOKEN       API token of that user                                (required)
    JENKINS_TIER            read | write | danger, default read
    JENKINS_ALLOWED_JOBS    comma-separated job globs, ! prefix denies, e.g. team-a/**,!team-a/prod/**
    JENKINS_MAX_LOG_LINES   log line cap, default 2000
    JENKINS_TIMEOUT_SECS    HTTP timeout per request, default 30
    JENKINS_WATCH_MAX_SECS  longest build_watch call, default 1800
    RUST_LOG                log filter (stderr), default jenkins_mcp=info,jenkins_core=info";

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("jenkins_mcp=info,jenkins_core=info")),
        )
        .init();

    let arg = std::env::args().nth(1);
    match arg.as_deref() {
        Some("-h" | "--help") => {
            eprintln!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Some("-V" | "--version") => {
            eprintln!("jenkins-mcp {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some("--check") | None => {}
        Some(other) => {
            eprintln!("unknown argument '{other}'\n\n{HELP}");
            return ExitCode::from(2);
        }
    }

    let core = match Config::from_env().and_then(Core::new) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("jenkins-mcp: {e}\nRun `jenkins-mcp --help` for the environment variables.");
            return ExitCode::FAILURE;
        }
    };
    let server = server::JenkinsServer::new(core.clone());

    if arg.as_deref() == Some("--check") {
        return match core.whoami().await {
            Ok(w) => {
                let jobs = if w.allowed_jobs.is_empty() {
                    "all".into()
                } else {
                    w.allowed_jobs.join(", ")
                };
                eprintln!(
                    "ok: {} as {} ({})\ntier: {}\njobs: {jobs}\ntools: {}",
                    w.url,
                    w.id,
                    w.full_name,
                    w.tier,
                    server.tool_names().join(", ")
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("jenkins-mcp: {e}");
                ExitCode::FAILURE
            }
        };
    }

    tracing::info!(url = %core.config().base_url, tier = %core.tier(), "starting jenkins-mcp on stdio");
    let service = match server.serve(stdio()).await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("MCP initialisation failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    match service.waiting().await {
        Ok(reason) => {
            tracing::info!(?reason, "jenkins-mcp stopped");
            ExitCode::SUCCESS
        }
        Err(e) => {
            tracing::error!("jenkins-mcp stopped with error: {e}");
            ExitCode::FAILURE
        }
    }
}
