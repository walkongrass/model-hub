use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 厂商侧兼容协议，仅支持 OpenAI 与 Anthropic 两类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    OpenAi,
    Anthropic,
}

impl Protocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Protocol::OpenAi => "openai",
            Protocol::Anthropic => "anthropic",
        }
    }
}

/// 上游鉴权方式：api_key 使用厂商标准 API Key 头，token 使用 Bearer Token（如 ANTHROPIC_AUTH_TOKEN）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    #[default]
    ApiKey,
    Token,
}

impl AuthMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            AuthMode::ApiKey => "api_key",
            AuthMode::Token => "token",
        }
    }
}

/// 允许调用的时间段；days 为空表示每天，否则为 0=周日..6=周六。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeWindow {
    pub start: String,
    pub end: String,
    #[serde(default)]
    pub days: Vec<u8>,
}

/// 一个上游通道：把对外统一模型名映射到某个厂商的真实地址与模型。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Channel {
    pub id: String,
    pub name: String,
    /// 对外暴露的统一模型名，例如 "coder"
    pub virtual_model: String,
    pub protocol: Protocol,
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub auth_mode: AuthMode,
    pub upstream_model: String,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub allowed_windows: Vec<TimeWindow>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 关闭上游思考/推理（Anthropic 协议下向上游发送 thinking: {"type":"disabled"}），显著缩短首字延迟
    #[serde(default)]
    pub disable_thinking: bool,
}

fn default_timeout() -> u64 {
    120
}

fn default_true() -> bool {
    true
}

/// 归一化 Base URL 并拼出完整的调用地址。
/// 用户填 https://api.x.com 或 https://api.x.com/v1 或含完整端点均可。
pub fn endpoint_url(protocol: Protocol, base_url: &str, suffix: &str) -> String {
    let mut base = base_url.trim().trim_end_matches('/').to_string();
    let v1_markers: &[&str] = match protocol {
        Protocol::OpenAi => &["/chat/completions", "/responses", "/completions"],
        Protocol::Anthropic => &["/v1/messages", "/messages"],
    };
    for marker in v1_markers {
        if let Some(stripped) = base.strip_suffix(marker) {
            base = stripped.trim_end_matches('/').to_string();
            break;
        }
    }
    if !base.ends_with("/v1") {
        base.push_str("/v1");
    }
    format!("{}{}", base, suffix)
}

pub fn models_url(protocol: Protocol, base_url: &str) -> String {
    endpoint_url(protocol, base_url, "/models")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_normalization() {
        assert_eq!(
            endpoint_url(
                Protocol::OpenAi,
                "https://api.openai.com",
                "/chat/completions"
            ),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            endpoint_url(
                Protocol::OpenAi,
                "https://api.openai.com/v1/",
                "/chat/completions"
            ),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            endpoint_url(
                Protocol::OpenAi,
                "https://relay.test/v1/chat/completions",
                "/chat/completions"
            ),
            "https://relay.test/v1/chat/completions"
        );
        assert_eq!(
            endpoint_url(
                Protocol::Anthropic,
                "https://api.anthropic.com/v1/messages",
                "/messages"
            ),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            endpoint_url(Protocol::Anthropic, "https://relay.test", "/messages"),
            "https://relay.test/v1/messages"
        );
    }
}
