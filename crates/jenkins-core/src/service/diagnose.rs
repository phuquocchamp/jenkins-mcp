//! "Why did this build fail" in one call. Parts that cannot be read become
//! warnings instead of failing the whole call.

use crate::{
    Code, Core, CoreError, Tier,
    jobpath::BuildRef,
    model::*,
    text::{Cleaner, cut_line, trim_text},
};

const DEFAULT_LOG_LINES: usize = 60;
const DEFAULT_TESTS: usize = 10;
const MAX_CHANGES: usize = 10;

impl Core {
    pub async fn build_diagnose(&self, input: &DiagnoseIn) -> Result<Diagnosis, CoreError> {
        let (path, r) = self.prepare(
            Tier::Read,
            &input.job,
            input.r#ref.as_ref(),
            BuildRef::LastFailed,
        )?;
        let build = self.client.build(&path, r).await?;
        self.diagnose_build(&path, build, input.log_lines, input.max_tests)
            .await
    }

    /// Diagnosis of an already fetched build (also used by build_watch).
    pub(crate) async fn diagnose_build(
        &self,
        path: &str,
        b: Build,
        log_lines: Option<usize>,
        max_tests: Option<usize>,
    ) -> Result<Diagnosis, CoreError> {
        let (want, _) = self.lines_cap(Some(
            log_lines.filter(|&l| l > 0).unwrap_or(DEFAULT_LOG_LINES),
        ));
        let max_tests = max_tests.filter(|&t| t > 0).unwrap_or(DEFAULT_TESTS);
        let n = b.number;
        let mut out = Diagnosis {
            job: path.into(),
            number: n,
            result: b.result.clone(),
            building: b.building,
            url: b.url.clone(),
            duration_ms: b.duration_ms,
            causes: b.causes.clone(),
            revision: b.revision.clone(),
            changes_total: b.changes.len(),
            changes: b
                .changes
                .iter()
                .take(MAX_CHANGES)
                .map(|c| Change {
                    message: trim_text(
                        c.message
                            .lines()
                            .find(|l| !l.trim().is_empty())
                            .unwrap_or(""),
                        200,
                    ),
                    ..c.clone()
                })
                .collect(),
            stage_source: String::new(),
            failure: None,
            failed_stages: vec![],
            tests: None,
            next: vec![],
            warnings: vec![],
        };
        if b.result == "SUCCESS" && !b.building {
            return Ok(out);
        }
        let mut warnings = Vec::new();
        let mut warn = |part: &str, e: CoreError| out_warn(&mut warnings, part, e);
        let clean = Cleaner { raw: false };

        match self.load_stages(path, n, true).await {
            Ok(v) if !v.out.stages.is_empty() => {
                out.stage_source = v.out.source.clone();
                out.failed_stages = v
                    .out
                    .stages
                    .iter()
                    .filter(|s| s.failed_step.is_some())
                    .map(|s| s.name.clone())
                    .collect();
                if let Some(st) = v.out.stages.iter().find(|s| s.id == v.out.first_failed) {
                    let mut f = Failure {
                        stage_id: st.id.clone(),
                        stage: st.name.clone(),
                        step: st.failed_step.clone(),
                        log: String::new(),
                        highlights: vec![],
                        log_lines: 0,
                        log_source: "stage".into(),
                        log_truncated: false,
                    };
                    let ids = match &st.failed_step {
                        Some(fs) => {
                            f.log_source = "step".into();
                            vec![fs.id.clone()]
                        }
                        None => self
                            .stage_node_ids(path, n, &v, st)
                            .await
                            .unwrap_or_else(|e| {
                                warn("stage steps", e);
                                vec![]
                            }),
                    };
                    if !ids.is_empty() {
                        match self
                            .tail_nodes(path, n, &ids, want, clean, f.log_source == "step")
                            .await
                        {
                            Ok(nt) => {
                                fill_log(&mut f, nt.lines, nt.total);
                                f.highlights = nt.highlights;
                            }
                            Err(e) => warn("step log", e),
                        }
                    }
                    out.failure = Some(f);
                }
            }
            Ok(_) => {}
            Err(e) if e.is(Code::NotFound) => {}
            Err(e) => warn("stages", e),
        }
        if out.failure.is_none() && !b.result.is_empty() && b.result != "SUCCESS" {
            // Not a Pipeline, or it failed outside any stage: use the console.
            let mut f = Failure {
                stage_id: String::new(),
                stage: String::new(),
                step: None,
                log: String::new(),
                highlights: vec![],
                log_lines: 0,
                log_source: "console".into(),
                log_truncated: false,
            };
            match self.tail_console(path, n, want, clean).await {
                Ok((t, _, _)) => {
                    let total = t.total;
                    fill_log(&mut f, t.into_lines(), total);
                }
                Err(e) => warn("console log", e),
            }
            out.failure = Some(f);
        }

        match self.failed_tests(path, n, max_tests).await {
            Ok(t) if t.has_report => out.tests = Some(t),
            Ok(_) => {}
            Err(e) => warn("tests", e),
        }

        out.warnings = warnings;
        if let Some(f) = &out.failure {
            if !f.stage_id.is_empty() {
                out.next.push(format!(
                    "build_log job={path} ref={n} stage={} lines=500 (whole stage, more context)",
                    f.stage_id
                ));
            }
            out.next.push(format!(
                "log_search job={path} ref={n} pattern=\"(?i)error|exception|failed\" context=3"
            ));
        }
        if let Some(t) = &out.tests
            && t.fail_count as usize > t.failed.len()
        {
            out.next.push(format!(
                "test_failed job={path} ref={n} limit={}",
                t.fail_count
            ));
        }
        Ok(out)
    }
}

fn out_warn(w: &mut Vec<String>, part: &str, e: CoreError) {
    w.push(format!("{part}: {}", e.message));
}

/// The log excerpt without blank lines at either edge.
fn fill_log(f: &mut Failure, lines: Vec<String>, total: usize) {
    let start = lines
        .iter()
        .position(|l| !l.trim().is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(start, |i| i + 1);
    let kept: Vec<String> = lines[start..end]
        .iter()
        .map(|l| cut_line(l, 2000))
        .collect();
    f.log_lines = kept.len();
    f.log_truncated = total > kept.len();
    f.log = kept.join("\n");
}
