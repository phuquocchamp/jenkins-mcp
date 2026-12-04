//! build_watch: poll a queued or running build until it fails, finishes or the
//! time is up. A stage failure returns at once with the diagnosis built in.

use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use super::stages::graph_status;
use crate::{
    Code, Core, CoreError, Tier,
    jobpath::{BuildRef, job_url_path},
    model::*,
    parse_ref,
};

const QUEUE_POLL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy)]
pub struct WatchOpts {
    pub max: Duration,
    pub poll: Duration,
    pub fail_fast: bool,
}

impl Core {
    /// Effective time limit of one watch call.
    pub fn watch_limit(&self, requested_secs: Option<u64>) -> Duration {
        let max = self.cfg.watch_max;
        requested_secs
            .filter(|&s| s > 0)
            .map_or(max, |s| Duration::from_secs(s).min(max))
    }

    /// Progress messages go to `events`; the adapter turns them into notifications.
    pub async fn build_watch(
        &self,
        input: &BuildWatchIn,
        opts: WatchOpts,
        cancel: &CancellationToken,
        events: UnboundedSender<String>,
    ) -> Result<WatchOut, CoreError> {
        let (path, url_ref) = self.target(Tier::Read, &input.job)?;
        let explicit = match &input.r#ref {
            Some(r) => Some(parse_ref(r)?),
            None => url_ref,
        };
        let started = Instant::now();
        let deadline = started + opts.max;
        let mut out = WatchOut {
            job: path.clone(),
            queue_id: input.queue_id,
            number: None,
            status: WatchStatus::TimedOut,
            result: String::new(),
            building: false,
            url: String::new(),
            elapsed_secs: 0,
            diagnosis: None,
            user_choice: None,
            next: None,
            warnings: vec![],
        };
        match (explicit, input.queue_id) {
            (Some(r), _) => out.number = Some(self.client.resolve(&path, r).await?),
            (None, Some(_)) => {}
            (None, None) => {
                return Err(CoreError::usage(
                    "pass the build number (ref) or the queue_id from build_trigger",
                ));
            }
        }

