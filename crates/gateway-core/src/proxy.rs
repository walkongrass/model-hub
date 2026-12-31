use crate::config::{endpoint_url, Channel, Protocol, TimeWindow};
use crate::protocol::{
    convert_request, convert_response, detect_client_protocol, extract_usage, merge_usage,
    ClientProtocol, SseTranslator, Usage,
};
use crate::stats;
use crate::store::{Store, UsageRecord};
use crate::time_window::select_available;
use crate::upstream::{apply_auth, build_client, fetch_models, test_channel};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware::{from_fn, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use bytes::Bytes;
use chrono::Local;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct GatewayOptions {
    pub bind: String,
    pub data_dir: PathBuf,
    pub admin_token: Option<String>,
}

#[derive(Clone)]
pub struct GatewayState {
    pub store: Arc<Store>,
    pub admin_token: String,
    pub client: reqwest::Client,
}

impl GatewayState {
    pub fn new(opts: &GatewayOptions) -> anyhow::Result<Self> {
        let store = Arc::new(Store::open(&opts.data_dir.join("gateway.db"))?);
        let admin_token = match &opts.admin_token {
            Some(t) => store.ensure_setting("admin_token", t)?,
            None => store.admin_token()?,
        };
        let client = build_client(600)?;
        Ok(Self {
            store,
            admin_token,
            client,
        })
    }
}

pub fn build_router(state: GatewayState) -> Router {
    Router::new()
        // 对外统一入口
        .route("/v1/messages", post(proxy_handler))
        .route("/v1/chat/completions", post(proxy_handler))
        .route("/v1/completions", post(proxy_handler))
        .route("/v1/models", get(virtual_models_handler))
        // 兼容未带 /v1 前缀的客户端（接口地址直接填 http://127.0.0.1:13456 的情况）
        .route("/messages", post(proxy_handler))
        .route("/chat/completions", post(proxy_handler))
        .route("/completions", post(proxy_handler))
        .route("/models", get(virtual_models_handler))
        // 管理接口
        .route("/api/status", get(status_handler))
        .route(
            "/api/channels",
            get(list_channels_handler).post(save_channel_handler),
        )
        .route("/api/channels/status", get(channels_status_handler))
        .route("/api/channels/test", post(test_channel_handler))
        .route("/api/channels/models/probe", post(probe_models_handler))
        .route(
            "/api/channels/{id}",
            put(update_channel_handler).delete(delete_channel_handler),
        )
        .route("/api/channels/{id}/models", get(channel_models_handler))
        .route("/api/keys", get(list_keys_handler).post(create_key_handler))
        .route(
            "/api/keys/{id}",
            put(reveal_key_handler).delete(delete_key_handler),
        )
        .route("/api/stats/summary", get(stats_summary_handler))
        .route("/api/stats/by-channel", get(stats_by_channel_handler))
        .route("/api/stats/by-day", get(stats_by_day_handler))
        .route("/api/stats/by-time", get(stats_by_time_handler))
        .route("/api/stats/logs", get(stats_logs_handler))
        .route("/api/stats/logs/{id}", get(stats_log_detail_handler))
        .route(
            "/api/settings",
            get(get_settings_handler).put(put_settings_handler),
        )
        .route("/api/logs/cleanup", post(cleanup_logs_handler))
        .with_state(state)
        .layer(from_fn(cors_middleware))
}

/// Tauri WebView / 浏览器本地管理页与网关是跨源请求，必须响应 CORS 与 OPTIONS 预检。
async fn cors_middleware(req: Request<Body>, next: Next) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let allow_origin = if is_allowed_origin(&origin) {
        Some(origin)
    } else {
        None
    };

    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_cors(&mut resp, allow_origin.as_deref());
        return resp;
    }
    let mut resp = next.run(req).await;
    apply_cors(&mut resp, allow_origin.as_deref());
    resp
}

fn is_allowed_origin(origin: &str) -> bool {
    origin == "null"
        || origin.starts_with("tauri://")
        || origin.starts_with("http://tauri.localhost")
        || origin.starts_with("https://tauri.localhost")
        || origin.starts_with("http://127.0.0.1:")
        || origin.starts_with("https://127.0.0.1:")
        || origin.starts_with("http://localhost:")
        || origin.starts_with("https://localhost:")
}

