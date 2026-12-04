use crate::{
    Core, CoreError, Tier,
    client::join_path,
    guard::denied_job,
    jobpath::{BuildRef, parse_job_input},
    model::*,
    text::trim_text,
};

const DEFAULT_LIST_LIMIT: usize = 50;

impl Core {
    pub async fn whoami(&self) -> Result<WhoamiOut, CoreError> {
        let (id, full_name) = self.client.whoami().await?;
        let c = &self.cfg;
        let mut allowed_jobs = c.allow_jobs.clone();
        allowed_jobs.extend(c.deny_jobs.iter().map(|d| format!("!{d}")));
        Ok(WhoamiOut {
            id,
            full_name,
            url: self.client.base_url(),
            tier: self.tier().to_string(),
            allowed_jobs,
        })
    }

    /// Direct children of a folder. Children hidden by the job globs are
    /// dropped before counting; folders leading to allowed jobs stay visible.
    pub async fn job_list(&self, input: &JobListIn) -> Result<JobListOut, CoreError> {
        let folder = match input.folder.as_deref().map(str::trim) {
            None | Some("") => String::new(),
            Some(f) => {
                let (p, _) = parse_job_input(f)?;
                if !self.guard.allowed_or_ancestor(&p) {
                    return Err(denied_job(&p));
                }
                p
            }
        };
        let limit = input.limit.filter(|&l| l > 0).unwrap_or(DEFAULT_LIST_LIMIT);
        let jobs: Vec<JobSummary> = self
            .client
            .list_jobs(&folder)
            .await?
            .into_iter()
            .filter(|j| {
                let p = if j.path.is_empty() {
                    join_path(&folder, &j.name)
                } else {
                    j.path.clone()
                };
                self.guard.allowed(&p) || (j.container && self.guard.allowed_or_ancestor(&p))
            })
            .collect();
        let total = jobs.len();
        Ok(JobListOut {
            folder,
            truncated: total > limit,
            jobs: jobs.into_iter().take(limit).collect(),
            total,
        })
    }

    pub async fn job_get(&self, input: &JobIn) -> Result<Job, CoreError> {
        let (path, _) = self.target(Tier::Read, &input.job)?;
        self.client.job(&path).await
    }

    pub async fn build_get(&self, input: &BuildGetIn) -> Result<Build, CoreError> {
        let (path, r) =
            self.prepare(Tier::Read, &input.job, input.r#ref.as_ref(), BuildRef::Last)?;
        let mut b = self.client.build(&path, r).await?;
        if input.include_stages {
            b.stages = Some(self.load_stages(&path, b.number, true).await?.out);
        }
        Ok(b)
    }

    pub async fn test_failed(&self, input: &TestFailedIn) -> Result<TestFailedOut, CoreError> {
        let (path, r) =
            self.prepare(Tier::Read, &input.job, input.r#ref.as_ref(), BuildRef::Last)?;
        let n = self.client.resolve(&path, r).await?;
        self.failed_tests(&path, n, input.limit.unwrap_or(0)).await
    }

    /// Test report of build n; limit 0 means the default.
    pub(crate) async fn failed_tests(
        &self,
        path: &str,
        n: u64,
        limit: usize,
    ) -> Result<TestFailedOut, CoreError> {
        let limit = if limit == 0 {
            DEFAULT_LIST_LIMIT
        } else {
            limit
        };
        let mut rep = self.client.tests(path, n).await?;
        rep.truncated = rep.failed.len() > limit;
        rep.failed.truncate(limit);
        for c in &mut rep.failed {
            c.error_details = trim_text(&c.error_details, 500);
        }
        Ok(rep)
    }
}
