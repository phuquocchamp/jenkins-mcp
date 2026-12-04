//! Jenkins core: configuration, guard, REST client and the services the MCP
//! server (and later a CLI) call. It knows nothing about MCP or CLI types.

mod client;
pub mod config;
pub mod error;
pub mod guard;
pub mod jobpath;
pub mod model;
mod service;
mod text;

pub use config::{Config, Secret};
pub use error::{Code, CoreError};
pub use guard::Tier;
pub use model::*;
pub use service::{
    watch::WatchOpts,
    write::{StopPlan, needs_confirmation},
};

use client::JenkinsClient;
use guard::Guard;
use jobpath::{BuildRef, parse_job_input, url_host};

/// Entry point for all operations. Cheap to share behind an `Arc`.
#[derive(Debug)]
pub struct Core {
    cfg: Config,
    guard: Guard,
    client: JenkinsClient,
}

impl Core {
    pub fn new(cfg: Config) -> Result<Self, CoreError> {
        Ok(Self {
            guard: Guard::new(&cfg),
            client: JenkinsClient::new(&cfg)?,
            cfg,
        })
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn tier(&self) -> Tier {
        self.guard.tier()
    }

    /// Shared prologue of job operations: tier check, job parsing, controller
    /// and allow/deny checks. Returns the job path and the ref from a pasted URL.
    fn target(&self, tier: Tier, job: &str) -> Result<(String, Option<BuildRef>), CoreError> {
        self.guard.check_tier(tier)?;
        if let Some(host) = url_host(job)
            && Some(host.as_str())
                != self
                    .cfg
                    .base_url
                    .host_str()
                    .map(str::to_ascii_lowercase)
                    .as_deref()
        {
            return Err(
                CoreError::usage(format!("'{job}' belongs to another Jenkins controller"))
                    .hint(format!("this server is connected to {}", self.cfg.base_url)),
            );
        }
        let (path, r) = parse_job_input(job)?;
        self.guard.check_job(&path)?;
        Ok((path, r))
    }

    /// Job path and ref: explicit ref, then the pasted URL's, then `default`.
    fn prepare(
        &self,
        tier: Tier,
        job: &str,
        r: Option<&RefInput>,
        default: BuildRef,
    ) -> Result<(String, BuildRef), CoreError> {
        let (path, url_ref) = self.target(tier, job)?;
        let r = match r {
            Some(r) => parse_ref(r)?,
            None => url_ref.unwrap_or(default),
        };
        Ok((path, r))
    }

    fn lines_cap(&self, requested: Option<usize>) -> (usize, bool) {
        let max = self.cfg.max_log_lines;
        match requested {
            None | Some(0) => (max, false),
            Some(n) if n > max => (max, true),
            Some(n) => (n, false),
        }
    }
}

pub(crate) fn parse_ref(r: &RefInput) -> Result<BuildRef, CoreError> {
    match r {
        RefInput::Number(n) => BuildRef::parse(&n.to_string()),
        RefInput::Text(s) => BuildRef::parse(s),
    }
}
