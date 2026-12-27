use std::io::Write;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tbt_sync_server::api::{App, MAX_BODY, MAX_PUSH_RECORDS, router};
use tbt_sync_server::db::{Db, MAX_PAGE_BYTES};
use tempfile::TempDir;
use tower::ServiceExt;

const PASSWORD: &str = "correct horse";
const SETUP_CODE: &str = "0123456789abcdef";

struct Server {
    app: Router,
    dir: TempDir,
}

impl Server {
    fn new() -> Server {
        Server::with_setup_code(Some(SETUP_CODE))
    }

    fn with_setup_code(code: Option<&str>) -> Server {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path()).unwrap();
        Server {
            app: router(App::new(db, code)),
            dir,
        }
    }

    async fn ready() -> Server {
        let s = Server::new();
        assert_eq!(s.setup(SETUP_CODE, PASSWORD).await.0, StatusCode::CREATED);
        s
    }

    async fn send(&self, req: Request<Body>) -> (StatusCode, Value) {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(format!("/api/v1/{path}"))
            .header("content-type", "application/json");
        if !token.is_empty() {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        self.send(req.body(Body::from(body.to_string())).unwrap())
            .await
    }

    async fn setup(&self, code: &str, password: &str) -> (StatusCode, Value) {
        let body = json!({"setup_code": code, "username": "me", "password": password});
        self.call("POST", "setup", "", body).await
    }

    async fn login(&self, device: Option<&str>) -> String {
        let body = json!({"username": "me", "password": PASSWORD, "device": device});
        let (status, body) = self.call("POST", "login", "", body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["token"].as_str().unwrap().to_owned()
    }

    async fn changes(&self, token: &str, query: &str) -> Value {
        let (status, body) = self
            .call("GET", &format!("changes?{query}"), token, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}

fn event(key: &str) -> Value {
    json!({
        "harness": "claude_code", "dedup_key": key, "session_ext_id": "s1",
        "ts": "2026-11-23T10:15:00.5Z", "provider": "anthropic", "model": "claude-sonnet-4-5",
        "input_tokens": 10, "output_tokens": 20, "cache_write_5m_tokens": 30,
        "cache_write_1h_tokens": 40, "cache_read_tokens": 50, "reasoning_tokens": 5,
        "reported_cost": "0.0123", "project_path": "/home/u/repo", "git_branch": "main",
        "raw": {"z": 1.10, "a": 2}
    })
}

fn grok(session: &str, key: &str, tokens: u64) -> Value {
    let mut e = event(key);
    e["harness"] = json!("grok_build");
    e["session_ext_id"] = json!(session);
    e["input_tokens"] = json!(tokens);
    for field in [
        "output_tokens",
        "cache_write_5m_tokens",
        "cache_write_1h_tokens",
        "cache_read_tokens",
    ] {
        e[field] = json!(0);
    }
    e
}

fn usage(session: &str, events: &[Value]) -> Value {
    json!({"harness": "grok_build", "session_ext_id": session, "events": events})
}

fn data(changes: &Value) -> Vec<Value> {
    let records = changes["records"].as_array().unwrap();
    records.iter().map(|r| r["data"].clone()).collect()
}

fn session(title: Option<&str>, start: &str, end: Option<&str>) -> Value {
    json!({
        "harness": "claude_code", "ext_id": "s1", "project_path": null, "title": title,
        "git_branch": null, "harness_version": null, "started_at": start, "ended_at": end,
        "parent_ext_id": null, "resumed_from_ext_id": null
    })
}

#[tokio::test]
async fn first_run_creates_one_login() {
    let s = Server::new();
    let (_, info) = s.call("GET", "info", "", Value::Null).await;
    assert_eq!(info["setup_required"], true);
    assert_eq!(info["protocol"], 2);
    let login = json!({"username": "me", "password": PASSWORD});
    let (status, body) = s.call("POST", "login", "", login).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "setup_required");

    for wrong in ["wrong", "", "0123456789abcdeF"] {
        let (status, body) = s.setup(wrong, PASSWORD).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["code"], "bad_setup_code");
    }
    assert_eq!(
        s.setup(SETUP_CODE, "short").await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(s.setup(SETUP_CODE, PASSWORD).await.0, StatusCode::CREATED);
    assert_eq!(s.setup(SETUP_CODE, PASSWORD).await.0, StatusCode::CONFLICT);

    let (_, info) = s.call("GET", "info", "", Value::Null).await;
    assert_eq!(info["setup_required"], false);
    s.login(None).await;
}

#[tokio::test]
async fn setup_needs_a_configured_code() {
    let s = Server::with_setup_code(None);
    for code in ["", " ", SETUP_CODE] {
        let (status, body) = s.setup(code, PASSWORD).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["code"], "bad_setup_code");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains("TBT_SYNC_SETUP_CODE"), "{message}");
    }
}

