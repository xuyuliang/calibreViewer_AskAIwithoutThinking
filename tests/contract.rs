//! 行为契约 C1–C10 的自动化验证（对照 legacy-python/ai_proxy.py）。
//!
//! 进程内起一个 axum mock 上游（随机端口），再起真实的代理，全部走网络往返。

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use ds_proxy_rs::config::Config;
use ds_proxy_rs::proxy;
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// mock 上游
// ---------------------------------------------------------------------------

async fn mock_handler(req: Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let pq = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_default();
    let mut headers = Map::new();
    for (k, v) in req.headers().iter() {
        headers.insert(
            k.to_string(),
            Value::String(String::from_utf8_lossy(v.as_bytes()).into_owned()),
        );
    }
    let body = axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap_or_default();

    match path.as_str() {
        "/stream" => {
            // 每 150ms 推一块，验证代理不攒缓冲
            let stream = futures_util::stream::unfold(0usize, |i| async move {
                if i >= 3 {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
                let chunk = format!("data: chunk{i}\n\n");
                Some((
                    Ok::<_, std::io::Error>(axum::body::Bytes::from(chunk)),
                    i + 1,
                ))
            });
            Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(stream))
                .unwrap()
        }
        "/nolen" => {
            // 无 content-length 的普通响应 -> 代理应以 chunked 回给客户端
            let stream = futures_util::stream::iter(vec![
                Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"hello ")),
                Ok(axum::body::Bytes::from_static(b"world")),
            ]);
            Response::builder()
                .header(header::CONTENT_TYPE, "text/plain")
                .body(Body::from_stream(stream))
                .unwrap()
        }
        "/204" => StatusCode::NO_CONTENT.into_response(),
        "/304" => StatusCode::NOT_MODIFIED.into_response(),
        "/401" => (
            StatusCode::UNAUTHORIZED,
            [(header::CONTENT_TYPE, "text/plain")],
            "denied-by-upstream",
        )
            .into_response(),
        "/503" => (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"error":"upstream overloaded"}"#,
        )
            .into_response(),
        _ => Json(json!({
            "method": method.as_str(),
            "path": pq,
            "headers": headers,
            "body": String::from_utf8_lossy(&body),
        }))
        .into_response(),
    }
}