        let mut pgv = true;
        loop {
            if Instant::now() >= deadline {
                out.status = WatchStatus::TimedOut;
                out.next = Some(match out.number {
                    Some(n) => Next {
                        tool: "build_watch".into(),
                        args: json!({"job": path, "ref": n}),
                    },
                    None => Next {
                        tool: "build_watch".into(),
                        args: json!({"job": path, "queue_id": out.queue_id}),
                    },
                });
                break;
            }
            match out.number {
                None => {
                    let qid = out.queue_id.unwrap_or_default();
                    let q = self.client.queue_item(qid).await?;
                    check_queue_job(&q, &path)?;
                    if q.cancelled {
                        return Err(CoreError::new(
                            Code::Conflict,
                            format!("queue item {qid} was cancelled"),
                        ));
                    }
                    match q.build_number {
                        Some(n) => {
                            out.number = Some(n);
                            out.url = q.build_url;
                            continue;
                        }
                        None => {
                            let why = if q.why.is_empty() {
                                "waiting in the queue".into()
                            } else {
                                q.why
                            };
                            let _ = events.send(format!("queue item {qid}: {why}"));
                        }
                    }
                }
                Some(n) => match self.client.build(&path, BuildRef::Number(n)).await {
                    // The build can 404 for a moment right after it leaves the queue.
                    Err(e) if e.is(Code::NotFound) => {}
                    Err(e) => return Err(e),
                    Ok(b) => {
                        out.url = b.url.clone();
                        out.building = b.building;
                        out.result = b.result.clone();
                        if !b.building {
                            out.status = finished_status(&b.result);
                            if out.status != WatchStatus::Succeeded {
                                out.diagnosis =
                                    Some(self.diagnose_build(&path, b, None, None).await?);
                            }
                            break;
                        }
                        let (stage, failed) = if pgv {
                            self.stage_snapshot(&path, n, &mut pgv).await
                        } else {
                            (None, false)
                        };
                        let _ = events.send(match &stage {
                            Some(s) => format!("build #{n} running, stage {s}"),
                            None => format!("build #{n} running"),
                        });
                        if opts.fail_fast && failed {
                            out.status = WatchStatus::FailedStageWhileRunning;
                            out.diagnosis = Some(self.diagnose_build(&path, b, None, None).await?);
                            break;
                        }
                    }
                },
            }
            let nap = if out.number.is_none() {
                QUEUE_POLL
            } else {
                opts.poll
            };
            let nap = nap.min(deadline.saturating_duration_since(Instant::now()));
            tokio::select! {
                _ = tokio::time::sleep(nap) => {}
                _ = cancel.cancelled() => return Err(CoreError::new(Code::Cancelled, "watch cancelled by the client")),
            }
        }
        out.elapsed_secs = started.elapsed().as_secs();
        Ok(out)
    }

    /// Current stage name and whether any stage failed, from the cheap
    /// stages/tree call. Turns `pgv` off when the plugin is missing.
    async fn stage_snapshot(&self, path: &str, n: u64, pgv: &mut bool) -> (Option<String>, bool) {
        match self.client.stage_tree(path, n).await {
            Ok(tree) => {
                let mut all = Vec::new();
                let mut stack: Vec<_> = tree.iter().collect();
                while let Some(g) = stack.pop() {
                    all.push(g);
                    stack.extend(g.children.iter());
                }
                let failed = all.iter().any(|g| graph_status(&g.state) == "FAILED");
                let running = all
                    .iter()
                    .filter(|g| graph_status(&g.state) == "IN_PROGRESS")
                    .max_by_key(|g| g.start_time_millis)
                    .map(|g| g.name.clone());
                let done = tree
                    .iter()
                    .filter(|g| {
                        !matches!(
                            graph_status(&g.state).as_str(),
                            "IN_PROGRESS" | "QUEUED" | "NOT_EXECUTED"
                        )
                    })
                    .count();
                (
                    running.map(|r| format!("{r} ({done}/{})", tree.len())),
                    failed,
                )
            }
            Err(e) => {
                if e.is(Code::NotFound) || e.is(Code::Forbidden) {
                    *pgv = false;
                }
                (None, false)
            }
        }
    }
}

fn finished_status(result: &str) -> WatchStatus {
    match result {
        "SUCCESS" => WatchStatus::Succeeded,
        "UNSTABLE" => WatchStatus::Unstable,
        "ABORTED" => WatchStatus::Aborted,
        "NOT_BUILT" => WatchStatus::NotBuilt,
        _ => WatchStatus::Failed,
    }
}

/// A queue item may only be watched through the job it belongs to, or the
/// allowlist could be bypassed by passing another job's queue id.
fn check_queue_job(q: &QueueItem, path: &str) -> Result<(), CoreError> {
    if q.task_url.is_empty() {
        return Ok(());
    }
    let want = job_url_path(path).to_ascii_lowercase();
    let task = reqwest::Url::parse(&q.task_url)
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_default();
    if task.ends_with(&want) {
        Ok(())
    } else {
        Err(CoreError::denied(format!(
            "queue item {} does not belong to job '{path}'",
            q.id
        ))
        .hint("pass the job that build_trigger was called with"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_item_must_match_job() {
        let mut q = QueueItem {
            id: 7,
            why: String::new(),
            blocked: false,
            cancelled: false,
            build_number: None,
            build_url: String::new(),
            task_url: "https://ci/jenkins/job/team-a/job/App/".into(),
        };
        assert!(check_queue_job(&q, "team-a/app").is_ok());
        assert!(check_queue_job(&q, "team-b/app").is_err());
        q.task_url.clear();
        assert!(check_queue_job(&q, "x").is_ok());
        assert_eq!(finished_status("FAILURE"), WatchStatus::Failed);
    }
}