#[tokio::test]
async fn wrong_setup_codes_are_limited() {
    let s = Server::new();
    for _ in 0..10 {
        let (status, _) = s.setup("wrong", PASSWORD).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _) = s.setup(SETUP_CODE, PASSWORD).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn everything_but_info_needs_a_token() {
    let s = Server::ready().await;
    for (method, path) in [
        ("POST", "logout"),
        ("POST", "password"),
        ("GET", "status"),
        ("DELETE", "devices/1"),
        ("POST", "push"),
        ("GET", "changes"),
    ] {
        for token in ["", "tbts_bogus"] {
            let (status, _) = s.call(method, path, token, json!({})).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        }
    }
}

#[tokio::test]
async fn failed_logins_are_limited_and_tokens_keep_working() {
    let s = Server::ready().await;
    let token = s.login(Some("pc")).await;
    for (user, password) in [("me", "wrong password"), ("other", PASSWORD)] {
        for _ in 0..5 {
            let body = json!({"username": user, "password": password});
            let (status, body) = s.call("POST", "login", "", body).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(body["error"]["code"], "bad_credentials");
        }
    }
    let body = json!({"username": "me", "password": PASSWORD});
    let (status, _) = s.call("POST", "login", "", body).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    s.changes(&token, "").await;
}

#[tokio::test]
async fn two_devices_exchange_data_once() {
    let s = Server::ready().await;
    let a = s.login(Some("desktop")).await;
    let b = s.login(Some("laptop")).await;
    let message = json!({
        "harness": "claude_code", "session_ext_id": "s1", "key": "m1",
        "ts": "2026-11-23T10:15:00Z", "role": "assistant", "kind": "tool_use",
        "tool_name": "Bash", "preview": null, "event_dedup_key": "e1"
    });
    let batch = json!({
        "sessions": [session(Some("T"), "2026-11-23T10:00:00Z", None)],
        "events": [event("e1"), event("e2"), event("e1")],
        "messages": [message],
    });
    let (status, body) = s.call("POST", "push", &a, batch.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"sessions": 1, "events": 2, "messages": 1}));

    let pulled = s.changes(&b, "").await;
    let records = pulled["records"].as_array().unwrap();
    assert_eq!(records.len(), 4);
    assert_eq!(records[0]["kind"], "session");
    assert_eq!(records[1]["data"], event("e1"));
    assert_eq!(records[1]["device"], "desktop");
    assert_eq!(records[3]["data"], message);

    // The same data from either device changes nothing.
    for token in [&a, &b] {
        let (_, body) = s.call("POST", "push", token, batch.clone()).await;
        assert_eq!(body, json!({"sessions": 0, "events": 0, "messages": 0}));
    }
    let next = pulled["next"].as_i64().unwrap();
    let again = s.changes(&b, &format!("since={next}")).await;
    assert_eq!(again["records"], json!([]));
    assert_eq!(again["next"], next);
}

