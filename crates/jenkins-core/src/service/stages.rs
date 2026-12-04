//! Stage model of a build: Pipeline Graph View first, wfapi as fallback.

use std::collections::{HashMap, HashSet};

use crate::{
    Code, Core, CoreError,
    client::{GraphStage, GraphStep},
    model::{FailedStep, Stage, StageError, Stages},
    text::first_line,
};

pub(crate) const SOURCE_PGV: &str = "pipeline-graph-view";
pub(crate) const SOURCE_WFAPI: &str = "wfapi";
/// Bounds the per-stage node calls of the wfapi fallback.
const MAX_WFAPI_LOOKUPS: usize = 20;

/// Stages of one build, with the steps when known (None with wfapi).
pub(crate) struct StageView {
    pub out: Stages,
    pub steps: Option<Vec<GraphStep>>,
}

impl Core {
    /// Pipeline Graph View tells failed stages from stages skipped after a
    /// failure (wfapi reports both as FAILED) and nests parallel branches.
    pub(crate) async fn load_stages(
        &self,
        path: &str,
        n: u64,
        step_errors: bool,
    ) -> Result<StageView, CoreError> {
        let (tree, steps) =
            tokio::join!(self.client.stage_tree(path, n), self.client.steps(path, n));
        match tree {
            Ok(tree) => Ok(self
                .stages_from_graph(path, n, tree, steps.ok(), step_errors)
                .await),
            Err(e) if e.is(Code::NotFound) || e.is(Code::Forbidden) => {
                self.stages_from_wfapi(path, n).await
            }
            Err(e) => Err(e),
        }
    }

    async fn stages_from_graph(
        &self,
        path: &str,
        n: u64,
        tree: Vec<GraphStage>,
        steps: Option<Vec<GraphStep>>,
        step_errors: bool,
    ) -> StageView {
        let mut stages = flatten(&tree);
        attach_failed_steps(&mut stages, steps.as_deref().unwrap_or_default());
        mark_inherited(&mut stages);
        let first = first_failed(&stages);
        // The step error is nearly always "script returned exit code N", so
        // only the first failure gets one request.
        if step_errors
            && !first.is_empty()
            && let Some(st) = stages.iter_mut().find(|s| s.id == first)
            && let Some(fs) = st.failed_step.as_mut()
            && let Ok(msg) = self.client.step_error(path, n, &fs.id).await
            && !msg.trim().is_empty()
        {
            let e = StageError {
                kind: String::new(),
                message: first_line(&msg),
            };
            fs.error = Some(e.clone());
            st.error = Some(e);
        }
        let (status, duration_ms) = overall_status(&stages);
        StageView {
            out: Stages {
                status,
                duration_ms,
                source: SOURCE_PGV.into(),
                first_failed: first,
                stages,
            },
            steps,
        }
    }

    async fn stages_from_wfapi(&self, path: &str, n: u64) -> Result<StageView, CoreError> {
        let run = self.client.run(path, n).await?;
        let mut stages = run.stages;
        // wfapi marks stages skipped after a failure as FAILED too. A real
        // failure has a FAILED flow node; a skipped stage has none.
        let mut failed: Vec<usize> = (0..stages.len())
            .filter(|&i| stages[i].status == "FAILED")
            .collect();
        failed.sort_by_key(|&i| stages[i].start_ms);
        let mut saw_real = false;
        for &i in failed.iter().take(MAX_WFAPI_LOOKUPS) {
            let Ok(nodes) = self.client.stage_nodes(path, n, &stages[i].id).await else {
                continue;
            };
            let all_ok = !nodes.is_empty() && nodes.iter().all(|nd| nd.status == "SUCCESS");
            let step = nodes
                .iter()
                .find(|nd| nd.status == "FAILED")
                .map(|nd| FailedStep {
                    id: nd.id.clone(),
                    name: if nd.command.is_empty() {
                        nd.name.clone()
                    } else {
                        nd.command.clone()
                    },
                    error: nd.error.clone(),
                });
            let st = &mut stages[i];
            match step {
                Some(s) => {
                    st.failed_step = Some(s);
                    saw_real = true;
                }
                // Only after a real failure and only when every node succeeded.
                None if saw_real && all_ok => {
                    st.status = "SKIPPED".into();
                    st.skipped_after_failure = true;
                }
                None => {}
            }
        }
        let first_failed = first_failed(&stages);
        Ok(StageView {
            out: Stages {
                status: run.status,
                duration_ms: run.duration_ms,
                source: SOURCE_WFAPI.into(),
                first_failed,
                stages,
            },
            steps: None,
        })
    }
}