fn apply_cors(resp: &mut Response, origin: Option<&str>) {
    let h = resp.headers_mut();
    if let Some(o) = origin {
        if let Ok(v) = HeaderValue::from_str(o) {
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
        }
    }
    h.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, DELETE, OPTIONS"),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "authorization, content-type, x-admin-token, x-api-key, anthropic-version, accept",
        ),
    );
    h.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("86400"),
    );
    h.insert(header::VARY, HeaderValue::from_static("Origin"));
}

fn err_response(status: StatusCode, message: impl Into<String>) -> Response {
    let msg = message.into();
    (
        status,
        Json(json!({
            "type": "error",
            "error": {"type": "api_error", "message": msg}
        })),
    )
        .into_response()
}

fn header_token(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().trim_start_matches("Bearer ").trim().to_string())
        .filter(|s| !s.is_empty())
}

fn client_key(headers: &HeaderMap) -> Option<String> {
    header_token(headers, "x-api-key").or_else(|| header_token(headers, "authorization"))
}

fn check_admin(state: &GatewayState, headers: &HeaderMap) -> Result<(), Response> {
    let token =
        header_token(headers, "authorization").or_else(|| header_token(headers, "x-admin-token"));
    match token {
        Some(t) if t == state.admin_token => Ok(()),
        _ => Err(err_response(
            StatusCode::UNAUTHORIZED,
            "invalid admin token",
        )),
    }
}

// -------------------- 明细保留与自动清理 --------------------

/// 每小时检查一次；到点清理早于保留天数的请求明细（保留天数可在界面调整，1~3650 天）。
pub fn spawn_log_cleanup(state: &GatewayState) {
    let store = state.store.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            ticker.tick().await;
            match store.log_retention_days() {
                Ok(days) => match store.cleanup_old_logs(days) {
                    Ok(n) if n > 0 => {
                        tracing::info!("log cleanup: removed {} rows older than {} days", n, days)
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("log cleanup failed: {}", e),
                },
                Err(e) => tracing::warn!("read log retention failed: {}", e),
            }
        }
    });
}

// -------------------- 请求/响应体记录 --------------------

/// 单条明细保存的最大字符数，超出截断，避免明细表无限膨胀
const MAX_BODY_CHARS: usize = 20_000;

fn clip_body(s: &str) -> String {
    if s.chars().count() <= MAX_BODY_CHARS {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(MAX_BODY_CHARS).collect();
        out.push_str("\n…（已截断）");
        out
    }
}

fn json_text(v: &Value) -> String {
    clip_body(&serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()))
}

fn text_body(s: &str) -> String {
    clip_body(s)
}

// -------------------- 代理转发 --------------------