#[tokio::test]
async fn changes_are_paged_without_gaps() {
    let s = Server::ready().await;
    let token = s.login(Some("pc")).await;
    let events: Vec<Value> = (0..7).map(|i| event(&format!("e{i}"))).collect();
    s.call("POST", "push", &token, json!({"events": events}))
        .await;
    let (mut since, mut keys) = (0, Vec::new());
    loop {
        let page = s.changes(&token, &format!("since={since}&limit=3")).await;
        for r in page["records"].as_array().unwrap() {
            keys.push(r["data"]["dedup_key"].as_str().unwrap().to_owned());
        }
        since = page["next"].as_i64().unwrap();
        if page["has_more"] == false {
            break;
        }
    }
    assert_eq!(keys, ["e0", "e1", "e2", "e3", "e4", "e5", "e6"]);

    let (status, body) = s
        .call("GET", "changes?since=999", &token, Value::Null)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "cursor_ahead");
}

#[tokio::test]
async fn large_records_arrive_in_order_over_several_pages() {
    let s = Server::ready().await;
    let token = s.login(Some("pc")).await;
    let keys: Vec<String> = (0..40).map(|i| format!("e{i}")).collect();
    for part in keys.chunks(10) {
        let events: Vec<Value> = part
            .iter()
            .map(|key| {
                let mut e = event(key);
                e["raw"] = json!("x".repeat(1_000_000));
                e
            })
            .collect();
        let (status, body) = s
            .call("POST", "push", &token, json!({"events": events}))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    let (mut since, mut arrived, mut pages) = (0, Vec::new(), Vec::new());
    loop {
        let page = s.changes(&token, &format!("since={since}")).await;
        let records = page["records"].as_array().unwrap();
        for r in records {
            arrived.push(r["data"]["dedup_key"].as_str().unwrap().to_owned());
        }
        pages.push(records.len());
        since = page["next"].as_i64().unwrap();
        if page["has_more"] == false {
            break;
        }
    }
    assert_eq!(arrived, keys);
    assert_eq!(pages, [16, 16, 8]);
}

#[tokio::test]
async fn an_oversized_stored_record_is_served_alone() {
    let s = Server::ready().await;
    let token = s.login(Some("pc")).await;
    let push = async |key: &str| {
        let (status, _) = s
            .call("POST", "push", &token, json!({"events": [event(key)]}))
            .await;
        assert_eq!(status, StatusCode::OK);
    };
    push("before").await;
    let mut large = event("large");
    large["raw"] = json!("x".repeat(tbt_sync_server::db::MAX_PAGE_BYTES));
    rusqlite::Connection::open(s.dir.path().join(tbt_sync_server::db::DB_FILE))
        .unwrap()
        .execute(
            "INSERT INTO record(kind, harness, parent, key, device_id, data)
             SELECT 'event', 'claude_code', '', 'large', id, ?1 FROM device",
            [large.to_string()],
        )
        .unwrap();
    push("after").await;

    let mut since = 0;
    for (key, has_more) in [("before", true), ("large", true), ("after", false)] {
        let page = s.changes(&token, &format!("since={since}")).await;
        let records = page["records"].as_array().unwrap();
        assert_eq!(records.len(), 1, "{key}");
        assert_eq!(records[0]["data"]["dedup_key"], key);
        assert_eq!(page["has_more"], has_more, "{key}");
        since = page["next"].as_i64().unwrap();
    }
}

#[tokio::test]
async fn records_over_the_size_limit_are_refused() {
    let s = Server::ready().await;
    let token = s.login(Some("pc")).await;
    let message = json!({
        "harness": "claude_code", "session_ext_id": "s1", "key": "m1",
        "ts": "2026-11-23T10:15:00Z", "role": "assistant", "kind": null,
        "tool_name": null, "preview": null, "event_dedup_key": null
    });
    let sized = |record: &Value, field: &str, bytes: usize| {
        let mut record = record.clone();
        record[field] = json!("");
        let rest = record.to_string().len();
        record[field] = json!("x".repeat(bytes - rest));
        record
    };
    let limit = tbt_sync_server::model::MAX_RECORD_BYTES;
    let records = [
        (
            "sessions",
            "title",
            session(None, "2026-11-23T10:00:00Z", None),
        ),
        ("events", "raw", event("e1")),
        ("messages", "preview", message),
    ];
    for (list, field, record) in &records {
        let mut batch = json!({"sessions": [], "events": [event("other")], "messages": []});
        batch[*list] = json!([record, sized(record, field, limit + 1)]);
        let (status, body) = s.call("POST", "push", &token, batch).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"]["code"], "invalid");
        let text = body["error"]["message"].as_str().unwrap();
        assert!(text.starts_with(&format!("{list}[1] ")), "{text}");
    }
    assert_eq!(s.changes(&token, "").await["records"], json!([]));

    for (list, field, record) in &records {
        let batch = json!({*list: [sized(record, field, limit)]});
        let (status, body) = s.call("POST", "push", &token, batch).await;
        assert_eq!((status, &body[*list]), (StatusCode::OK, &json!(1)));
    }
}

#[tokio::test]
async fn changed_sessions_are_merged_and_sent_again() {
    let s = Server::ready().await;
    let a = s.login(Some("a")).await;
    let b = s.login(Some("b")).await;
    let first = session(
        Some("T"),
        "2026-11-23T10:00:00Z",
        Some("2026-11-23T11:00:00Z"),
    );
    s.call("POST", "push", &a, json!({"sessions": [first]}))
        .await;
    let next = s.changes(&b, "").await["next"].as_i64().unwrap();

    let second = session(None, "2026-11-23T10:30:00Z", Some("2026-11-23T12:00:00Z"));
    s.call("POST", "push", &b, json!({"sessions": [second]}))
        .await;
    let page = s.changes(&a, &format!("since={next}")).await;
    let records = page["records"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["device"], "a");
    assert_eq!(
        records[0]["data"],
        session(
            Some("T"),
            "2026-11-23T10:00:00Z",
            Some("2026-11-23T12:00:00Z")
        )
    );
    assert_eq!(
        s.changes(&a, "").await["records"].as_array().unwrap().len(),
        1
    );
}

#[tokio::test]
async fn bad_pushes_store_nothing() {
    let s = Server::ready().await;
    let device = s.login(Some("pc")).await;
    let web = s.login(None).await;

    let (status, body) = s.call("POST", "push", &web, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "device_required");

    let mut negative = event("e2");
    negative["input_tokens"] = json!(-1);
    let mut empty_key = event("e2");
    empty_key["dedup_key"] = json!("");
    for bad in [negative, empty_key, json!({"harness": "x"})] {
        let batch = json!({"events": [event("e1"), bad]});
        let (status, body) = s.call("POST", "push", &device, batch).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body["error"]["message"].is_string());
    }
    let (_, status) = s.call("GET", "status", &web, Value::Null).await;
    assert_eq!(status["events"], 0);
}

