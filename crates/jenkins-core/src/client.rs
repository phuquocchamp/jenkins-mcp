//! Jenkins REST client: basic auth, error mapping, crumb retry on POST, and the API calls.

use std::{collections::BTreeMap, sync::LazyLock, time::Duration};

use regex::Regex;
use reqwest::{
    Client, RequestBuilder, Response, StatusCode, Url,
    header::{ACCEPT, CONTENT_TYPE, COOKIE, LOCATION, SET_COOKIE},
    redirect,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{
    Code, Config, CoreError, Secret,
    jobpath::{BuildRef, escape, job_url_path},
    model::*,
};

const TREE_WHOAMI: &str = "id,fullName";
const TREE_JOBS: &str = "jobs[name,_class,color,url]";
const TREE_JOB: &str = "name,url,_class,color,buildable,\
lastBuild[number],lastSuccessfulBuild[number],lastFailedBuild[number],lastCompletedBuild[number],\
property[parameterDefinitions[name,type,description,defaultParameterValue[value],choices]]";
const TREE_BUILD: &str = "number,result,building,duration,estimatedDuration,timestamp,url,\
actions[causes[shortDescription],parameters[name,value],lastBuiltRevision[SHA1]],\
changeSets[items[commitId,msg,author[fullName]]]";
const TREE_TESTS: &str =
    "failCount,passCount,skipCount,suites[cases[className,name,status,errorDetails,duration]]";
const TREE_QUEUE: &str = "id,why,blocked,cancelled,executable[number,url],task[name,url]";

pub(crate) const JOB_NOT_FOUND_HINT: &str = "check the job path (job_list shows valid paths); multibranch branch names containing / are written with %2F, e.g. project/feature%2Ffoo";
const PGV_HINT: &str =
    "the Pipeline Graph View plugin is not installed, or the build is not a Pipeline";
const MAYBE_APPLIED: &str = "the request may already have been applied (the build may already be queued); check build_get before retrying";

static QUEUE_ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/queue/item/(\d+)").unwrap());

/// A stage of the Pipeline Graph View tree.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GraphStage {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub start_time_millis: i64,
    #[serde(default)]
    pub total_duration_millis: i64,
    #[serde(default)]
    pub placeholder: bool,
    #[serde(default)]
    pub children: Vec<GraphStage>,
}

/// A step of Pipeline Graph View `allSteps`.
#[derive(Debug, Clone)]
pub(crate) struct GraphStep {
    pub id: String,
    pub name: String,
    pub stage_id: String,
    pub state: String,
}

/// A flow node of a stage (wfapi).
#[derive(Debug, Clone)]
pub(crate) struct StageNode {
    pub id: String,
    pub name: String,
    pub status: String,
    pub command: String,
    pub error: Option<StageError>,
}

#[derive(Debug, Clone)]
pub(crate) struct Run {
    pub status: String,
    pub duration_ms: i64,
    pub stages: Vec<Stage>,
}

#[derive(Debug, Default, Deserialize)]
struct WfapiErr {
    #[serde(default)]
    message: String,
    #[serde(default, rename = "type")]
    kind: String,
}

fn stage_error(e: Option<WfapiErr>) -> Option<StageError> {
    e.filter(|e| !(e.message.is_empty() && e.kind.is_empty()))
        .map(|e| StageError {
            kind: e.kind,
            message: e.message,
        })
}

#[derive(Debug, Deserialize)]
struct NumberRef {
    number: u64,
}

#[derive(Debug)]
pub(crate) struct JenkinsClient {
    http: Client,
    /// Does not follow redirects, so a POST keeps its Location header.
    post: Client,
    base: String,
    user: String,
    token: Secret,
    timeout: Duration,
}

impl JenkinsClient {
    pub fn new(cfg: &Config) -> Result<Self, CoreError> {
        let build = |policy| {
            Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .redirect(policy)
                .user_agent(concat!("jenkins-mcp/", env!("CARGO_PKG_VERSION")))
                .build()
                .map_err(|e| CoreError::config(format!("cannot build HTTP client: {e}")))
        };
        Ok(Self {
            http: build(redirect::Policy::default())?,
            post: build(redirect::Policy::none())?,
            base: cfg.base_url.as_str().trim_end_matches('/').to_owned(),
            user: cfg.user.clone(),
            token: cfg.token.clone(),
            timeout: cfg.timeout,
        })
    }

