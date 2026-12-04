//! Write and danger operations: trigger and stop.

use std::collections::BTreeMap;

use serde_json::json;

use crate::{
    Code, Core, CoreError, Tier, client::run_path, jobpath::job_url_path, model::*, parse_ref,
};

/// A stop resolved to a fixed build number, shown to the human before it runs.
#[derive(Debug, Clone)]
pub struct StopPlan {
    pub job: String,
    pub number: u64,
    pub path: String,
}

impl StopPlan {
    pub fn prompt(&self) -> String {
        format!(
            "Stop build #{} of {}?\n\nPOST {}",
            self.number, self.job, self.path
        )
    }
}

impl Core {
    /// Starts a build. Unknown parameter names and invalid choice values are
    /// rejected, because Jenkins would silently run with defaults.
    pub async fn build_trigger(
        &self,
        input: &BuildTriggerIn,
    ) -> Result<BuildTriggerOut, CoreError> {
        let (path, _) = self.target(Tier::Write, &input.job)?;
        if input.params.keys().any(|k| k.trim().is_empty()) {
            return Err(CoreError::usage("parameter name is empty"));
        }
        let job = self.client.job(&path).await?;
        let parameterized = !job.parameters.is_empty();
        if !parameterized && !input.params.is_empty() {
            return Err(CoreError::usage(format!(
                "job '{path}' defines no parameters, but {} were given",
                input.params.len()
            ))
            .hint("drop the parameters; for a multibranch branch whose Jenkinsfile declares parameters, run one build first so Jenkins learns them"));
        }
        let mut warnings = vec![];
        let known: Vec<&str> = job.parameters.iter().map(|d| d.name.as_str()).collect();
        let unknown: Vec<&str> = input
            .params
            .keys()
            .map(String::as_str)
            .filter(|k| !known.contains(k))
            .collect();
        if !unknown.is_empty() {
            if !input.allow_unknown {
                return Err(CoreError::usage(format!(
                    "unknown parameter {} for job '{path}'",
                    unknown.join(", ")
                ))
                .hint(format!(
                    "known parameters: {}; pass allow_unknown=true to send them anyway",
                    known.join(", ")
                ))
                .details(json!({"unknown": unknown, "known": known})));
            }
            warnings.push(format!(
                "parameters not defined by the job (Jenkins ignores them): {}",
                unknown.join(", ")
            ));
        }
        for d in job
            .parameters
            .iter()
            .filter(|d| d.kind == "ChoiceParameterDefinition" && !d.choices.is_empty())
        {
            if let Some(v) = input.params.get(&d.name)
                && !d.choices.contains(v)
            {
                return Err(CoreError::usage(format!(
                    "invalid value '{v}' for choice parameter {}",
                    d.name
                ))
                .hint(format!("choices: {}", d.choices.join(", "))));
            }
        }
        let plan = Plan {
            method: "POST".into(),
            path: format!(
                "{}{}",
                job_url_path(&path),
                if parameterized {
                    "buildWithParameters"
                } else {
                    "build"
                }
            ),
            params: if parameterized {
                input.params.clone()
            } else {
                BTreeMap::new()
            },
        };
        let mut out = BuildTriggerOut {
            job: path.clone(),
            dry_run: input.dry_run,
            plan,
            queue_id: None,
            next: None,
            warnings,
        };
        if input.dry_run {
            return Ok(out);
        }
        let qid = self.client.trigger(&out.plan).await?;
        out.queue_id = Some(qid);
        out.next = Some(Next {
            tool: "build_watch".into(),
            args: json!({"job": path, "queue_id": qid}),
        });
        Ok(out)
    }

    /// Resolves the build to stop, so the confirmation names a fixed number.
    pub async fn plan_stop(&self, input: &BuildStopIn) -> Result<StopPlan, CoreError> {
        let (path, _) = self.target(Tier::Danger, &input.job)?;
        let n = self.client.resolve(&path, parse_ref(&input.r#ref)?).await?;
        Ok(StopPlan {
            path: format!("{}stop", run_path(&path, n)),
            job: path,
            number: n,
        })
    }

    /// Runs a confirmed plan. Confirmation is the adapter's job.
    pub async fn stop(&self, plan: &StopPlan) -> Result<BuildStopOut, CoreError> {
        self.guard.check_tier(Tier::Danger)?;
        self.guard.check_job(&plan.job)?;
        self.client.stop(&plan.job, plan.number).await?;
        Ok(BuildStopOut {
            job: plan.job.clone(),
            number: plan.number,
            stopped: true,
        })
    }
}

/// NEEDS_CONFIRMATION carrying the plan.
pub fn needs_confirmation(plan: &StopPlan, why: &str) -> CoreError {
    CoreError::new(Code::NeedsConfirmation, format!("stopping build {} of '{}' needs confirmation ({why})", plan.number, plan.job))
        .hint(format!("show the plan to the user; only after they approve, call again with ref={} and confirm=true", plan.number))
        .details(json!({"method": "POST", "path": plan.path, "number": plan.number}))
}