fn flatten(tree: &[GraphStage]) -> Vec<Stage> {
    fn walk(gs: &[GraphStage], parent: &str, out: &mut Vec<Stage>) {
        for g in gs {
            out.push(Stage {
                id: g.id.clone(),
                name: g.name.clone(),
                kind: g.kind.to_lowercase(),
                parent_id: parent.into(),
                status: graph_status(&g.state),
                start_ms: g.start_time_millis,
                duration_ms: g.total_duration_millis,
                error: None,
                failed_step: None,
                inherited: false,
                skipped_after_failure: false,
            });
            walk(&g.children, &g.id, out);
        }
    }
    let mut out = Vec::new();
    walk(tree, "", &mut out);
    out
}

fn attach_failed_steps(stages: &mut [Stage], steps: &[GraphStep]) {
    let mut first: HashMap<&str, &GraphStep> = HashMap::new();
    for st in steps.iter().filter(|s| graph_status(&s.state) == "FAILED") {
        first.entry(st.stage_id.as_str()).or_insert(st);
    }
    for st in stages.iter_mut().filter(|s| s.status == "FAILED") {
        if let Some(fs) = first.get(st.id.as_str()) {
            st.failed_step = Some(FailedStep {
                id: fs.id.clone(),
                name: fs.name.clone(),
                error: None,
            });
        }
    }
}

/// FAILED stages without a failing step of their own that contain a failed
/// stage only failed because the nested stage did.
pub(crate) fn mark_inherited(stages: &mut [Stage]) {
    let parents: HashSet<String> = stages
        .iter()
        .filter(|s| s.status == "FAILED" && !s.parent_id.is_empty())
        .map(|s| s.parent_id.clone())
        .collect();
    for st in stages.iter_mut() {
        if st.status == "FAILED" && st.failed_step.is_none() && parents.contains(&st.id) {
            st.inherited = true;
        }
    }
}

/// The earliest FAILED stage with a failing step, else the earliest FAILED
/// stage without a FAILED child.
pub(crate) fn first_failed(stages: &[Stage]) -> String {
    let pick = |ok: &dyn Fn(&Stage) -> bool| {
        stages
            .iter()
            .filter(|s| s.status == "FAILED" && ok(s))
            .min_by_key(|s| s.start_ms)
            .map(|s| s.id.clone())
    };
    if let Some(id) = pick(&|s| s.failed_step.is_some()) {
        return id;
    }
    let parents: HashSet<&str> = stages
        .iter()
        .filter(|s| s.status == "FAILED" && !s.parent_id.is_empty())
        .map(|s| s.parent_id.as_str())
        .collect();
    pick(&|s| !parents.contains(s.id.as_str())).unwrap_or_default()
}

/// Run status from top-level stages (the graph tree has none) and their wall-clock span.
fn overall_status(stages: &[Stage]) -> (String, i64) {
    let rank = |s: &str| match s {
        "IN_PROGRESS" => 6,
        "FAILED" => 5,
        "ABORTED" => 4,
        "UNSTABLE" => 3,
        "PAUSED_PENDING_INPUT" => 2,
        "SUCCESS" => 1,
        _ => 0,
    };
    let (mut status, mut best, mut start, mut end) = (String::new(), 0, 0i64, 0i64);
    for st in stages.iter().filter(|s| s.parent_id.is_empty()) {
        if rank(&st.status) > best {
            status = st.status.clone();
            best = rank(&st.status);
        }
        if st.start_ms > 0 {
            if start == 0 || st.start_ms < start {
                start = st.start_ms;
            }
            end = end.max(st.start_ms + st.duration_ms);
        }
    }
    if status.is_empty() && !stages.is_empty() {
        status = "NOT_EXECUTED".into();
    }
    (status, (end - start).max(0))
}

/// Maps a Pipeline Graph View state to the wfapi-style status.
pub(crate) fn graph_status(state: &str) -> String {
    match state.to_ascii_lowercase().as_str() {
        "success" => "SUCCESS",
        "failure" => "FAILED",
        "unstable" => "UNSTABLE",
        "aborted" => "ABORTED",
        "skipped" => "SKIPPED",
        "running" => "IN_PROGRESS",
        "paused" => "PAUSED_PENDING_INPUT",
        "not_built" => "NOT_EXECUTED",
        "queued" => "QUEUED",
        other => return other.to_ascii_uppercase(),
    }
    .into()
}