    pub fn base_url(&self) -> String {
        format!("{}/", self.base)
    }

    /// `escaped_path` is already escaped (see `job_url_path`) and is never re-escaped.
    fn url(&self, escaped_path: &str, query: &[(&str, &str)]) -> Result<Url, CoreError> {
        let mut u = Url::parse(&format!("{}{escaped_path}", self.base))
            .map_err(|e| CoreError::usage(format!("invalid request URL: {e}")))?;
        if !query.is_empty() {
            u.query_pairs_mut().extend_pairs(query);
        }
        Ok(u)
    }

    async fn send(&self, rb: RequestBuilder, what: &str) -> Result<Response, CoreError> {
        let resp = rb
            .basic_auth(&self.user, Some(self.token.expose()))
            .send()
            .await
            .map_err(|e| transport(what, &e))?;
        tracing::debug!(what, status = resp.status().as_u16(), "jenkins request");
        if resp.status().is_client_error() || resp.status().is_server_error() {
            return Err(status_error(resp.status(), what));
        }
        Ok(resp)
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, CoreError> {
        let what = format!("GET {path}");
        let rb = self
            .http
            .get(self.url(path, query)?)
            .header(ACCEPT, "application/json");
        let resp = self.send(rb.timeout(self.timeout), &what).await?;
        let bytes = resp.bytes().await.map_err(|e| transport(&what, &e))?;
        serde_json::from_slice(&bytes).map_err(|e| {
            CoreError::upstream(format!(
                "{what}: unexpected response (not Jenkins JSON): {e}"
            ))
            .hint("check JENKINS_URL; a login or proxy page may have been returned")
        })
    }

    async fn get_text(&self, path: &str, query: &[(&str, &str)]) -> Result<String, CoreError> {
        let what = format!("GET {path}");
        let resp = self
            .send(
                self.http.get(self.url(path, query)?).timeout(self.timeout),
                &what,
            )
            .await?;
        let mut text = resp.text().await.map_err(|e| transport(&what, &e))?;
        text.truncate(text.floor_char_boundary(64 << 10));
        Ok(text)
    }

    /// GET whose body is read by the caller; bound by no per-request timeout.
    async fn stream(&self, path: &str, query: &[(&str, &str)]) -> Result<Response, CoreError> {
        self.send(
            self.http.get(self.url(path, query)?),
            &format!("GET {path}"),
        )
        .await
    }

    /// POST a form. On 403 it fetches a crumb once and retries with the crumb
    /// header and the crumb response's cookies. With `idempotent=false`, a
    /// failure after the request may have reached Jenkins is not retryable.
    async fn post_form(
        &self,
        path: &str,
        form: &BTreeMap<String, String>,
        idempotent: bool,
    ) -> Result<Option<String>, CoreError> {
        let what = format!("POST {path}");
        let url = self.url(path, &[])?;
        let body = serde_urlencoded(form);
        let send = |crumb: Option<&(String, String, String)>| {
            let mut rb = self
                .post
                .post(url.clone())
                .timeout(self.timeout)
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .basic_auth(&self.user, Some(self.token.expose()))
                .body(body.clone());
            if let Some((field, value, cookies)) = crumb {
                rb = rb.header(field.as_str(), value.as_str());
                if !cookies.is_empty() {
                    rb = rb.header(COOKIE, cookies.as_str());
                }
            }
            rb.send()
        };
        let not_retry = |e: CoreError| {
            if idempotent || !e.retryable {
                e
            } else {
                e.retryable(false).hint(MAYBE_APPLIED)
            }
        };
        let mut resp = send(None).await.map_err(|e| {
            let mapped = transport(&what, &e);
            if e.is_connect() {
                mapped
            } else {
                not_retry(mapped)
            }
        })?;
        if resp.status() == StatusCode::FORBIDDEN {
            let forbidden = status_error(resp.status(), &what);
            let Ok(crumb) = self.crumb().await else {
                return Err(forbidden);
            };
            resp = send(Some(&crumb))
                .await
                .map_err(|e| not_retry(transport(&what, &e)))?;
        }
        if resp.status().is_client_error() || resp.status().is_server_error() {
            return Err(not_retry(status_error(resp.status(), &what)));
        }
        Ok(resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned))
    }