#[tokio::test]
async fn gzip_bodies_work_and_bombs_do_not() {
    let s = Server::ready().await;
    let token = s.login(Some("pc")).await;
    let gzip = |data: &[u8]| {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        enc.write_all(data).unwrap();
        Request::post("/api/v1/push")
            .header("content-type", "application/json")
            .header("content-encoding", "gzip")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(enc.finish().unwrap()))
            .unwrap()
    };
    let batch = json!({"events": [event("e1")]}).to_string();
    let (status, body) = s.send(gzip(batch.as_bytes())).await;
    assert_eq!((status, &body["events"]), (StatusCode::OK, &json!(1)));

    let (status, _) = s.send(gzip(&vec![b' '; MAX_BODY + 1])).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn revoking_and_password_change_log_devices_out() {
    let s = Server::ready().await;
    let web = s.login(None).await;
    let a = s.login(Some("a")).await;
    s.call("POST", "push", &a, json!({"events": [event("e1")]}))
        .await;

    let (_, status) = s.call("GET", "status", &web, Value::Null).await;
    let id = &status["devices"][0]["id"];
    let (code, _) = s
        .call("DELETE", &format!("devices/{id}"), &web, Value::Null)
        .await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    let (code, _) = s.call("GET", "changes", &a, Value::Null).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
    let (_, status) = s.call("GET", "status", &web, Value::Null).await;
    assert_eq!(status["devices"][0]["active"], false);
    assert_eq!(status["events"], 1);

    let a = s.login(Some("a")).await;
    let wrong = json!({"current": "nope nope", "new": "another password"});
    let (code, _) = s.call("POST", "password", &web, wrong).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
    let right = json!({"current": PASSWORD, "new": "another password"});
    let (code, _) = s.call("POST", "password", &web, right).await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    let (code, _) = s.call("GET", "status", &a, Value::Null).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
    let (code, _) = s.call("GET", "status", &web, Value::Null).await;
    assert_eq!(code, StatusCode::OK);
}