async fn proxy_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    axum::extract::OriginalUri(uri): axum::extract::OriginalUri,
    Json(body): Json<Value>,
) -> Response {
    let started = std::time::Instant::now();
    let Some(client_proto) = detect_client_protocol(uri.path()) else {
        return err_response(StatusCode::NOT_FOUND, "unknown endpoint");
    };

    let Some(raw_key) = client_key(&headers) else {
        return err_response(StatusCode::UNAUTHORIZED, "missing local API key");
    };
    if raw_key == state.admin_token {
        return err_response(
            StatusCode::UNAUTHORIZED,
            "admin token cannot be used for model calls",
        );
    }
    let key_info = match state.store.verify_key(&raw_key) {
        Ok(Some(k)) => k,
        Ok(None) => return err_response(StatusCode::UNAUTHORIZED, "invalid local API key"),
        Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };

    let virtual_model = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if virtual_model.is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "missing model in request body");
    }
    let channels = match state.store.list_channels() {
        Ok(c) => c,
        Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let now = Local::now();
    let available = select_available(&channels, &virtual_model, &now);
    if available.is_empty() {
        let _ = state.store.log_usage(&UsageRecord {
            kind: "request".into(),
            local_key_id: Some(key_info.id.clone()),
            local_key_name: Some(key_info.name.clone()),
            virtual_model: virtual_model.clone(),
            channel_id: None,
            channel_name: None,
            upstream_model: None,
            protocol: None,
            in_tokens: 0,
            out_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            latency_ms: elapsed_ms(&started),
            status: 429,
            error: Some("no channel available in current time window".into()),
            request_body: Some(json_text(&body)),
            response_body: Some(text_body(&format!(
                "no available channel for '{}' in current time window or no channel configured",
                virtual_model
            ))),
        });
        return err_response(
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "no available channel for '{}' in current time window or no channel configured",
                virtual_model
            ),
        );
    }

    let stream = body
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let request_body_text = json_text(&body);
    // 候选通道按优先级升序依次尝试：某个上游网络错误 / 非 2xx / 返回非法 JSON 时自动回退到下一条
    let candidates: Vec<Channel> = available.into_iter().cloned().collect();
    let mut last_err: Option<String> = None;

    for ch in &candidates {
        let mut upstream_body =
            convert_request(&body, client_proto, ch.protocol, &ch.upstream_model);
        // 通道勾选「关闭思考」时，Anthropic 上游强制 thinking: disabled，显著缩短首字延迟
        if ch.protocol == Protocol::Anthropic && ch.disable_thinking {
            crate::protocol::force_disable_thinking(&mut upstream_body);
        }
        // 第三方（非官方）Anthropic 兼容上游不认别家签名的 thinking 块，转发前剥离避免 400
        if ch.protocol == Protocol::Anthropic && !is_official_anthropic(&ch.base_url) {
            let n = crate::protocol::strip_thinking_blocks(&mut upstream_body);
            if n > 0 {
                tracing::debug!("stripped {} thinking block(s) for channel {}", n, ch.id);
            }
        }
        let url = endpoint_url(
            ch.protocol,
            &ch.base_url,
            match ch.protocol {
                Protocol::OpenAi => "/chat/completions",
                Protocol::Anthropic => "/messages",
            },
        );
        let req = apply_auth(state.client.post(&url), ch).json(&upstream_body);

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                let status = e.status().unwrap_or(StatusCode::BAD_GATEWAY).as_u16();
                let msg = format!("{}: {}", url, e);
                let _ = state.store.log_usage(&UsageRecord {
                    kind: "request".into(),
                    local_key_id: Some(key_info.id.clone()),
                    local_key_name: Some(key_info.name.clone()),
                    virtual_model: virtual_model.clone(),
                    channel_id: Some(ch.id.clone()),
                    channel_name: Some(ch.name.clone()),
                    upstream_model: Some(ch.upstream_model.clone()),
                    protocol: Some(ch.protocol.as_str().into()),
                    in_tokens: 0,
                    out_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    latency_ms: elapsed_ms(&started),
                    status: status as i32,
                    error: Some(msg.clone()),
                    request_body: Some(request_body_text.clone()),
                    response_body: Some(text_body(&msg)),
                });
                last_err = Some(msg);
                continue;
            }
        };

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let mut err = format!("upstream HTTP {}: ", status);
            err.push_str(&text.chars().take(800).collect::<String>());
            let _ = state.store.log_usage(&UsageRecord {
                kind: "request".into(),
                local_key_id: Some(key_info.id.clone()),
                local_key_name: Some(key_info.name.clone()),
                virtual_model: virtual_model.clone(),
                channel_id: Some(ch.id.clone()),
                channel_name: Some(ch.name.clone()),
                upstream_model: Some(ch.upstream_model.clone()),
                protocol: Some(ch.protocol.as_str().into()),
                in_tokens: 0,
                out_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                latency_ms: elapsed_ms(&started),
                status: status.as_u16() as i32,
                error: Some(err.clone()),
                request_body: Some(request_body_text.clone()),
                response_body: Some(text_body(&text)),
            });
            last_err = Some(err);
            continue;
        }

        if stream {
            let should_translate_stream = client_proto != client_protocol_of(ch.protocol);
            return stream_response(
                state,
                ch,
                resp,
                client_proto,
                &virtual_model,
                &key_info,
                started,
                should_translate_stream,
                request_body_text,
            );
        }

        let resp_body: Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("invalid upstream JSON: {}", e);
                let _ = state.store.log_usage(&UsageRecord {
                    kind: "request".into(),
                    local_key_id: Some(key_info.id.clone()),
                    local_key_name: Some(key_info.name.clone()),
                    virtual_model: virtual_model.clone(),
                    channel_id: Some(ch.id.clone()),
                    channel_name: Some(ch.name.clone()),
                    upstream_model: Some(ch.upstream_model.clone()),
                    protocol: Some(ch.protocol.as_str().into()),
                    in_tokens: 0,
                    out_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    latency_ms: elapsed_ms(&started),
                    status: 502,
                    error: Some(msg.clone()),
                    request_body: Some(request_body_text.clone()),
                    response_body: Some(text_body(&msg)),
                });
                last_err = Some(msg);
                continue;
            }
        };
        let u = extract_usage(&resp_body, ch.protocol);
        let mut out = convert_response(&resp_body, ch.protocol, client_proto);
        // 响应里的 model 统一回写为客户端请求的虚拟模型名，避免暴露上游真实模型名
        if let Some(obj) = out.as_object_mut() {
            obj.insert("model".into(), json!(virtual_model));
        }
        let _ = state.store.log_usage(&UsageRecord {
            kind: "request".into(),
            local_key_id: Some(key_info.id.clone()),
            local_key_name: Some(key_info.name.clone()),
            virtual_model: virtual_model.clone(),
            channel_id: Some(ch.id.clone()),
            channel_name: Some(ch.name.clone()),
            upstream_model: Some(ch.upstream_model.clone()),
            protocol: Some(ch.protocol.as_str().into()),
            in_tokens: u.in_tokens,
            out_tokens: u.out_tokens,
            cache_read_tokens: u.cache_read,
            cache_write_tokens: u.cache_write,
            latency_ms: elapsed_ms(&started),
            status: 200,
            error: None,
            request_body: Some(request_body_text.clone()),
            response_body: Some(json_text(&out)),
        });
        return (StatusCode::OK, Json(out)).into_response();
    }

    let msg = match last_err {
        Some(e) if candidates.len() > 1 => format!(
            "all {} candidate channels failed; last error: {}",
            candidates.len(),
            e
        ),
        Some(e) => e,
        None => "no candidate channel available".to_string(),
    };
    err_response(StatusCode::BAD_GATEWAY, msg)
}