    async fn crumb(&self) -> Result<(String, String, String), CoreError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Crumb {
            crumb_request_field: String,
            crumb: String,
        }
        let what = "GET /crumbIssuer/api/json";
        let resp = self
            .send(
                self.http
                    .get(self.url("/crumbIssuer/api/json", &[])?)
                    .timeout(self.timeout),
                what,
            )
            .await?;
        let cookies: Vec<String> = resp
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok()?.split(';').next().map(str::to_owned))
            .collect();
        let c: Crumb = resp
            .json()
            .await
            .map_err(|e| CoreError::upstream(format!("invalid crumb response: {e}")))?;
        Ok((c.crumb_request_field, c.crumb, cookies.join("; ")))
    }

    // ------------------------------------------------------------ API

    pub async fn whoami(&self) -> Result<(String, String), CoreError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Me {
            #[serde(default)]
            id: String,
            #[serde(default)]
            full_name: String,
        }
        let me: Me = self
            .get_json("/me/api/json", &[("tree", TREE_WHOAMI)])
            .await?;
        Ok((me.id, me.full_name))
    }

    pub async fn list_jobs(&self, folder: &str) -> Result<Vec<JobSummary>, CoreError> {
        #[derive(Deserialize)]
        struct Entry {
            #[serde(default, rename = "_class")]
            class: String,
            name: String,
            #[serde(default)]
            color: String,
            #[serde(default)]
            url: String,
        }
        #[derive(Deserialize)]
        struct R {
            jobs: Option<Vec<Entry>>,
        }
        let path = format!("{}api/json", job_url_path(folder));
        let r: R = self
            .get_json(&path, &[("tree", TREE_JOBS)])
            .await
            .map_err(|e| e.hint_if_none(Code::NotFound, JOB_NOT_FOUND_HINT))?;
        let jobs = r.jobs.ok_or_else(|| {
            CoreError::usage(format!("'{folder}' is not a folder or multibranch project"))
                .hint("use job_get for a single job")
        })?;
        Ok(jobs
            .into_iter()
            .map(|j| {
                let (kind, container) = job_kind(&j.class);
                JobSummary {
                    path: join_path(folder, &j.name),
                    name: j.name,
                    kind: kind.into(),
                    container,
                    color: j.color,
                    url: j.url,
                }
            })
            .collect())
    }

    pub async fn job(&self, path: &str) -> Result<Job, CoreError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Def {
            #[serde(default, rename = "_class")]
            class: String,
            #[serde(default)]
            name: String,
            #[serde(default, rename = "type")]
            kind: String,
            #[serde(default)]
            description: Option<String>,
            default_parameter_value: Option<DefVal>,
            #[serde(default)]
            choices: Option<Vec<String>>,
        }
        #[derive(Deserialize)]
        struct DefVal {
            #[serde(default)]
            value: Value,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Prop {
            #[serde(default)]
            parameter_definitions: Option<Vec<Def>>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct R {
            #[serde(default, rename = "_class")]
            class: String,
            #[serde(default)]
            name: String,
            #[serde(default)]
            url: String,
            #[serde(default)]
            color: Option<String>,
            #[serde(default)]
            buildable: bool,
            last_build: Option<NumberRef>,
            last_successful_build: Option<NumberRef>,
            last_failed_build: Option<NumberRef>,
            last_completed_build: Option<NumberRef>,
            #[serde(default)]
            property: Vec<Prop>,
        }
        let r: R = self
            .get_json(
                &format!("{}api/json", job_url_path(path)),
                &[("tree", TREE_JOB)],
            )
            .await
            .map_err(|e| e.hint_if_none(Code::NotFound, JOB_NOT_FOUND_HINT))?;
        let parameters = r
            .property
            .into_iter()
            .flat_map(|p| p.parameter_definitions.unwrap_or_default())
            .map(|d| ParamDef {
                kind: if d.kind.is_empty() {
                    short_class(&d.class)
                } else {
                    d.kind
                },
                name: d.name,
                description: d.description.unwrap_or_default(),
                default: d
                    .default_parameter_value
                    .map(|v| v.value)
                    .filter(|v| !v.is_null()),
                choices: d.choices.unwrap_or_default(),
            })
            .collect();
        Ok(Job {
            kind: job_kind(&r.class).0.into(),
            name: r.name,
            path: path.into(),
            url: r.url,
            class: r.class,
            color: r.color.unwrap_or_default(),
            buildable: r.buildable,
            last_build: r.last_build.map(|n| n.number),
            last_successful_build: r.last_successful_build.map(|n| n.number),
            last_failed_build: r.last_failed_build.map(|n| n.number),
            last_completed_build: r.last_completed_build.map(|n| n.number),
            parameters,
        })
    }

    pub async fn resolve(&self, job: &str, r: BuildRef) -> Result<u64, CoreError> {
        if let Some(n) = r.number() {
            return Ok(n);
        }
        let n: NumberRef = self
            .get_json(
                &format!("{}api/json", build_path(job, &r.segment())),
                &[("tree", "number")],
            )
            .await
            .map_err(|e| ref_not_found(e, r))?;
        Ok(n.number)
    }

    pub async fn build(&self, job: &str, r: BuildRef) -> Result<Build, CoreError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Cause {
            #[serde(default)]
            short_description: String,
        }
        #[derive(Deserialize)]
        struct P {
            #[serde(default)]
            name: String,
            #[serde(default)]
            value: Value,
        }
        #[derive(Deserialize)]
        struct Rev {
            #[serde(default, rename = "SHA1")]
            sha1: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Action {
            #[serde(default)]
            causes: Vec<Cause>,
            #[serde(default)]
            parameters: Vec<P>,
            last_built_revision: Option<Rev>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Author {
            #[serde(default)]
            full_name: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Item {
            #[serde(default)]
            commit_id: String,
            #[serde(default)]
            msg: String,
            author: Option<Author>,
        }
        #[derive(Deserialize)]
        struct ChangeSet {
            #[serde(default)]
            items: Vec<Item>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct R {
            number: u64,
            result: Option<String>,
            #[serde(default)]
            building: bool,
            #[serde(default)]
            duration: i64,
            #[serde(default)]
            estimated_duration: i64,
            #[serde(default)]
            timestamp: i64,
            #[serde(default)]
            url: String,
            // Many entries are `{}` or null.
            #[serde(default)]
            actions: Vec<Option<Action>>,
            #[serde(default)]
            change_sets: Vec<ChangeSet>,
        }
        let r: R = self
            .get_json(
                &format!("{}api/json", build_path(job, &r.segment())),
                &[("tree", TREE_BUILD)],
            )
            .await
            .map_err(|e| ref_not_found(e, r))?;
        let mut b = Build {
            job: job.into(),
            number: r.number,
            result: r.result.unwrap_or_default(),
            building: r.building,
            duration_ms: r.duration,
            estimated_duration_ms: r.estimated_duration,
            timestamp_ms: r.timestamp,
            url: r.url,
            causes: vec![],
            parameters: vec![],
            revision: String::new(),
            changes: vec![],
            stages: None,
        };
        for a in r.actions.into_iter().flatten() {
            b.causes.extend(
                a.causes
                    .into_iter()
                    .map(|c| c.short_description)
                    .filter(|s| !s.is_empty()),
            );
            b.parameters.extend(a.parameters.into_iter().map(|p| Param {
                name: p.name,
                value: p.value,
            }));
            if b.revision.is_empty()
                && let Some(rev) = a.last_built_revision
            {
                b.revision = rev.sha1;
            }
        }
        for cs in r.change_sets {
            b.changes.extend(cs.items.into_iter().map(|i| Change {
                commit_id: i.commit_id,
                message: i.msg,
                author: i.author.map(|a| a.full_name).unwrap_or_default(),
            }));
        }
        Ok(b)
    }

    pub async fn run(&self, job: &str, n: u64) -> Result<Run, CoreError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct S {
            #[serde(default)]
            id: String,
            #[serde(default)]
            name: String,
            #[serde(default)]
            status: String,
            #[serde(default)]
            start_time_millis: i64,
            #[serde(default)]
            duration_millis: i64,
            error: Option<WfapiErr>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct R {
            #[serde(default)]
            status: String,
            #[serde(default)]
            duration_millis: i64,
            #[serde(default)]
            stages: Vec<S>,
        }
        let r: R = self
            .get_json(&format!("{}wfapi/describe", run_path(job, n)), &[])
            .await
            .map_err(|e| {
                e.hint_if_none(
                    Code::NotFound,
                    "no pipeline data: the job may not be a Pipeline, or the build does not exist",
                )
            })?;
        Ok(Run {
            status: r.status,
            duration_ms: r.duration_millis,
            stages: r
                .stages
                .into_iter()
                .map(|s| Stage {
                    id: s.id,
                    name: s.name,
                    kind: String::new(),
                    parent_id: String::new(),
                    status: s.status,
                    start_ms: s.start_time_millis,
                    duration_ms: s.duration_millis,
                    error: stage_error(s.error),
                    failed_step: None,
                    inherited: false,
                    skipped_after_failure: false,
                })
                .collect(),
        })
    }

    pub async fn stage_nodes(
        &self,
        job: &str,
        n: u64,
        stage_id: &str,
    ) -> Result<Vec<StageNode>, CoreError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Node {
            #[serde(default)]
            id: String,
            #[serde(default)]
            name: String,
            #[serde(default)]
            status: String,
            #[serde(default)]
            parameter_description: Option<String>,
            error: Option<WfapiErr>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct R {
            #[serde(default)]
            stage_flow_nodes: Vec<Node>,
        }
        let r: R = self
            .get_json(
                &format!("{}wfapi/describe", node_path(job, n, stage_id)),
                &[],
            )
            .await?;
        Ok(r.stage_flow_nodes
            .into_iter()
            .map(|nd| StageNode {
                id: nd.id,
                name: nd.name,
                status: nd.status,
                command: nd.parameter_description.unwrap_or_default(),
                error: stage_error(nd.error),
            })
            .collect())
    }

    pub async fn stage_tree(&self, job: &str, n: u64) -> Result<Vec<GraphStage>, CoreError> {
        #[derive(Deserialize)]
        struct Data {
            #[serde(default)]
            stages: Vec<GraphStage>,
        }
        #[derive(Deserialize)]
        struct R {
            data: Option<Data>,
        }
        let r: R = self
            .get_json(&format!("{}stages/tree", run_path(job, n)), &[])
            .await
            .map_err(|e| e.hint_if_none(Code::NotFound, PGV_HINT))?;
        let data = r
            .data
            .ok_or_else(|| CoreError::not_found("stages/tree returned no data").hint(PGV_HINT))?;
        fn strip(v: Vec<GraphStage>) -> Vec<GraphStage> {
            v.into_iter()
                .filter(|g| !g.placeholder)
                .map(|mut g| {
                    g.children = strip(std::mem::take(&mut g.children));
                    g
                })
                .collect()
        }
        Ok(strip(data.stages))
    }

    pub async fn steps(&self, job: &str, n: u64) -> Result<Vec<GraphStep>, CoreError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct S {
            #[serde(default)]
            id: String,
            #[serde(default)]
            name: String,
            #[serde(default)]
            title: String,
            #[serde(default)]
            stage_id: String,
            #[serde(default)]
            state: String,
        }
        #[derive(Deserialize)]
        struct Data {
            #[serde(default)]
            steps: Vec<S>,
        }
        #[derive(Deserialize)]
        struct R {
            data: Option<Data>,
        }
        let r: R = self
            .get_json(&format!("{}stages/allSteps", run_path(job, n)), &[])
            .await
            .map_err(|e| e.hint_if_none(Code::NotFound, PGV_HINT))?;
        let data = r.data.ok_or_else(|| {
            CoreError::not_found("stages/allSteps returned no data").hint(PGV_HINT)
        })?;
        Ok(data
            .steps
            .into_iter()
            .map(|s| GraphStep {
                name: if s.name.is_empty() { s.title } else { s.name },
                id: s.id,
                stage_id: s.stage_id,
                state: s.state,
            })
            .collect())
    }

    pub async fn step_error(&self, job: &str, n: u64, node_id: &str) -> Result<String, CoreError> {
        self.get_text(
            &format!("{}stages/exceptionText", run_path(job, n)),
            &[("nodeId", node_id)],
        )
        .await
    }

    /// Full plain text of one flow node (wfapi/log would cap it at ~10 KB).
    pub async fn node_log(&self, job: &str, n: u64, node_id: &str) -> Result<Response, CoreError> {
        self.stream(
            &format!("{}log/logText/progressiveText", node_path(job, n, node_id)),
            &[("start", "0")],
        )
        .await
        .map_err(|e| e.hint_if_none(Code::NotFound, "the flow node has no log"))
    }

    /// Console size from `X-Text-Size`. HEAD, because a GET with a start past
    /// the end returns the whole log.
    pub async fn console_size(&self, job: &str, n: u64) -> Result<u64, CoreError> {
        let path = format!("{}logText/progressiveText", run_path(job, n));
        let rb = self
            .http
            .head(self.url(&path, &[("start", "0")])?)
            .timeout(self.timeout);
        let resp = self.send(rb, &format!("HEAD {path}")).await?;
        resp.headers()
            .get("X-Text-Size")
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .ok_or_else(|| CoreError::upstream("Jenkins sent no X-Text-Size for the console log"))
    }

    pub async fn console_from(&self, job: &str, n: u64, start: u64) -> Result<Response, CoreError> {
        self.stream(
            &format!("{}logText/progressiveText", run_path(job, n)),
            &[("start", &start.to_string())],
        )
        .await
        .map_err(|e| ref_not_found(e, BuildRef::Number(n)))
    }

    pub async fn console(&self, job: &str, n: u64) -> Result<Response, CoreError> {
        self.stream(&format!("{}consoleText", run_path(job, n)), &[])
            .await
            .map_err(|e| ref_not_found(e, BuildRef::Number(n)))
    }

    /// Counts and only FAILED/REGRESSION cases. A 404 means no report.
    pub async fn tests(&self, job: &str, n: u64) -> Result<TestFailedOut, CoreError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Case {
            #[serde(default)]
            class_name: String,
            #[serde(default)]
            name: String,
            #[serde(default)]
            status: String,
            #[serde(default)]
            error_details: Option<String>,
            #[serde(default)]
            duration: f64,
        }
        #[derive(Deserialize)]
        struct Suite {
            #[serde(default)]
            cases: Vec<Case>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct R {
            #[serde(default)]
            fail_count: u64,
            #[serde(default)]
            pass_count: u64,
            #[serde(default)]
            skip_count: u64,
            #[serde(default)]
            suites: Vec<Suite>,
        }
        let mut out = TestFailedOut {
            job: job.into(),
            number: n,
            has_report: false,
            fail_count: 0,
            pass_count: 0,
            skip_count: 0,
            failed: vec![],
            truncated: false,
        };
        let r: R = match self
            .get_json(
                &format!("{}testReport/api/json", run_path(job, n)),
                &[("tree", TREE_TESTS)],
            )
            .await
        {
            Err(e) if e.is(Code::NotFound) => return Ok(out),
            r => r?,
        };
        out.has_report = true;
        out.fail_count = r.fail_count;
        out.pass_count = r.pass_count;
        out.skip_count = r.skip_count;
        out.failed = r
            .suites
            .into_iter()
            .flat_map(|s| s.cases)
            .filter(|c| c.status == "FAILED" || c.status == "REGRESSION")
            .map(|c| TestCase {
                class_name: c.class_name,
                name: c.name,
                status: c.status,
                error_details: c.error_details.unwrap_or_default(),
                duration_ms: (c.duration * 1000.0).round() as i64,
            })
            .collect();
        Ok(out)
    }

    pub async fn queue_item(&self, id: u64) -> Result<QueueItem, CoreError> {
        #[derive(Deserialize)]
        struct Exec {
            number: u64,
            #[serde(default)]
            url: String,
        }
        #[derive(Deserialize)]
        struct Task {
            #[serde(default)]
            url: String,
        }
        #[derive(Deserialize)]
        struct R {
            id: u64,
            #[serde(default)]
            why: Option<String>,
            #[serde(default)]
            blocked: bool,
            #[serde(default)]
            cancelled: bool,
            executable: Option<Exec>,
            task: Option<Task>,
        }
        let r: R = self
            .get_json(&format!("/queue/item/{id}/api/json"), &[("tree", TREE_QUEUE)])
            .await
            .map_err(|e| {
                e.hint_if_none(Code::NotFound, "queue items are removed a few minutes after the build starts; watch by build number (ref) instead")
            })?;
        Ok(QueueItem {
            id: r.id,
            why: r.why.unwrap_or_default(),
            blocked: r.blocked,
            cancelled: r.cancelled,
            build_number: r.executable.as_ref().map(|e| e.number),
            build_url: r.executable.map(|e| e.url).unwrap_or_default(),
            task_url: r.task.map(|t| t.url).unwrap_or_default(),
        })
    }

    /// POST /build, or /buildWithParameters with form values. Returns the queue id.
    pub async fn trigger(&self, plan: &Plan) -> Result<u64, CoreError> {
        let loc = self
            .post_form(&plan.path, &plan.params, false)
            .await
            .map_err(|e| e.hint_if_none(Code::NotFound, JOB_NOT_FOUND_HINT))?;
        loc.as_deref()
            .and_then(|l| QUEUE_ITEM.captures(l)?.get(1)?.as_str().parse().ok())
            .ok_or_else(|| {
                CoreError::upstream(
                    "Jenkins accepted the trigger but returned no queue item location",
                )
                .hint(
                    "do not re-trigger; check the job with job_get, the build may have been queued",
                )
            })
    }

    pub async fn stop(&self, job: &str, n: u64) -> Result<(), CoreError> {
        self.post_form(&format!("{}stop", run_path(job, n)), &BTreeMap::new(), true)
            .await
            .map(|_| ())
            .map_err(|e| ref_not_found(e, BuildRef::Number(n)))
    }
}

fn serde_urlencoded(form: &BTreeMap<String, String>) -> String {
    use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
    const FORM: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    let set = FORM;
    form.iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                utf8_percent_encode(k, set),
                utf8_percent_encode(v, set)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn transport(what: &str, e: &reqwest::Error) -> CoreError {
    if e.is_timeout() {
        CoreError::upstream(format!("{what}: request timed out")).retryable(true)
    } else {
        CoreError::upstream(format!("{what}: {e}"))
            .retryable(true)
            .hint("check JENKINS_URL and network/VPN connectivity")
    }
}

fn status_error(status: StatusCode, what: &str) -> CoreError {
    let msg = format!("{what}: HTTP {status}");
    match status {
        StatusCode::UNAUTHORIZED => CoreError::new(Code::Unauthorized, msg)
            .hint("JENKINS_USER / JENKINS_API_TOKEN were rejected; create a new API token in Jenkins (user > Security)"),
        StatusCode::FORBIDDEN => {
            CoreError::new(Code::Forbidden, msg).hint("the Jenkins user lacks the permission for this action")
        }
        StatusCode::NOT_FOUND => CoreError::not_found(msg),
        StatusCode::CONFLICT => CoreError::new(Code::Conflict, msg),
        s if s.is_server_error() => CoreError::upstream(msg).retryable(true),
        _ => CoreError::upstream(msg),
    }
}

fn ref_not_found(e: CoreError, r: BuildRef) -> CoreError {
    let hint = match r {
        BuildRef::Number(_) => {
            "the build does not exist (it may have been discarded) or the job path is wrong"
                .to_owned()
        }
        _ => {
            format!("the job has no {r} build yet, or the job path is wrong ({JOB_NOT_FOUND_HINT})")
        }
    };
    e.hint_if_none(Code::NotFound, &hint)
}

fn job_kind(class: &str) -> (&'static str, bool) {
    if class.ends_with(".WorkflowMultiBranchProject") {
        ("multibranch", true)
    } else if class.ends_with(".WorkflowJob") {
        ("pipeline", false)
    } else if class.ends_with("Folder") {
        ("folder", true)
    } else if class.ends_with("Project") || class.ends_with("Job") {
        ("job", false)
    } else {
        ("other", false)
    }
}

fn short_class(class: &str) -> String {
    class.rsplit(['.', '$']).next().unwrap_or(class).to_owned()
}

pub(crate) fn join_path(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.into()
    } else {
        format!("{folder}/{name}")
    }
}

pub(crate) fn build_path(job: &str, seg: &str) -> String {
    format!("{}{}/", job_url_path(job), escape(seg))
}

pub(crate) fn run_path(job: &str, n: u64) -> String {
    build_path(job, &n.to_string())
}

fn node_path(job: &str, n: u64, node: &str) -> String {
    format!("{}execution/node/{}/", run_path(job, n), escape(node))
}