async fn spawn_mock() -> SocketAddr {
    let app = Router::new().fallback(mock_handler);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

// ---------------------------------------------------------------------------
// 被测代理
// ---------------------------------------------------------------------------

struct RunningProxy {
    addr: SocketAddr,
    token: CancellationToken,
}

impl Drop for RunningProxy {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

fn cfg_for(upstream: String) -> Config {
    let mut cfg = Config::default();
    cfg.upstream = upstream;
    cfg
}

async fn spawn_proxy(cfg: Config) -> RunningProxy {
    let runtime = proxy::Runtime::build(cfg).expect("build runtime");
    let shared = runtime.shared();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = CancellationToken::new();
    let tok = token.clone();
    tokio::spawn(async move { proxy::serve(shared, listener, tok).await });
    RunningProxy { addr, token }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

async fn json_body(resp: reqwest::Response) -> Value {
    let text = resp.text().await.unwrap();
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("响应不是 JSON: {e}\n{text}"))
}

// ---------------------------------------------------------------------------
// C1–C4：转发 URL / 注入边界 / 头清洗
// ---------------------------------------------------------------------------

#[tokio::test]
async fn c1_c2_c3_c4_inject_and_forward() {
    let mock = spawn_mock().await;
    let proxy = spawn_proxy(cfg_for(format!("http://{mock}/"))).await; // 末尾 / 应被剥掉
    let c = client();

    // 带 query、中文 body、自定义头
    let resp = c
        .post(format!("http://{}/v1/chat/completions?x=1&y=2", proxy.addr))
        .header("connection", "keep-alive")
        .header("x-custom", "keep-me")
        .header("content-type", "application/json")
        .body(r#"{"model":"m","messages":[{"role":"user","content":"中文内容"}]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let v = json_body(resp).await;

    // C1：query 原样拼接
    assert_eq!(v["path"], "/v1/chat/completions?x=1&y=2");

    // C4：hop-by-hop 头被剔除；host / content-length 被剥离后由 HTTP 客户端按上游重算
    let h = &v["headers"];
    assert!(h.get("connection").is_none(), "connection 应被剔除: {h}");
    assert_eq!(h["host"], format!("{mock}"), "host 应重算为上游地址: {h}");
    assert_eq!(h["x-custom"], "keep-me");

    // C2 + C3：thinking 注入生效、中文不被转义、原字段保留
    let body_text = v["body"].as_str().unwrap();
    assert!(body_text.contains("中文内容"), "中文不应被 \\u 转义: {body_text}");
    // content-length 必须按注入后的 body 重算，而不是透传客户端的旧值
    let cl: usize = h["content-length"].as_str().unwrap().parse().unwrap();
    assert_eq!(cl, body_text.len(), "content-length 应等于注入后 body 的字节数");
    let body: Value = serde_json::from_str(body_text).unwrap();
    assert_eq!(body["thinking"], json!({"type": "disabled"}));
    assert_eq!(body["model"], "m");
    assert_eq!(body["messages"][0]["content"], "中文内容");
}

#[tokio::test]
async fn c2_injection_boundaries() {
    let mock = spawn_mock().await;
    let proxy = spawn_proxy(cfg_for(format!("http://{mock}"))).await;
    let c = client();

    // 非 /chat/completions：不注入
    let v = json_body(
        c.post(format!("http://{}/v1/completions", proxy.addr))
            .body(r#"{"prompt":"x"}"#)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let body: Value = serde_json::from_str(v["body"].as_str().unwrap()).unwrap();
    assert!(body.get("thinking").is_none());
    assert_eq!(body["prompt"], "x");

    // 空 body：不注入，也不报错
    let v = json_body(
        c.post(format!("http://{}/v1/chat/completions", proxy.addr))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(v["body"], "");

    // 无尾斜杠的 /chat/completions 也要命中
    let v = json_body(
        c.post(format!("http://{}/chat/completions", proxy.addr))
            .body(r#"{"a":1}"#)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let body: Value = serde_json::from_str(v["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["thinking"], json!({"type": "disabled"}));

    // C3：非法 JSON 原样透传
    let raw = "{not json at all";
    let v = json_body(
        c.post(format!("http://{}/v1/chat/completions", proxy.addr))
            .body(raw)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(v["body"], raw);

    // C3：非 object（数组）原样透传
    let raw = r#"[1,2,3]"#;
    let v = json_body(
        c.post(format!("http://{}/v1/chat/completions", proxy.addr))
            .body(raw)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(v["body"], raw);
}

// ---------------------------------------------------------------------------
// C5–C6：响应分块与无 body 场景
// ---------------------------------------------------------------------------

#[tokio::test]
async fn c5_stream_without_content_length_is_chunked() {
    let mock = spawn_mock().await;
    let proxy = spawn_proxy(cfg_for(format!("http://{mock}"))).await;
    let c = client();

    let resp = c
        .get(format!("http://{}/nolen", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers().get("content-length").is_none(),
        "无长度的上游响应不应带 content-length"
    );
    let text = resp.text().await.unwrap();
    assert_eq!(text, "hello world");
}

#[tokio::test]
async fn c5_response_content_length_preserved() {
    let mock = spawn_mock().await;
    let proxy = spawn_proxy(cfg_for(format!("http://{mock}"))).await;
    let c = client();

    let resp = c
        .get(format!("http://{}/echo", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let cl: usize = resp
        .headers()
        .get("content-length")
        .expect("上游 content-length 应被保留")
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(cl > 0);
    assert!(resp.headers().get("transfer-encoding").is_none());
    let text = resp.text().await.unwrap();
    assert_eq!(text.len(), cl, "content-length 必须与实际字节数一致");
}

#[tokio::test]
async fn c6_no_body_scenarios() {
    let mock = spawn_mock().await;
    let proxy = spawn_proxy(cfg_for(format!("http://{mock}"))).await;
    let c = client();

    // HEAD：有 content-length，无 body
    let resp = c
        .head(format!("http://{}/echo", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().get("content-length").is_some());
    assert!(resp.bytes().await.unwrap().is_empty());

    // 204
    let resp = c
        .get(format!("http://{}/204", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    assert!(resp.bytes().await.unwrap().is_empty());

    // 304
    let resp = c
        .get(format!("http://{}/304", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 304);
    assert!(resp.bytes().await.unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// C7：SSE 逐块转发 + 客户端断开不污染其他请求
// ---------------------------------------------------------------------------

#[tokio::test]
async fn c7_sse_streams_incrementally() {
    let mock = spawn_mock().await;
    let proxy = spawn_proxy(cfg_for(format!("http://{mock}"))).await;
    let c = client();

    let resp = c
        .get(format!("http://{}/stream", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().get("content-length").is_none());

    let mut stream = resp.bytes_stream();
    let mut chunks = 0usize;
    let mut all = String::new();
    while let Some(item) = stream.next().await {
        let bytes = item.expect("读取流失败");
        chunks += 1;
        all.push_str(&String::from_utf8_lossy(&bytes));
    }
    assert!(chunks >= 2, "SSE 应分多块到达，实际 {chunks} 块");
    assert_eq!(all, "data: chunk0\n\ndata: chunk1\n\ndata: chunk2\n\n");
}

#[tokio::test]
async fn c7_client_disconnect_does_not_break_proxy() {
    let mock = spawn_mock().await;
    let proxy = spawn_proxy(cfg_for(format!("http://{mock}"))).await;
    let c = client();

    // 开始读流后立刻断开
    {
        let resp = c
            .get(format!("http://{}/stream", proxy.addr))
            .send()
            .await
            .unwrap();
        let mut stream = resp.bytes_stream();
        let _ = stream.next().await;
        drop(stream); // 客户端提前断开
    }
    tokio::time::sleep(Duration::from_millis(200)).await;

    // 代理仍然正常服务
    let resp = c
        .get(format!("http://{}/still-alive", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let v = json_body(resp).await;
    assert_eq!(v["path"], "/still-alive");
}

// ---------------------------------------------------------------------------
// C8–C9：错误透传与不支持的方法
// ---------------------------------------------------------------------------

#[tokio::test]
async fn c8_upstream_http_errors_pass_through() {
    let mock = spawn_mock().await;
    let proxy = spawn_proxy(cfg_for(format!("http://{mock}"))).await;
    let c = client();

    let resp = c
        .get(format!("http://{}/401", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "text/plain"
    );
    assert_eq!(resp.text().await.unwrap(), "denied-by-upstream");

    let resp = c
        .get(format!("http://{}/503", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
    let v = json_body(resp).await;
    assert_eq!(v["error"], "upstream overloaded");
}

#[tokio::test]
async fn c8_connect_failure_returns_502_json() {
    // 127.0.0.1:1 基本必然拒绝连接
    let proxy = spawn_proxy(cfg_for("http://127.0.0.1:1".to_string())).await;
    let c = client();

    let resp = c
        .get(format!("http://{}/v1/models", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 502);
    assert_eq!(resp.headers().get("content-type").unwrap(), "application/json");
    let v = json_body(resp).await;
    assert!(v["error"].is_string(), "应返回 {{\"error\": \"...\"}}: {v}");
}

#[tokio::test]
async fn c9_unsupported_methods_return_405() {
    let mock = spawn_mock().await;
    let proxy = spawn_proxy(cfg_for(format!("http://{mock}"))).await;
    let c = client();

    for method in [reqwest::Method::PUT, reqwest::Method::DELETE, reqwest::Method::PATCH] {
        let resp = c
            .request(method.clone(), format!("http://{}/v1/chat/completions", proxy.addr))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 405, "{method} 应返回 405");
        let v = json_body(resp).await;
        assert!(v["error"].is_string());
    }

    // GET 与 HEAD 仍可用
    let resp = c
        .get(format!("http://{}/v1/models", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

// ---------------------------------------------------------------------------
// 头注入规则 / 额外行为
// ---------------------------------------------------------------------------

#[tokio::test]
async fn header_injection_rule_works() {
    use ds_proxy_rs::config::HeaderOps;
    use std::collections::BTreeMap;

    let mock = spawn_mock().await;
    let mut cfg = cfg_for(format!("http://{mock}"));
    cfg.injections[0].headers = Some(HeaderOps {
        set: BTreeMap::from([("authorization".to_string(), "Bearer sk-injected".to_string())]),
        remove: vec!["x-drop-me".to_string()],
    });
    let proxy = spawn_proxy(cfg).await;
    let c = client();

    let v = json_body(
        c.post(format!("http://{}/v1/chat/completions", proxy.addr))
            .header("authorization", "Bearer client-key")
            .header("x-drop-me", "1")
            .body(r#"{"a":1}"#)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(v["headers"]["authorization"], "Bearer sk-injected");
    assert!(v["headers"].get("x-drop-me").is_none());
}

#[tokio::test]
async fn forwarded_host_is_upstream_not_proxy() {
    let mock = spawn_mock().await;
    let proxy = spawn_proxy(cfg_for(format!("http://{mock}"))).await;
    let c = client();

    let v = json_body(
        c.get(format!("http://{}/anything", proxy.addr))
            .send()
            .await
            .unwrap(),
    )
    .await;
    // 代理不转发客户端原来的 host（127.0.0.1:proxy_port），由 HTTP 客户端按上游 URL 重算
    assert_eq!(v["headers"]["host"], format!("{mock}"));
}