/// 是否为 Anthropic 官方域名（官方认自家 thinking 签名，第三方兼容厂商不认）。
fn is_official_anthropic(base_url: &str) -> bool {
    let lower = base_url.trim().to_ascii_lowercase();
    let after_scheme = lower.split("://").nth(1).unwrap_or(&lower);
    let host_port = after_scheme.split('/').next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or(host_port);
    host == "anthropic.com" || host.ends_with(".anthropic.com")
}

/// 同协议透传流式响应时，把每个 data 事件里的 model 字段改写为虚拟模型名；解析失败或没有 model 字段时原样返回。
fn rewrite_sse_model(raw: &[u8], model: &str) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(raw) else {
        return raw.to_vec();
    };
    let trimmed = text.trim_end_matches(['\r', '\n']);
    let Some(data) = trimmed.strip_prefix("data:") else {
        return raw.to_vec();
    };
    let Ok(mut v) = serde_json::from_str::<Value>(data.trim()) else {
        return raw.to_vec();
    };
    let mut changed = false;
    if v.get("model").map(|m| m.is_string()).unwrap_or(false) {
        v["model"] = json!(model);
        changed = true;
    }
    // Anthropic 的 message_start 事件把 model 放在 message.model 里
    if v.pointer("/message/model")
        .map(|m| m.is_string())
        .unwrap_or(false)
    {
        v["message"]["model"] = json!(model);
        changed = true;
    }
    if !changed {
        return raw.to_vec();
    }
    format!("data: {}\n", v).into_bytes()
}

