//! HTTP-level tests against a mock Jenkins.

use std::time::Duration;

use jenkins_core::{Code, Config, Core, WatchOpts, model::*};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, header_exists, method, path},
};

// base64("bot:tok")
const AUTH: &str = "Basic Ym90OnRvaw==";

fn core(server: &MockServer, extra: &[(&str, &str)]) -> Core {
    let uri = server.uri();
    let mut env = vec![
        ("JENKINS_URL", uri.as_str()),
        ("JENKINS_USER", "bot"),
        ("JENKINS_API_TOKEN", "tok"),
        ("JENKINS_TIER", "danger"),
    ];
    env.extend_from_slice(extra);
    let cfg = Config::from_lookup(|k| {
        env.iter()
            .rev()
            .find(|(key, _)| *key == k)
            .map(|(_, v)| v.to_string())
    })
    .unwrap();
    Core::new(cfg).unwrap()
}

fn input<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

#[tokio::test]
async fn whoami_sends_basic_auth() {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/me/api/json"))
        .and(header("authorization", AUTH))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": "bot", "fullName": "CI Bot"})),
        )
        .expect(1)
        .mount(&s)
        .await;
    let w = core(&s, &[]).whoami().await.unwrap();
    assert_eq!(w.id, "bot");
    assert_eq!(w.full_name, "CI Bot");
}

#[tokio::test]
async fn trigger_retries_once_with_crumb() {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/job/app/api/json"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"name": "app", "buildable": true})),
        )
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/crumbIssuer/api/json"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "JSESSIONID=abc; Path=/")
                .set_body_json(json!({"crumbRequestField": "Jenkins-Crumb", "crumb": "c1"})),
        )
        .expect(1)
        .mount(&s)
        .await;
    // Registered first, so it only answers requests that carry the crumb.
    Mock::given(method("POST"))
        .and(path("/job/app/build"))
        .and(header("jenkins-crumb", "c1"))
        .and(header("cookie", "JSESSIONID=abc"))
        .respond_with(
            ResponseTemplate::new(201)
                .insert_header("location", format!("{}/queue/item/42/", s.uri())),
        )
        .expect(1)
        .mount(&s)
        .await;
    Mock::given(method("POST"))
        .and(path("/job/app/build"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&s)
        .await;

    let out = core(&s, &[])
        .build_trigger(&input(json!({"job": "app"})))
        .await
        .unwrap();
    assert_eq!(out.queue_id, Some(42));
    let next = out.next.expect("next step");
    assert_eq!(next.tool, "build_watch");
    assert_eq!(next.args["queue_id"], 42);
}

#[tokio::test]
async fn guard_denies_without_any_request() {
    let s = MockServer::start().await;
    let c = core(&s, &[("JENKINS_ALLOWED_JOBS", "team-a/**,!team-a/prod/**")]);
    for job in ["team-b/app", "team-a/prod/deploy"] {
        let e = c.job_get(&input(json!({"job": job}))).await.unwrap_err();
        assert!(e.is(Code::PolicyDenied), "{job}: {e}");
    }
    let e = c
        .build_trigger(&input(json!({"job": "team-b/app"})))
        .await
        .unwrap_err();
    assert!(e.is(Code::PolicyDenied));
    assert!(s.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn read_tier_hides_writes_without_any_request() {
    let s = MockServer::start().await;
    let c = core(&s, &[("JENKINS_TIER", "read")]);
    let e = c
        .build_trigger(&input(json!({"job": "app"})))
        .await
        .unwrap_err();
    assert!(e.is(Code::PolicyDenied), "{e}");
    assert!(s.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn missing_job_maps_to_not_found_with_hint() {
    let s = MockServer::start().await;
    let e = core(&s, &[])
        .job_get(&input(json!({"job": "nope"})))
        .await
        .unwrap_err();
    assert!(e.is(Code::NotFound), "{e}");
    assert!(e.hint.is_some());
}

#[tokio::test]
async fn unauthorized_is_reported() {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&s)
        .await;
    let e = core(&s, &[]).whoami().await.unwrap_err();
    assert!(e.is(Code::Unauthorized), "{e}");
    // The token never ends up in an error.
    assert!(!serde_json::to_string(&e).unwrap().contains("tok\""));
}

#[tokio::test]
async fn watch_returns_when_a_stage_fails_while_running() {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/job/app/7/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 7, "result": null, "building": true, "url": format!("{}/job/app/7/", s.uri())
        })))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/app/7/stages/tree"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": {"stages": [
                {"id": "6", "name": "Build", "state": "success"},
                {"id": "12", "name": "Test", "state": "failure", "startTimeMillis": 1},
                {"id": "20", "name": "Deploy", "state": "running", "startTimeMillis": 2}
            ]}})),
        )
        .mount(&s)
        .await;

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let opts = WatchOpts {
        max: Duration::from_secs(20),
        poll: Duration::from_millis(50),
        fail_fast: true,
    };
    let out = core(&s, &[])
        .build_watch(
            &input(json!({"job": "app", "ref": 7})),
            opts,
            &CancellationToken::new(),
            tx,
        )
        .await
        .unwrap();
    assert_eq!(out.status, WatchStatus::FailedStageWhileRunning);
    assert!(out.building);
    assert_eq!(out.number, Some(7));
    assert!(out.diagnosis.is_some());
    assert!(rx.recv().await.unwrap().contains("#7"));
}

#[tokio::test]
async fn watch_rejects_a_queue_item_of_another_job() {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/queue/item/9/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 9, "task": {"url": format!("{}/job/secret/", s.uri())}
        })))
        .mount(&s)
        .await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let opts = WatchOpts {
        max: Duration::from_secs(5),
        poll: Duration::from_millis(50),
        fail_fast: true,
    };
    let e = core(&s, &[])
        .build_watch(
            &input(json!({"job": "app", "queue_id": 9})),
            opts,
            &CancellationToken::new(),
            tx,
        )
        .await
        .unwrap_err();
    assert!(e.is(Code::PolicyDenied), "{e}");
}

#[tokio::test]
async fn watch_stops_on_cancel() {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/queue/item/5/api/json"))
        .and(header_exists("authorization"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id": 5, "why": "Waiting for next available executor"})),
        )
        .mount(&s)
        .await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ct = CancellationToken::new();
    let cancel = ct.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.cancel();
    });
    let opts = WatchOpts {
        max: Duration::from_secs(30),
        poll: Duration::from_millis(50),
        fail_fast: true,
    };
    let e = core(&s, &[])
        .build_watch(&input(json!({"job": "app", "queue_id": 5})), opts, &ct, tx)
        .await
        .unwrap_err();
    assert!(e.is(Code::Cancelled), "{e}");
}