/// By exact id, then by case-insensitive name; several stages with the name is a usage error.
pub(crate) fn select_stage<'a>(
    stages: &'a [Stage],
    sel: &str,
    n: u64,
) -> Result<&'a Stage, CoreError> {
    if let Some(s) = stages.iter().find(|s| s.id == sel) {
        return Ok(s);
    }
    let hits: Vec<&Stage> = stages
        .iter()
        .filter(|s| s.name.eq_ignore_ascii_case(sel))
        .collect();
    match hits.as_slice() {
        [one] => Ok(one),
        [] => {
            let e = CoreError::not_found(format!("stage '{sel}' not found in build {n}"));
            Err(if stages.is_empty() {
                e.hint("the build has no pipeline stages; omit stage to read the console log")
            } else {
                e.hint(format!(
                    "stages: {}",
                    stages
                        .iter()
                        .map(|s| s.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })
        }
        many => Err(CoreError::usage(format!(
            "{} stages are named '{sel}' in build {n}",
            many.len()
        ))
        .hint(format!(
            "pass the stage id instead: {}",
            many.iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// `id` and the ids of all stages nested below it.
pub(crate) fn descendants(stages: &[Stage], id: &str) -> HashSet<String> {
    let mut set = HashSet::from([id.to_owned()]);
    loop {
        let before = set.len();
        for st in stages {
            if set.contains(&st.parent_id) {
                set.insert(st.id.clone());
            }
        }
        if set.len() == before {
            return set;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(id: &str, parent: &str, status: &str, start: i64, failed_step: bool) -> Stage {
        Stage {
            id: id.into(),
            name: format!("S{id}"),
            kind: String::new(),
            parent_id: parent.into(),
            status: status.into(),
            start_ms: start,
            duration_ms: 10,
            error: None,
            failed_step: failed_step.then(|| FailedStep {
                id: format!("{id}-step"),
                name: "sh".into(),
                error: None,
            }),
            inherited: false,
            skipped_after_failure: false,
        }
    }

    #[test]
    fn parallel_failure_is_inherited_by_parent() {
        let mut s = vec![
            st("1", "", "SUCCESS", 1, false),
            st("2", "", "FAILED", 2, false),
            st("3", "2", "SUCCESS", 3, false),
            st("4", "2", "FAILED", 4, true),
        ];
        mark_inherited(&mut s);
        assert!(s[1].inherited && !s[3].inherited);
        assert_eq!(first_failed(&s), "4");
        assert_eq!(overall_status(&s).0, "FAILED");
    }

    #[test]
    fn first_failed_without_steps_prefers_leaf() {
        let s = vec![
            st("2", "", "FAILED", 2, false),
            st("4", "2", "FAILED", 4, false),
        ];
        assert_eq!(first_failed(&s), "4");
        assert_eq!(first_failed(&[st("1", "", "SUCCESS", 1, false)]), "");
    }

    #[test]
    fn earliest_real_failure_wins() {
        let s = vec![
            st("5", "", "FAILED", 9, true),
            st("6", "", "FAILED", 3, true),
        ];
        assert_eq!(first_failed(&s), "6");
    }

    #[test]
    fn graph_flatten_and_steps() {
        let tree: Vec<GraphStage> = serde_json::from_str(
            r#"[{"id":"2","name":"Build","type":"STAGE","state":"success","startTimeMillis":1},
                {"id":"5","name":"Tests","type":"STAGE","state":"failure","startTimeMillis":2,
                 "children":[{"id":"6","name":"unit","type":"PARALLEL","state":"failure","startTimeMillis":3},
                             {"id":"7","name":"lint","type":"PARALLEL","state":"success","startTimeMillis":3}]},
                {"id":"9","name":"Deploy","type":"STAGE","state":"skipped","startTimeMillis":0}]"#,
        )
        .unwrap();
        let mut s = flatten(&tree);
        assert_eq!(s.len(), 5);
        assert_eq!(s[2].parent_id, "5");
        assert_eq!(s[2].kind, "parallel");
        assert_eq!(s[4].status, "SKIPPED");
        let steps = vec![GraphStep {
            id: "8".into(),
            name: "make test".into(),
            stage_id: "6".into(),
            state: "failure".into(),
        }];
        attach_failed_steps(&mut s, &steps);
        mark_inherited(&mut s);
        assert_eq!(first_failed(&s), "6");
        assert!(s[1].inherited);
        assert_eq!(s[2].failed_step.as_ref().unwrap().name, "make test");
    }

    #[test]
    fn stage_selection() {
        let s = vec![
            st("1", "", "SUCCESS", 1, false),
            st("2", "", "FAILED", 2, false),
        ];
        assert_eq!(select_stage(&s, "s2", 7).unwrap().id, "2");
        assert_eq!(select_stage(&s, "1", 7).unwrap().id, "1");
        assert!(select_stage(&s, "nope", 7).unwrap_err().is(Code::NotFound));
        let dup = vec![
            st("1", "", "SUCCESS", 1, false),
            st("1b", "", "SUCCESS", 1, false),
        ]
        .into_iter()
        .map(|mut x| {
            x.name = "Same".into();
            x
        })
        .collect::<Vec<_>>();
        assert!(select_stage(&dup, "same", 7).unwrap_err().is(Code::Usage));
        let d = descendants(
            &[
                st("2", "", "FAILED", 2, false),
                st("4", "2", "FAILED", 4, true),
                st("8", "4", "x", 5, false),
            ],
            "2",
        );
        assert_eq!(d.len(), 3);
    }
}