fn client_protocol_of(p: Protocol) -> ClientProtocol {
    match p {
        Protocol::Anthropic => ClientProtocol::Anthropic,
        Protocol::OpenAi => ClientProtocol::OpenAi,
    }
}

#[allow(clippy::too_many_arguments)]
fn stream_response(
    state: GatewayState,
    ch: &Channel,
    resp: reqwest::Response,
    client_proto: ClientProtocol,
    virtual_model: &str,
    key_info: &crate::store::LocalKeyInfo,
    started: std::time::Instant,
    translate: bool,
    request_body: String,
) -> Response {
    let (tx, rx) = mpsc::channel::<Bytes>(64);
    let ch_owned = ch.clone();
    let store = state.store.clone();
    let vm = virtual_model.to_string();
    let key_id = key_info.id.clone();
    let key_name = key_info.name.clone();

    tokio::spawn(async move {
        let mut translator = if translate {
            // 转换后的流式响应同样把 model 回写为虚拟模型名
            Some(SseTranslator::new(ch_owned.protocol, client_proto, &vm))
        } else {
            None
        };
        let mut usage = Usage::default();
        // 累计发给客户端的 SSE 文本，作为响应明细保存（超长自动截断）
        let mut cap = String::new();
        macro_rules! emit {
            ($bytes:expr) => {{
                let b: Bytes = $bytes;
                if cap.len() < MAX_BODY_CHARS {
                    cap.push_str(&String::from_utf8_lossy(&b));
                }
                let _ = tx.send(b).await;
            }};
        }
        if let Some(t) = translator.as_mut() {
            for ev in t.start_events() {
                emit!(Bytes::from(ev));
            }
        }

        use futures_util::StreamExt;
        let mut upstream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = upstream.next().await {
            let Ok(chunk) = chunk else { break };
            buf.extend_from_slice(&chunk);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                let text = String::from_utf8_lossy(&line)
                    .trim_end_matches(['\r', '\n'])
                    .to_string();
                if !text.starts_with("data:") {
                    if !translate {
                        emit!(Bytes::from(line));
                    }
                    continue;
                }
                let data = text.trim_start_matches("data:").trim();
                if data == "[DONE]" {
                    if !translate {
                        emit!(Bytes::from(line));
                    }
                    continue;
                }
                usage = merge_usage(&usage, &usage_from_sse_data(data, ch_owned.protocol));
                if let Some(t) = translator.as_mut() {
                    for ev in t.translate_data(data) {
                        emit!(Bytes::from(ev));
                    }
                } else {
                    // 同协议透传：仅改写 SSE 事件里的 model 字段，其余字节不变
                    emit!(Bytes::from(rewrite_sse_model(&line, &vm)));
                }
            }
        }
        if !buf.is_empty() && !translate {
            emit!(Bytes::from(buf));
        }
        if let Some(t) = translator.as_mut() {
            usage = merge_usage(&usage, t.usage());
            for ev in t.finish_events() {
                emit!(Bytes::from(ev));
            }
        }
        let _ = store.log_usage(&UsageRecord {
            kind: "request".into(),
            local_key_id: Some(key_id),
            local_key_name: Some(key_name),
            virtual_model: vm,
            channel_id: Some(ch_owned.id),
            channel_name: Some(ch_owned.name),
            upstream_model: Some(ch_owned.upstream_model),
            protocol: Some(ch_owned.protocol.as_str().into()),
            in_tokens: usage.in_tokens,
            out_tokens: usage.out_tokens,
            cache_read_tokens: usage.cache_read,
            cache_write_tokens: usage.cache_write,
            latency_ms: elapsed_ms(&started),
            status: 200,
            error: None,
            request_body: Some(request_body),
            response_body: Some(clip_body(&cap)),
        });
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|b| (Ok::<Bytes, std::io::Error>(b), rx))
    });
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/event-stream; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
            (header::CONNECTION, "keep-alive"),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

