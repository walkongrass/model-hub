use crate::config::{endpoint_url, models_url, AuthMode, Channel, Protocol};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestResult {
    pub ok: bool,
    pub status: u16,
    pub latency_ms: i64,
    pub model: Option<String>,
    pub error: Option<String>,
    pub models: Option<Vec<String>>,
}

pub fn build_client(timeout_secs: u64) -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(5)))
        .build()?)
}

/// 根据协议与鉴权方式生成内置鉴权头。
/// - api_key：OpenAI 用 `Authorization: Bearer`，Anthropic 用 `x-api-key`
/// - token：统一用 `Authorization: Bearer`（对应 Claude Code 的 ANTHROPIC_AUTH_TOKEN 等）
pub fn auth_headers(ch: &Channel) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let value = ch.api_key.trim();
    if !value.is_empty() {
        match (ch.protocol, ch.auth_mode) {
            (Protocol::Anthropic, AuthMode::ApiKey) => {
                out.push(("x-api-key", value.to_string()));
            }
            _ => {
                out.push(("authorization", format!("Bearer {}", value)));
            }
        }
    }
    if ch.protocol == Protocol::Anthropic {
        out.push(("anthropic-version", "2023-06-01".to_string()));
    }
    out
}

pub fn apply_auth(builder: reqwest::RequestBuilder, ch: &Channel) -> reqwest::RequestBuilder {
    let mut b = builder;
    for (k, v) in auth_headers(ch) {
        b = b.header(k, v);
    }
    for (k, v) in &ch.headers {
        b = b.header(k.as_str(), v.as_str());
    }
    b
}

/// 用一条最小真实请求测试厂商的连接参数是否可用。
pub async fn test_channel(ch: &Channel) -> TestResult {
    let started = Instant::now();
    let url = endpoint_url(
        ch.protocol,
        &ch.base_url,
        match ch.protocol {
            Protocol::OpenAi => "/chat/completions",
            Protocol::Anthropic => "/messages",
        },
    );
    let body = match ch.protocol {
        Protocol::OpenAi => json!({
            "model": ch.upstream_model,
            "messages": [{"role": "user", "content": "ping"}],
            "max_tokens": 1,
            "stream": false
        }),
        Protocol::Anthropic => json!({
            "model": ch.upstream_model,
            "max_tokens": 1,
            "messages": [{"role": "user", "content": "ping"}]
        }),
    };

    let client = match build_client(ch.timeout_secs.min(30)) {
        Ok(c) => c,
        Err(e) => {
            return TestResult {
                ok: false,
                status: 0,
                latency_ms: elapsed(&started),
                model: None,
                error: Some(e.to_string()),
                models: None,
            }
        }
    };
    let req = apply_auth(client.post(&url), ch).json(&body);
    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let latency_ms = elapsed(&started);
            let text = resp.text().await.unwrap_or_default();
            let parsed: serde_json::Value =
                serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
            let model = parsed
                .get("model")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            if (200..300).contains(&status) {
                TestResult {
                    ok: true,
                    status,
                    latency_ms,
                    model,
                    error: None,
                    models: None,
                }
            } else {
                let mut err = format!("HTTP {}: ", status);
                err.push_str(&text.chars().take(600).collect::<String>());
                TestResult {
                    ok: false,
                    status,
                    latency_ms,
                    model,
                    error: Some(err),
                    models: None,
                }
            }
        }
        Err(e) => TestResult {
            ok: false,
            status: 0,
            latency_ms: elapsed(&started),
            model: None,
            error: Some(format!("{}: {}", url, e)),
            models: None,
        },
    }
}

/// 尽力拉取上游模型列表；不支持时返回空列表而不报错。
pub async fn fetch_models(ch: &Channel) -> anyhow::Result<Vec<String>> {
    let url = models_url(ch.protocol, &ch.base_url);
    let client = build_client(ch.timeout_secs.min(20))?;
    let resp = apply_auth(client.get(&url), ch).send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let detail: String = text.chars().take(300).collect();
        anyhow::bail!("上游 {} 返回 HTTP {}：{}", url, status, detail);
    }
    let val: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| anyhow::anyhow!("上游 {} 返回的不是有效模型列表 JSON：{}", url, e))?;
    let items = val
        .get("data")
        .and_then(|d| d.as_array())
        .cloned()
        .unwrap_or_default();
    let mut models: Vec<String> = items
        .iter()
        .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    models.sort();
    models.dedup();
    Ok(models)
}

fn elapsed(started: &Instant) -> i64 {
    started.elapsed().as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(protocol: Protocol, auth_mode: AuthMode) -> Channel {
        Channel {
            id: "c1".into(),
            name: "test".into(),
            virtual_model: "coder".into(),
            protocol,
            base_url: "https://example.com".into(),
            api_key: "secret-123".into(),
            auth_mode,
            upstream_model: "m".into(),
            timeout_secs: 30,
            headers: Default::default(),
            priority: 0,
            allowed_windows: vec![],
            enabled: true,
            disable_thinking: false,
        }
    }

    #[test]
    fn api_key_uses_x_api_key_for_anthropic() {
        let h = auth_headers(&channel(Protocol::Anthropic, AuthMode::ApiKey));
        assert!(h.contains(&("x-api-key", "secret-123".to_string())));
        assert!(!h.iter().any(|(k, _)| *k == "authorization"));
        assert!(h.iter().any(|(k, _)| *k == "anthropic-version"));
    }

    #[test]
    fn token_uses_bearer_for_both_protocols() {
        for protocol in [Protocol::Anthropic, Protocol::OpenAi] {
            let h = auth_headers(&channel(protocol, AuthMode::Token));
            assert!(h.contains(&("authorization", "Bearer secret-123".to_string())));
            assert!(!h.iter().any(|(k, _)| *k == "x-api-key"));
        }
    }

    #[test]
    fn api_key_uses_bearer_for_openai() {
        let h = auth_headers(&channel(Protocol::OpenAi, AuthMode::ApiKey));
        assert!(h.contains(&("authorization", "Bearer secret-123".to_string())));
    }
}
