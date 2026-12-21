//! HTTP 反向代理核心：路由 → 头清洗 → 注入 → 转发 → 流式回写。

use crate::config::Config;
use crate::injection::RuleSet;
use arc_swap::ArcSwap;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use futures_util::StreamExt;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower_http::catch_panic::CatchPanicLayer;

/// 一次运行期快照：配置 + HTTP 客户端 + 编译好的注入规则。
/// 热重载时整体替换，请求处理只 `load_full()` 一次。
pub struct Runtime {
    pub cfg: Config,
    pub client: reqwest::Client,
    pub rules: RuleSet,
    strip_req: HashSet<String>,
    strip_resp: HashSet<String>,
}

pub type Shared = Arc<ArcSwap<Runtime>>;

fn lower_set(list: &[String]) -> HashSet<String> {
    list.iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

impl Runtime {
    pub fn build(cfg: Config) -> Result<Runtime, String> {
        cfg.validate()?;
        let rules = RuleSet::compile(&cfg.injections)?;

        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(cfg.network.connect_timeout_secs))
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_nodelay(true)
            // 不跟随重定向：3xx 原样交给客户端（代理语义）
            .redirect(reqwest::redirect::Policy::none())
            // 不走系统代理：本机回环到上游，避免被 HTTP_PROXY 干扰
            .no_proxy();
        if cfg.network.ipv4_only {
            builder = builder.dns_resolver(Arc::new(crate::dns::Ipv4First));
        }
        let client = builder
            .build()
            .map_err(|e| format!("构建 HTTP 客户端失败: {e}"))?;

        let strip_req = lower_set(&cfg.proxy.strip_request_headers);
        let strip_resp = lower_set(&cfg.proxy.strip_response_headers);

        Ok(Runtime {
            cfg,
            client,
            rules,
            strip_req,
            strip_resp,
        })
    }

    pub fn shared(self) -> Shared {
        Arc::new(ArcSwap::from_pointee(self))
    }
}

/// 启动监听并把每个请求交给 `handle`，直到 `token` 被取消。
pub async fn serve(shared: Shared, listener: TcpListener, token: CancellationToken) {
    let app = Router::new()
        .fallback(handle)
        .with_state(shared)
        .layer(CatchPanicLayer::new());

    let shutdown = async move { token.cancelled().await };
    if let Err(e) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
    {
        tracing::error!(error = %e, "HTTP 服务异常退出");
    }
}

fn json_error(status: StatusCode, msg: &str) -> Response {
    let body = serde_json::json!({ "error": msg }).to_string();
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response()
}

async fn handle(State(shared): State<Shared>, req: Request) -> Response {
    let rt = shared.load_full();
    let started = Instant::now();
    let method = req.method().clone();
    let uri = req.uri().clone();

    let path_query = uri
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| uri.path().to_string());
    let path_only = uri.path().to_string();

    if !matches!(method, Method::GET | Method::HEAD | Method::POST) {
        tracing::info!(method = %method, path = %path_query, status = 405, "方法不支持");
        return json_error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }

    let (mut parts, body) = req.into_parts();
    let limit = rt.cfg.network.max_body_bytes;
    let mut body_bytes = match axum::body::to_bytes(body, limit).await {
        Ok(b) => b.to_vec(),
        Err(_) => {
            tracing::warn!(path = %path_query, "请求体超过上限或读取失败");
            return json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request body too large or unreadable",
            );
        }
    };

    let applied = rt
        .rules
        .apply(method.as_str(), &path_only, &mut parts.headers, &mut body_bytes);

    let url = format!("{}{}", rt.cfg.upstream_trimmed(), path_query);
    let mut builder = rt.client.request(method.clone(), &url);
    for (name, value) in parts.headers.iter() {
        if rt.strip_req.contains(name.as_str()) {
            continue;
        }
        builder = builder.header(name, value);
    }
    if !body_bytes.is_empty() {
        builder = builder.body(body_bytes);
    }

    let head_timeout = Duration::from_secs(rt.cfg.network.response_head_timeout_secs);
    let response = match tokio::time::timeout(head_timeout, builder.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            tracing::warn!(url = %url, error = %e, "上游请求失败");
            return json_error(StatusCode::BAD_GATEWAY, &e.to_string());
        }
        Err(_) => {
            tracing::warn!(url = %url, "上游响应头超时");
            return json_error(StatusCode::BAD_GATEWAY, "upstream response timeout");
        }
    };

    let status = response.status();
    let upstream_len = response.headers().get(header::CONTENT_LENGTH).cloned();

    let mut out = Response::builder().status(status);
    for (name, value) in response.headers().iter() {
        if rt.strip_resp.contains(name.as_str()) {
            continue;
        }
        out = out.header(name, value);
    }

    let no_body = method == Method::HEAD
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::NOT_MODIFIED
        || status.is_informational();

    tracing::info!(
        method = %method,
        path = %path_query,
        status = status.as_u16(),
        dur_ms = started.elapsed().as_millis() as u64,
        rules = %applied.join(","),
        "proxied"
    );

    if no_body {
        if let Some(len) = upstream_len {
            out = out.header(header::CONTENT_LENGTH, len);
        }
        return out
            .body(Body::empty())
            .unwrap_or_else(|e| json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()));
    }

    if rt.cfg.proxy.preserve_upstream_content_length {
        if let Some(len) = upstream_len {
            out = out.header(header::CONTENT_LENGTH, len);
        }
    }

    let idle = Duration::from_secs(rt.cfg.network.stream_idle_timeout_secs.max(1));
    let upstream_stream = Box::pin(response.bytes_stream());
    let stream = futures_util::stream::unfold(upstream_stream, move |mut s| async move {
        match tokio::time::timeout(idle, s.next()).await {
            // 逐块转发：上游来一块就吐一块，SSE 不会被攒住
            Ok(Some(Ok(chunk))) => Some((Ok::<_, std::io::Error>(chunk), s)),
            Ok(Some(Err(e))) => {
                tracing::warn!(error = %e, "上游响应体中断");
                None
            }
            Ok(None) => None,
            Err(_) => {
                tracing::warn!(idle_secs = idle.as_secs(), "上游响应体空闲超时，关闭连接");
                None
            }
        }
    });

    out.body(Body::from_stream(stream))
        .unwrap_or_else(|e| json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))
}