fn usage_from_sse_data(data: &str, protocol: Protocol) -> Usage {
    let Ok(v) = serde_json::from_str::<Value>(data) else {
        return Usage::default();
    };
    match protocol {
        Protocol::Anthropic => {
            if v.get("type").and_then(|x| x.as_str()) == Some("message_start") {
                let wrapped =
                    json!({"usage": v.pointer("/message/usage").cloned().unwrap_or(Value::Null)});
                extract_usage(&wrapped, protocol)
            } else {
                extract_usage(&v, protocol)
            }
        }
        Protocol::OpenAi => extract_usage(&v, protocol),
    }
}

fn elapsed_ms(started: &std::time::Instant) -> i64 {
    started.elapsed().as_millis() as i64
}

// -------------------- 管理接口 --------------------

async fn virtual_models_handler(State(state): State<GatewayState>, headers: HeaderMap) -> Response {
    let Some(raw) = client_key(&headers) else {
        return err_response(StatusCode::UNAUTHORIZED, "missing local API key");
    };
    match state.store.verify_key(&raw) {
        Ok(Some(_)) => {}
        Ok(None) => return err_response(StatusCode::UNAUTHORIZED, "invalid local API key"),
        Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
    let channels = match state.store.list_channels() {
        Ok(c) => c,
        Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let mut models: Vec<String> = channels
        .into_iter()
        .filter(|c| c.enabled)
        .map(|c| c.virtual_model)
        .collect();
    models.sort();
    models.dedup();
    Json(json!({
        "object": "list",
        "data": models.iter().map(|m| json!({"id": m, "object": "model"})).collect::<Vec<_>>()
    }))
    .into_response()
}

async fn status_handler(State(state): State<GatewayState>, headers: HeaderMap) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    Json(json!({
        "status": "ok",
        "time": Local::now().to_rfc3339(),
        "version": env!("CARGO_PKG_VERSION")
    }))
    .into_response()
}

async fn list_channels_handler(State(state): State<GatewayState>, headers: HeaderMap) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    match state.store.list_channels() {
        Ok(v) => Json(v).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn save_channel_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Json(mut ch): Json<Channel>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    if ch.id.trim().is_empty() {
        ch.id = format!("ch-{}", &hex::encode(rand_bytes(6)));
    }
    if ch.name.trim().is_empty() {
        ch.name = ch.id.clone();
    }
    if ch.virtual_model.trim().is_empty()
        || ch.base_url.trim().is_empty()
        || ch.upstream_model.trim().is_empty()
    {
        return err_response(
            StatusCode::BAD_REQUEST,
            "virtual_model, base_url and upstream_model are required",
        );
    }
    if ch
        .allowed_windows
        .iter()
        .any(|w: &TimeWindow| !w.is_valid())
    {
        return err_response(
            StatusCode::BAD_REQUEST,
            "invalid time window (expected HH:MM)",
        );
    }
    match state.store.upsert_channel(&ch) {
        Ok(()) => (StatusCode::CREATED, Json(ch)).into_response(),
        Err(e) => err_response(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

async fn update_channel_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(mut ch): Json<Channel>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    ch.id = id;
    if ch
        .allowed_windows
        .iter()
        .any(|w: &TimeWindow| !w.is_valid())
    {
        return err_response(
            StatusCode::BAD_REQUEST,
            "invalid time window (expected HH:MM)",
        );
    }
    match state.store.upsert_channel(&ch) {
        Ok(()) => Json(ch).into_response(),
        Err(e) => err_response(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

async fn delete_channel_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    match state.store.delete_channel(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn test_channel_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Json(ch): Json<Channel>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    let result = test_channel(&ch).await;
    let status = if result.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(result)).into_response()
}

async fn probe_models_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Json(ch): Json<Channel>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    match fetch_models(&ch).await {
        Ok(models) => Json(json!({"models": models})).into_response(),
        Err(e) => err_response(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

async fn channel_models_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    match state.store.get_channel(&id) {
        Ok(Some(ch)) => match fetch_models(&ch).await {
            Ok(models) => Json(json!({"models": models})).into_response(),
            Err(e) => err_response(StatusCode::BAD_GATEWAY, e.to_string()),
        },
        Ok(None) => err_response(StatusCode::NOT_FOUND, "channel not found"),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn list_keys_handler(State(state): State<GatewayState>, headers: HeaderMap) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    match state.store.list_keys() {
        Ok(v) => Json(v).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn create_key_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Json(body): Json<HashMap<String, String>>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    let name = body
        .get("name")
        .cloned()
        .unwrap_or_else(|| "default".to_string());
    // 允许重复名称：Key 以 id 唯一标识，同名 Key 可创建多个以便不同客户端分别使用
    match state.store.create_key(&name) {
        Ok((id, key)) => (
            StatusCode::CREATED,
            Json(json!({"id": id, "name": name, "key": key})),
        )
            .into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// 为旧版 Key 补录明文（例如从客户端配置里复制回来），保存后即可在界面查看。
/// PUT /api/keys/{id}：支持改名（name）与补录明文（key），可单独或同时提交。
async fn reveal_key_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<HashMap<String, String>>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    let name = body
        .get("name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let plain = body
        .get("key")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if name.is_none() && plain.is_none() {
        return err_response(StatusCode::BAD_REQUEST, "missing name or key");
    }
    if let Some(n) = &name {
        if let Err(e) = state.store.rename_key(&id, n) {
            return err_response(StatusCode::BAD_REQUEST, e.to_string());
        }
    }
    if let Some(k) = &plain {
        if let Err(e) = state.store.set_key_plain(&id, k) {
            return err_response(StatusCode::BAD_REQUEST, e.to_string());
        }
    }
    match state.store.list_keys() {
        Ok(keys) => match keys.into_iter().find(|k| k.id == id) {
            Some(k) => Json(k).into_response(),
            None => err_response(StatusCode::NOT_FOUND, "local key not found"),
        },
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn delete_key_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    match state.store.delete_key(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn stats_summary_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    let days = q
        .get("days")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(30);
    match stats::summary(&state.store, days) {
        Ok(v) => Json(v).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn stats_by_channel_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    let days = q
        .get("days")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(30);
    match stats::by_channel(&state.store, days) {
        Ok(v) => Json(v).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn channels_status_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    match stats::channels_status(&state.store) {
        Ok(v) => Json(v).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn stats_by_day_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    let days = q
        .get("days")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(30);
    match stats::by_day(&state.store, days) {
        Ok(v) => Json(v).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn stats_by_time_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    let days = q
        .get("days")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(7);
    let granularity = q.get("granularity").map(String::as_str).unwrap_or("day");
    match stats::by_time(&state.store, days, granularity) {
        Ok(v) => Json(v).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn stats_logs_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    // 兼容旧参数 limit（等价于 page=1&page_size=limit），新前端使用 page / page_size
    let page_size = q
        .get("page_size")
        .or_else(|| q.get("limit"))
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(20);
    let page = q
        .get("page")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(1);
    match stats::logs_page(&state.store, page, page_size) {
        Ok(v) => Json(v).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn get_settings_handler(State(state): State<GatewayState>, headers: HeaderMap) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    match state.store.log_retention_days() {
        Ok(d) => Json(json!({ "log_retention_days": d })).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn put_settings_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    let days = match v.get("log_retention_days").and_then(|x| x.as_i64()) {
        Some(d) => d,
        None => return err_response(StatusCode::BAD_REQUEST, "log_retention_days is required"),
    };
    match state.store.set_log_retention_days(days) {
        Ok(d) => Json(json!({ "log_retention_days": d })).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn cleanup_logs_handler(State(state): State<GatewayState>, headers: HeaderMap) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    let days = match state.store.log_retention_days() {
        Ok(d) => d,
        Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    match state.store.cleanup_old_logs(days) {
        Ok(deleted) => {
            Json(json!({ "deleted": deleted, "log_retention_days": days })).into_response()
        }
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn stats_log_detail_handler(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<i64>,
) -> Response {
    if let Err(e) = check_admin(&state, &headers) {
        return e;
    }
    match stats::log_detail(&state.store, id) {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => err_response(StatusCode::NOT_FOUND, "log not found"),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

fn rand_bytes(n: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut buf = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}