#[tokio::test]
async fn a_new_login_replaces_the_token_of_the_device() {
    let s = Server::ready().await;
    let web = s.login(None).await;
    let other = s.login(Some("b")).await;
    let old = s.login(Some("a")).await;
    let new = s.login(Some("a")).await;
    let second_web = s.login(None).await;

    let (code, body) = s.call("GET", "status", &old, Value::Null).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
    for token in [&new, &other, &web, &second_web] {
        let (code, _) = s.call("GET", "status", token, Value::Null).await;
        assert_eq!(code, StatusCode::OK);
    }
}

#[tokio::test]
async fn reset_login_keeps_data_and_works_while_running() {
    let s = Server::ready().await;
    let token = s.login(Some("pc")).await;
    s.call("POST", "push", &token, json!({"events": [event("e1")]}))
        .await;

    let mut other = Db::open(s.dir.path()).unwrap();
    other.reset_account().unwrap();

    let (status, _) = s.call("GET", "status", &token, Value::Null).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(s.setup(SETUP_CODE, PASSWORD).await.0, StatusCode::CREATED);
    let token = s.login(Some("pc")).await;
    assert_eq!(
        s.changes(&token, "").await["records"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn larger_usage_wins_in_any_order() {
    let small = usage("s", &[grok("s", "a1", 1000)]);
    let split = usage("s", &[grok("s", "a1", 1000), grok("s", "a2", 600)]);
    let whole = usage("s", &[grok("s", "b1", 1600)]);
    for order in [
        [&small, &split, &whole],
        [&small, &whole, &split],
        [&split, &small, &whole],
        [&split, &whole, &small],
        [&whole, &small, &split],
        [&whole, &split, &small],
    ] {
        let s = Server::ready().await;
        let token = s.login(Some("pc")).await;
        for u in order {
            let (status, body) = s.call("POST", "push", &token, json!({"usage": [u]})).await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        assert_eq!(
            data(&s.changes(&token, "").await),
            std::slice::from_ref(&split)
        );

        let s = Server::ready().await;
        let token = s.login(Some("pc")).await;
        s.call("POST", "push", &token, json!({"usage": order}))
            .await;
        assert_eq!(
            data(&s.changes(&token, "").await),
            std::slice::from_ref(&split)
        );
    }
}

#[tokio::test]
async fn every_billed_token_counts_for_the_usage_total() {
    for field in [
        "input_tokens",
        "output_tokens",
        "cache_write_5m_tokens",
        "cache_write_1h_tokens",
        "cache_read_tokens",
    ] {
        let s = Server::ready().await;
        let token = s.login(Some("pc")).await;
        let old = usage("s", &[grok("s", "a", 50), grok("s", "b", 50)]);
        let mut larger = grok("s", "c", 0);
        larger[field] = json!(101);
        let larger = usage("s", &[larger]);
        s.call("POST", "push", &token, json!({"usage": [old, larger]}))
            .await;
        assert_eq!(data(&s.changes(&token, "").await), [larger], "{field}");
    }

    let s = Server::ready().await;
    let token = s.login(Some("pc")).await;
    let old = usage("s", &[grok("s", "a", 100)]);
    let mut reasoning = grok("s", "b", 100);
    reasoning["reasoning_tokens"] = json!(90);
    let batch = json!({"usage": [old, usage("s", &[reasoning])]});
    s.call("POST", "push", &token, batch).await;
    assert_eq!(data(&s.changes(&token, "").await), [old]);
}

#[tokio::test]
async fn replaced_usage_is_sent_again_and_ignored_usage_is_not() {
    let s = Server::ready().await;
    let a = s.login(Some("a")).await;
    let b = s.login(Some("b")).await;
    let first = json!({"usage": [usage("s", &[grok("s", "a1", 1000)])]});
    let (_, body) = s.call("POST", "push", &a, first.clone()).await;
    assert_eq!(body, json!({"sessions": 0, "events": 1, "messages": 0}));
    let next = s.changes(&a, "").await["next"].as_i64().unwrap();

    let larger = usage("s", &[grok("s", "b1", 1000), grok("s", "b2", 600)]);
    let (_, body) = s.call("POST", "push", &b, json!({"usage": [larger]})).await;
    assert_eq!(body["events"], 2);
    let page = s.changes(&a, &format!("since={next}")).await;
    assert_eq!(data(&page), std::slice::from_ref(&larger));
    assert_eq!(page["records"][0]["kind"], "usage");
    assert_eq!(page["records"][0]["device"], "b");

    for token in [&a, &b] {
        for batch in [first.clone(), json!({"usage": [larger]})] {
            let (_, body) = s.call("POST", "push", token, batch).await;
            assert_eq!(body["events"], 0);
        }
    }
    let next = page["next"].as_i64().unwrap();
    let again = s.changes(&a, &format!("since={next}")).await;
    assert_eq!(again["records"], json!([]));
}

#[tokio::test]
async fn usage_replaces_the_old_events_of_its_session_only() {
    let s = Server::ready().await;
    let token = s.login(Some("pc")).await;
    let mut other_harness = event("other");
    other_harness["session_ext_id"] = json!("s");
    let other_session = grok("s2", "x", 5);
    let old = json!({"events": [
        grok("s", "a1", 1000), grok("s", "b1", 1600), other_harness, other_session
    ]});
    s.call("POST", "push", &token, old).await;

    let smaller = usage("s", &[grok("s", "a1", 900)]);
    let batch = json!({"events": [grok("s", "late1", 7)], "usage": [smaller]});
    let (_, body) = s.call("POST", "push", &token, batch).await;
    assert_eq!(body["events"], 1);
    let late = json!({"events": [grok("s", "a1", 1000), grok("s", "late2", 7)]});
    let (_, body) = s.call("POST", "push", &token, late).await;
    assert_eq!(body["events"], 0);

    assert_eq!(
        data(&s.changes(&token, "").await),
        [other_harness, other_session.clone(), smaller]
    );

    let new = grok("s2", "y", 5);
    let (_, body) = s
        .call("POST", "push", &token, json!({"events": [new]}))
        .await;
    assert_eq!(body["events"], 1);
}

#[tokio::test]
async fn bad_usage_stores_nothing() {
    let s = Server::ready().await;
    let token = s.login(Some("pc")).await;
    let mut other_harness = grok("s", "e", 1);
    other_harness["harness"] = json!("zed");
    let mut no_harness = usage("s", &[grok("s", "e", 1)]);
    no_harness["harness"] = json!("");
    no_harness["events"][0]["harness"] = json!("");
    let long = "x".repeat(1025);
    for bad in [
        usage("s", &[]),
        usage("s", &[grok("s", "e", 1), grok("s2", "f", 1)]),
        usage("s", &[other_harness]),
        usage("s", &[grok("s", "", 1)]),
        usage("s", &[grok("s", &long, 1)]),
        usage("", &[grok("", "e", 1)]),
        usage(&long, &[grok(&long, "e", 1)]),
        no_harness,
    ] {
        let batch =
            json!({"events": [event("e1")], "usage": [usage("ok", &[grok("ok", "e", 1)]), bad]});
        let (status, body) = s.call("POST", "push", &token, batch).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"]["code"], "invalid", "{body}");
    }
    assert_eq!(s.changes(&token, "").await["records"], json!([]));
}

#[tokio::test]
async fn a_usage_record_counts_as_one_record() {
    let s = Server::ready().await;
    let token = s.login(Some("pc")).await;
    let many: Vec<Value> = (0..=MAX_PUSH_RECORDS)
        .map(|i| grok("s", &format!("e{i}"), 1))
        .collect();
    let batch = json!({"usage": [usage("s", &many)]});
    let (status, body) = s.call("POST", "push", &token, batch).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["events"], many.len());

    let records: Vec<Value> = (0..=MAX_PUSH_RECORDS)
        .map(|_| usage("s", &many[..1]))
        .collect();
    let (status, body) = s
        .call("POST", "push", &token, json!({"usage": records}))
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["error"]["code"], "too_many_records");
}

#[tokio::test]
async fn pages_end_at_the_size_limit() {
    let s = Server::ready().await;
    let token = s.login(Some("pc")).await;
    for id in ["s1", "s2", "s3"] {
        let mut e = grok(id, "e", 1);
        e["raw"] = json!("x".repeat(MAX_PAGE_BYTES * 2 / 5));
        let batch = json!({"usage": [usage(id, &[e])]});
        let (status, _) = s.call("POST", "push", &token, batch).await;
        assert_eq!(status, StatusCode::OK);
    }
    let mut without_nulls = grok("s4", "e", 1);
    for field in ["reported_cost", "project_path", "git_branch", "raw"] {
        without_nulls.as_object_mut().unwrap().remove(field);
    }
    let batch = json!({"usage": [usage("s4", &vec![without_nulls; 58_000])]});
    let (status, body) = s.call("POST", "push", &token, batch).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    s.call("POST", "push", &token, json!({"events": [event("last")]}))
        .await;

    let (mut since, mut pages) = (0, Vec::new());
    loop {
        let page = s.changes(&token, &format!("since={since}")).await;
        let sizes: Vec<usize> = data(&page).iter().map(|d| d.to_string().len()).collect();
        if let [size] = sizes[..]
            && pages.len() == 2
        {
            assert!(size > MAX_PAGE_BYTES);
        }
        pages.push(sizes.len());
        since = page["next"].as_i64().unwrap();
        if page["has_more"] == false {
            break;
        }
    }
    assert_eq!(pages, [2, 1, 1, 1]);
}

#[tokio::test]
async fn status_counts_the_events_of_usage_records() {
    let s = Server::ready().await;
    let a = s.login(Some("a")).await;
    let b = s.login(Some("b")).await;
    let two = usage("s", &[grok("s", "a1", 1), grok("s", "a2", 1)]);
    let batch = json!({"events": [event("e1")], "usage": [two]});
    s.call("POST", "push", &a, batch).await;
    let counts = async || {
        let (_, status) = s.call("GET", "status", &a, Value::Null).await;
        let device = |i: usize| status["devices"][i]["events"].as_i64().unwrap();
        (status["events"].as_i64().unwrap(), device(0), device(1))
    };
    assert_eq!(counts().await, (3, 3, 0));

    let larger = usage("s", &[grok("s", "b1", 9)]);
    s.call("POST", "push", &b, json!({"usage": [larger]})).await;
    assert_eq!(counts().await, (2, 1, 1));
}
