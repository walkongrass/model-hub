//! Anthropic Messages 与 OpenAI Chat Completions 之间的请求/响应/SSE 转换。

use crate::config::Protocol;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientProtocol {
    Anthropic,
    OpenAi,
}

pub fn detect_client_protocol(path: &str) -> Option<ClientProtocol> {
    let p = path.trim_end_matches('/');
    if p.ends_with("/messages") {
        Some(ClientProtocol::Anthropic)
    } else if p.ends_with("/chat/completions") || p.ends_with("/completions") {
        Some(ClientProtocol::OpenAi)
    } else {
        None
    }
}

#[derive(Debug, Clone, Default)]
pub struct Usage {
    pub in_tokens: i64,
    pub out_tokens: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

pub fn extract_usage(v: &Value, protocol: Protocol) -> Usage {
    let Some(u) = v.get("usage") else {
        return Usage::default();
    };
    let num = |key: &str| u.get(key).and_then(|x| x.as_i64()).unwrap_or(0);
    match protocol {
        Protocol::Anthropic => Usage {
            in_tokens: num("input_tokens"),
            out_tokens: num("output_tokens"),
            cache_read: num("cache_read_input_tokens"),
            cache_write: num("cache_creation_input_tokens"),
        },
        Protocol::OpenAi => Usage {
            in_tokens: num("prompt_tokens"),
            out_tokens: num("completion_tokens"),
            cache_read: u
                .pointer("/prompt_tokens_details/cached_tokens")
                .and_then(|x| x.as_i64())
                .unwrap_or(0),
            cache_write: 0,
        },
    }
}

pub fn merge_usage(a: &Usage, b: &Usage) -> Usage {
    Usage {
        in_tokens: a.in_tokens.max(b.in_tokens),
        out_tokens: a.out_tokens.max(b.out_tokens),
        cache_read: a.cache_read.max(b.cache_read),
        cache_write: a.cache_write.max(b.cache_write),
    }
}

/// 强制关闭上游思考：写入 Anthropic 的 `thinking: {"type":"disabled"}`，覆盖请求里已有的 thinking 配置。
pub fn force_disable_thinking(body: &mut Value) {
    if let Some(obj) = body.as_object_mut() {
        obj.insert("thinking".into(), serde_json::json!({"type": "disabled"}));
    }
}

/// 剥离历史消息中的 thinking / redacted_thinking 块，返回剥离数量。
/// 第三方 Anthropic 兼容厂商不认别家签名的 thinking 块，跨厂商转发前调用可避免 400。
pub fn strip_thinking_blocks(body: &mut Value) -> usize {
    let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) else {
        return 0;
    };
    let mut removed = 0usize;
    for msg in msgs.iter_mut() {
        if let Some(blocks) = msg.get_mut("content").and_then(|c| c.as_array_mut()) {
            let before = blocks.len();
            blocks.retain(|b| {
                !matches!(
                    b.get("type").and_then(|t| t.as_str()),
                    Some("thinking") | Some("redacted_thinking")
                )
            });
            removed += before - blocks.len();
        }
    }
    // 剥离后 content 变空的消息一并移除，避免上游拒绝空内容
    msgs.retain(
        |m| !matches!(m.get("content").and_then(|c| c.as_array()), Some(arr) if arr.is_empty()),
    );
    removed
}

/// 把客户端请求转换为上游协议请求，并替换为上游真实模型名。
pub fn convert_request(
    body: &Value,
    from: ClientProtocol,
    to: Protocol,
    upstream_model: &str,
) -> Value {
    match (from, to) {
        (ClientProtocol::Anthropic, Protocol::Anthropic) => {
            let mut v = body.clone();
            v["model"] = json!(upstream_model);
            v
        }
        (ClientProtocol::OpenAi, Protocol::OpenAi) => {
            let mut v = body.clone();
            v["model"] = json!(upstream_model);
            v
        }
        (ClientProtocol::Anthropic, Protocol::OpenAi) => {
            anthropic_to_openai_request(body, upstream_model)
        }
        (ClientProtocol::OpenAi, Protocol::Anthropic) => {
            openai_to_anthropic_request(body, upstream_model)
        }
    }
}

/// 把上游响应转换为客户端协议响应。
pub fn convert_response(body: &Value, from: Protocol, to: ClientProtocol) -> Value {
    match (from, to) {
        (Protocol::Anthropic, ClientProtocol::Anthropic) => body.clone(),
        (Protocol::OpenAi, ClientProtocol::OpenAi) => body.clone(),
        (Protocol::Anthropic, ClientProtocol::OpenAi) => anthropic_to_openai_response(body),
        (Protocol::OpenAi, ClientProtocol::Anthropic) => openai_to_anthropic_response(body),
    }
}

fn text_of_content(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    let mut parts = Vec::new();
    if let Some(arr) = content.as_array() {
        for b in arr {
            if b.get("type").and_then(|x| x.as_str()) == Some("text") {
                if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                    parts.push(t.to_string());
                }
            }
        }
    }
    parts.join("\n")
}

fn anthropic_to_openai_request(body: &Value, model: &str) -> Value {
    let mut messages: Vec<Value> = Vec::new();

    if let Some(sys) = body.get("system") {
        let s = text_of_content(sys);
        if !s.is_empty() {
            messages.push(json!({"role": "system", "content": s}));
        }
    }

    if let Some(arr) = body.get("messages").and_then(|v| v.as_array()) {
        for msg in arr {
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("user");
            let Some(content) = msg.get("content") else {
                continue;
            };

            if let Some(s) = content.as_str() {
                if !s.is_empty() {
                    messages.push(json!({"role": role, "content": s}));
                }
                continue;
            }
            let Some(blocks) = content.as_array() else {
                continue;
            };
            let mut text_buf = String::new();
            let mut tool_calls: Vec<Value> = Vec::new();

            for b in blocks {
                match b.get("type").and_then(|x| x.as_str()) {
                    Some("text") => {
                        if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                            text_buf.push_str(t);
                        }
                    }
                    Some("tool_use") => {
                        let id = b.get("id").and_then(|x| x.as_str()).unwrap_or("call_lh");
                        let name = b.get("name").and_then(|x| x.as_str()).unwrap_or("");
                        let args = b.get("input").cloned().unwrap_or_else(|| json!({}));
                        tool_calls.push(json!({
                            "id": id,
                            "type": "function",
                            "function": {"name": name, "arguments": args.to_string()}
                        }));
                    }
                    Some("tool_result") => {
                        if !text_buf.is_empty() {
                            messages.push(json!({"role": role, "content": text_buf}));
                            text_buf.clear();
                        }
                        let id = b.get("tool_use_id").and_then(|x| x.as_str()).unwrap_or("");
                        let c = match b.get("content") {
                            Some(Value::String(s)) => s.clone(),
                            Some(other) => other.to_string(),
                            None => String::new(),
                        };
                        let mut m = json!({"role": "tool", "tool_call_id": id, "content": c});
                        if b.get("is_error").and_then(|x| x.as_bool()) == Some(true) {
                            m["is_error"] = json!(true);
                        }
                        messages.push(m);
                    }
                    _ => {}
                }
            }
            if !text_buf.is_empty() {
                messages.push(json!({"role": role, "content": text_buf}));
            }
            if !tool_calls.is_empty() {
                messages
                    .push(json!({"role": "assistant", "content": null, "tool_calls": tool_calls}));
            }
        }
    }

    let mut out = json!({"model": model, "messages": messages});
    for k in [
        "max_tokens",
        "temperature",
        "top_p",
        "stop_sequences",
        "stream",
    ] {
        if let Some(v) = body.get(k) {
            out[k] = v.clone();
        }
    }
    if let Some(stop) = out.get_mut("stop_sequences") {
        let val = stop.clone();
        out.as_object_mut().unwrap().remove("stop_sequences");
        out["stop"] = val;
    }
    if let Some(tools) = body.get("tools").and_then(|v| v.as_array()) {
        let converted: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let name = t.get("name")?.as_str()?;
                Some(json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": t.get("description").and_then(|x| x.as_str()).unwrap_or(""),
                        "parameters": t.get("input_schema").cloned().unwrap_or_else(|| json!({"type":"object","properties":{}}))
                    }
                }))
            })
            .collect();
        out["tools"] = json!(converted);
    }
    if let Some(mt) = out.get("max_tokens") {
        if mt.is_null() {
            out["max_tokens"] = json!(4096);
        }
    } else {
        out["max_tokens"] = json!(4096);
    }
    out
}

fn openai_to_anthropic_request(body: &Value, model: &str) -> Value {
    let mut system_parts: Vec<String> = Vec::new();
    let mut messages: Vec<Value> = Vec::new();
    let mut pending_tool_results: Vec<Value> = Vec::new();

    let flush_results = |msgs: &mut Vec<Value>, pending: &mut Vec<Value>| {
        if !pending.is_empty() {
            msgs.push(json!({"role": "user", "content": pending.drain(..).collect::<Vec<_>>()}));
        }
    };

    if let Some(arr) = body.get("messages").and_then(|v| v.as_array()) {
        for msg in arr {
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("user");
            if role == "system" {
                system_parts.push(text_of_content(&msg["content"]));
                continue;
            }
            if role == "tool" {
                let id = msg
                    .get("tool_call_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let content = match msg.get("content") {
                    Some(Value::String(s)) => Value::String(s.clone()),
                    Some(other) => other.clone(),
                    None => Value::String(String::new()),
                };
                pending_tool_results.push(json!({
                    "type": "tool_result", "tool_use_id": id, "content": content
                }));
                continue;
            }
            flush_results(&mut messages, &mut pending_tool_results);

            let mut blocks: Vec<Value> = Vec::new();
            let text = text_of_content(&msg["content"]);
            if !text.is_empty() {
                blocks.push(json!({"type": "text", "text": text}));
            }
            if let Some(calls) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                for c in calls {
                    let id = c.get("id").and_then(|x| x.as_str()).unwrap_or("call_lh");
                    let name = c
                        .pointer("/function/name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("");
                    let args_raw = c
                        .pointer("/function/arguments")
                        .and_then(|x| x.as_str())
                        .unwrap_or("{}");
                    let input: Value = serde_json::from_str(args_raw).unwrap_or_else(|_| json!({}));
                    blocks
                        .push(json!({"type": "tool_use", "id": id, "name": name, "input": input}));
                }
            }
            if !blocks.is_empty() {
                messages.push(json!({"role": role, "content": blocks}));
            }
        }
    }
    flush_results(&mut messages, &mut pending_tool_results);

    let mut out = json!({"model": model, "messages": messages});
    let sys = system_parts.join("\n");
    if !sys.is_empty() {
        out["system"] = json!(sys);
    }
    let max_tokens = body
        .get("max_completion_tokens")
        .or_else(|| body.get("max_tokens"))
        .and_then(|v| v.as_i64())
        .unwrap_or(4096);
    out["max_tokens"] = json!(max_tokens.max(1));
    for k in ["temperature", "top_p", "stream"] {
        if let Some(v) = body.get(k) {
            out[k] = v.clone();
        }
    }
    if let Some(tools) = body.get("tools").and_then(|v| v.as_array()) {
        let converted: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let f = t.get("function")?;
                Some(json!({
                    "name": f.get("name")?.as_str()?,
                    "description": f.get("description").and_then(|x| x.as_str()).unwrap_or(""),
                    "input_schema": f.get("parameters").cloned().unwrap_or_else(|| json!({"type":"object","properties":{}}))
                }))
            })
            .collect();
        if !converted.is_empty() {
            out["tools"] = json!(converted);
        }
    }
    out
}

fn anthropic_to_openai_response(body: &Value) -> Value {
    let mut text = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    if let Some(blocks) = body.get("content").and_then(|v| v.as_array()) {
        for (i, b) in blocks.iter().enumerate() {
            match b.get("type").and_then(|x| x.as_str()) {
                Some("text") => {
                    if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                        text.push_str(t);
                    }
                }
                Some("tool_use") => {
                    let args = b.get("input").cloned().unwrap_or_else(|| json!({}));
                    tool_calls.push(json!({
                        "id": b.get("id").and_then(|x| x.as_str()).unwrap_or(&format!("call_lh_{}", i)),
                        "type": "function",
                        "function": {
                            "name": b.get("name").and_then(|x| x.as_str()).unwrap_or(""),
                            "arguments": args.to_string()
                        }
                    }));
                }
                _ => {}
            }
        }
    }
    let stop_reason = body
        .get("stop_reason")
        .and_then(|x| x.as_str())
        .unwrap_or("end_turn");
    let finish_reason = match stop_reason {
        "tool_use" => "tool_calls",
        "max_tokens" => "length",
        _ => "stop",
    };
    let mut message = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
    if !tool_calls.is_empty() {
        message["tool_calls"] = json!(tool_calls);
    }
    let u = extract_usage(body, Protocol::Anthropic);
    json!({
        "id": body.get("id").and_then(|x| x.as_str()).unwrap_or("chatcmpl-lh"),
        "object": "chat.completion",
        "model": body.get("model").and_then(|x| x.as_str()).unwrap_or(""),
        "choices": [{"index": 0, "message": message, "finish_reason": finish_reason}],
        "usage": {
            "prompt_tokens": u.in_tokens,
            "completion_tokens": u.out_tokens,
            "total_tokens": u.in_tokens + u.out_tokens
        }
    })
}

fn openai_to_anthropic_response(body: &Value) -> Value {
    let mut content: Vec<Value> = Vec::new();
    let choice = body
        .get("choices")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first());
    if let Some(ch) = choice {
        let msg = &ch["message"];
        let text = msg.get("content").and_then(|v| v.as_str()).unwrap_or("");
        if !text.is_empty() {
            content.push(json!({"type": "text", "text": text}));
        }
        if let Some(calls) = msg.get("tool_calls").and_then(|v| v.as_array()) {
            for c in calls {
                let args_str = c
                    .pointer("/function/arguments")
                    .and_then(|x| x.as_str())
                    .unwrap_or("{}");
                let input: Value = serde_json::from_str(args_str).unwrap_or_else(|_| json!({}));
                content.push(json!({
                    "type": "tool_use",
                    "id": c.get("id").and_then(|x| x.as_str()).unwrap_or("call_lh"),
                    "name": c.pointer("/function/name").and_then(|x| x.as_str()).unwrap_or(""),
                    "input": input
                }));
            }
        }
    }
    let finish = choice
        .and_then(|c| c.get("finish_reason"))
        .and_then(|x| x.as_str())
        .unwrap_or("stop");
    let stop_reason = match finish {
        "tool_calls" => "tool_use",
        "length" => "max_tokens",
        _ => "end_turn",
    };
    let u = extract_usage(body, Protocol::OpenAi);
    json!({
        "id": body.get("id").and_then(|x| x.as_str()).unwrap_or("msg-lh"),
        "type": "message",
        "role": "assistant",
        "model": body.get("model").and_then(|x| x.as_str()).unwrap_or(""),
        "content": content,
        "stop_reason": stop_reason,
        "usage": {
            "input_tokens": u.in_tokens,
            "output_tokens": u.out_tokens,
            "cache_read_input_tokens": u.cache_read,
            "cache_creation_input_tokens": u.cache_write
        }
    })
}

// -------------------- SSE 跨协议流式转换 --------------------

struct ToolAccum {
    id: String,
    name: String,
    args: String,
}

pub struct SseTranslator {
    from: Protocol,
    to: ClientProtocol,
    model: String,
    usage: Usage,
    started: bool,
    text_started: bool,
    openai_tools: HashMap<usize, ToolAccum>,
    anthropic_tools: HashMap<usize, ToolAccum>,
    anthropic_tool_order: Vec<usize>,
    stop_reason: String,
}

impl SseTranslator {
    pub fn new(from: Protocol, to: ClientProtocol, model: &str) -> Self {
        Self {
            from,
            to,
            model: model.to_string(),
            usage: Usage::default(),
            started: false,
            text_started: false,
            openai_tools: HashMap::new(),
            anthropic_tools: HashMap::new(),
            anthropic_tool_order: Vec::new(),
            stop_reason: "end_turn".into(),
        }
    }

    pub fn usage(&self) -> &Usage {
        &self.usage
    }

    fn sse(event: Option<&str>, data: &Value) -> String {
        match event {
            Some(e) => format!("event: {}\ndata: {}\n\n", e, data),
            None => format!("data: {}\n\n", data),
        }
    }

    pub fn start_events(&mut self) -> Vec<String> {
        self.started = true;
        match (self.from, self.to) {
            (Protocol::OpenAi, ClientProtocol::Anthropic) => vec![
                Self::sse(
                    Some("message_start"),
                    &json!({
                        "type": "message_start",
                        "message": {
                            "id": "msg-lh", "type": "message", "role": "assistant",
                            "model": self.model, "content": [], "stop_reason": null,
                            "usage": {"input_tokens": 0, "output_tokens": 0}
                        }
                    }),
                ),
                Self::sse(
                    Some("content_block_start"),
                    &json!({
                        "type": "content_block_start", "index": 0,
                        "content_block": {"type": "text", "text": ""}
                    }),
                ),
            ],
            (Protocol::Anthropic, ClientProtocol::OpenAi) => vec![Self::sse(
                None,
                &json!({
                    "id": "chatcmpl-lh", "object": "chat.completion.chunk",
                    "model": self.model,
                    "choices": [{"index": 0, "delta": {"role": "assistant"}, "finish_reason": null}]
                }),
            )],
            _ => vec![],
        }
    }

    /// 输入为上游的一行 SSE data（不含 "data: " 前缀），输出下游 SSE 帧列表。
    pub fn translate_data(&mut self, data: &str) -> Vec<String> {
        if data.trim() == "[DONE]" {
            return vec![];
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return vec![];
        };
        let u = match (self.from, v.get("type").and_then(|x| x.as_str())) {
            (Protocol::Anthropic, Some("message_start")) => {
                let wrapped =
                    json!({"usage": v.pointer("/message/usage").cloned().unwrap_or(Value::Null)});
                extract_usage(&wrapped, self.from)
            }
            _ => extract_usage(&v, self.from),
        };
        self.usage = merge_usage(&self.usage, &u);

        match (self.from, self.to) {
            (Protocol::OpenAi, ClientProtocol::Anthropic) => self.openai_chunk(&v),
            (Protocol::Anthropic, ClientProtocol::OpenAi) => self.anthropic_chunk(&v),
            _ => vec![],
        }
    }

    fn openai_chunk(&mut self, v: &Value) -> Vec<String> {
        let mut out = Vec::new();
        let Some(ch) = v.pointer("/choices/0") else {
            return out;
        };
        if let Some(delta) = ch.get("delta") {
            if let Some(text) = delta.get("content").and_then(|x| x.as_str()) {
                if !text.is_empty() {
                    self.text_started = true;
                    out.push(Self::sse(
                        Some("content_block_delta"),
                        &json!({
                            "type": "content_block_delta", "index": 0,
                            "delta": {"type": "text_delta", "text": text}
                        }),
                    ));
                }
            }
            if let Some(calls) = delta.get("tool_calls").and_then(|x| x.as_array()) {
                self.stop_reason = "tool_use".into();
                for c in calls {
                    let idx = c.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                    let entry = self.openai_tools.entry(idx).or_insert_with(|| ToolAccum {
                        id: String::new(),
                        name: String::new(),
                        args: String::new(),
                    });
                    if let Some(id) = c.get("id").and_then(|x| x.as_str()) {
                        entry.id = id.to_string();
                    }
                    if let Some(name) = c.pointer("/function/name").and_then(|x| x.as_str()) {
                        entry.name.push_str(name);
                    }
                    if let Some(args) = c.pointer("/function/arguments").and_then(|x| x.as_str()) {
                        entry.args.push_str(args);
                    }
                }
            }
        }
        if let Some(finish) = ch.get("finish_reason").and_then(|x| x.as_str()) {
            if finish == "tool_calls" {
                self.stop_reason = "tool_use".into();
            }
        }
        out
    }

    fn anthropic_chunk(&mut self, v: &Value) -> Vec<String> {
        let mut out = Vec::new();
        match v.get("type").and_then(|x| x.as_str()) {
            Some("content_block_start") => {
                let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                if let Some(block) = v.get("content_block") {
                    if block.get("type").and_then(|x| x.as_str()) == Some("tool_use") {
                        self.anthropic_tool_order.push(idx);
                        self.anthropic_tools.insert(
                            idx,
                            ToolAccum {
                                id: block
                                    .get("id")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("call_lh")
                                    .into(),
                                name: block
                                    .get("name")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .into(),
                                args: String::new(),
                            },
                        );
                    }
                }
            }
            Some("content_block_delta") => {
                let delta = &v["delta"];
                match delta.get("type").and_then(|x| x.as_str()) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(|x| x.as_str()) {
                            self.text_started = true;
                            out.push(Self::sse(None, &json!({
                                "id": "chatcmpl-lh", "object": "chat.completion.chunk",
                                "model": self.model,
                                "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]
                            })));
                        }
                    }
                    // 上游思考过程（如智谱 glm-5.3-flash）实时以 reasoning_content 透出：
                    // 一是让客户端看到进展，二是避免长时间无字节输出被客户端判定为超时/断流
                    Some("thinking_delta") => {
                        if let Some(thinking) = delta.get("thinking").and_then(|x| x.as_str()) {
                            if !thinking.is_empty() {
                                out.push(Self::sse(None, &json!({
                                    "id": "chatcmpl-lh", "object": "chat.completion.chunk",
                                    "model": self.model,
                                    "choices": [{"index": 0, "delta": {"reasoning_content": thinking}, "finish_reason": null}]
                                })));
                            }
                        }
                    }
                    Some("input_json_delta") => {
                        let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                        if let Some(partial) = delta.get("partial_json").and_then(|x| x.as_str()) {
                            if let Some(entry) = self.anthropic_tools.get_mut(&idx) {
                                entry.args.push_str(partial);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some("message_delta") => {
                if let Some(r) = v.pointer("/delta/stop_reason").and_then(|x| x.as_str()) {
                    self.stop_reason = r.to_string();
                }
                let finish = if self.stop_reason == "tool_use" {
                    "tool_calls"
                } else {
                    "stop"
                };
                out.push(Self::sse(
                    None,
                    &json!({
                        "id": "chatcmpl-lh", "object": "chat.completion.chunk",
                        "model": self.model,
                        "choices": [{"index": 0, "delta": {}, "finish_reason": finish}]
                    }),
                ));
            }
            _ => {}
        }
        out
    }

    pub fn finish_events(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        match (self.from, self.to) {
            (Protocol::OpenAi, ClientProtocol::Anthropic) => {
                if self.text_started {
                    out.push(Self::sse(
                        Some("content_block_stop"),
                        &json!({
                            "type": "content_block_stop", "index": 0
                        }),
                    ));
                }
                let mut idx = if self.text_started { 1 } else { 0 };
                let mut keys: Vec<usize> = self.openai_tools.keys().copied().collect();
                keys.sort();
                for k in keys {
                    let Some(t) = self.openai_tools.remove(&k) else {
                        continue;
                    };
                    out.push(Self::sse(Some("content_block_start"), &json!({
                        "type": "content_block_start", "index": idx,
                        "content_block": {"type": "tool_use", "id": t.id, "name": t.name, "input": {}}
                    })));
                    out.push(Self::sse(
                        Some("content_block_delta"),
                        &json!({
                            "type": "content_block_delta", "index": idx,
                            "delta": {"type": "input_json_delta", "partial_json": t.args}
                        }),
                    ));
                    out.push(Self::sse(
                        Some("content_block_stop"),
                        &json!({
                            "type": "content_block_stop", "index": idx
                        }),
                    ));
                    idx += 1;
                }
                out.push(Self::sse(
                    Some("message_delta"),
                    &json!({
                        "type": "message_delta",
                        "delta": {"stop_reason": self.stop_reason},
                        "usage": {"output_tokens": self.usage.out_tokens}
                    }),
                ));
                out.push(Self::sse(
                    Some("message_stop"),
                    &json!({"type": "message_stop"}),
                ));
            }
            (Protocol::Anthropic, ClientProtocol::OpenAi) => {
                if !self.anthropic_tools.is_empty() {
                    let mut calls = Vec::new();
                    let order = self.anthropic_tool_order.clone();
                    for (i, idx) in order.into_iter().enumerate() {
                        if let Some(t) = self.anthropic_tools.remove(&idx) {
                            calls.push(json!({
                                "index": i,
                                "id": t.id, "type": "function",
                                "function": {"name": t.name, "arguments": if t.args.is_empty() { "{}".into() } else { t.args }}
                            }));
                        }
                    }
                    out.push(Self::sse(None, &json!({
                        "id": "chatcmpl-lh", "object": "chat.completion.chunk",
                        "model": self.model,
                        "choices": [{"index": 0, "delta": {"tool_calls": calls}, "finish_reason": "tool_calls"}]
                    })));
                }
                out.push("data: [DONE]\n\n".into());
            }
            _ => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_to_openai_roundtrip_basic() {
        let a = json!({
            "model": "claude-x", "max_tokens": 128,
            "system": "You are helpful",
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
        });
        let o = convert_request(&a, ClientProtocol::Anthropic, Protocol::OpenAi, "gpt-test");
        assert_eq!(o["model"], "gpt-test");
        assert_eq!(o["messages"][0]["role"], "system");
        assert_eq!(o["messages"][1]["content"], "hi");
    }

    #[test]
    fn response_conversion_usage() {
        let o = json!({
            "id": "c1", "model": "gpt-test",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5}
        });
        let a = convert_response(&o, Protocol::OpenAi, ClientProtocol::Anthropic);
        assert_eq!(a["type"], "message");
        assert_eq!(a["content"][0]["text"], "ok");
        assert_eq!(a["usage"]["input_tokens"], 10);
        assert_eq!(a["usage"]["output_tokens"], 5);
    }
}

#[cfg(test)]
mod thinking_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strips_thinking_blocks_only() {
        let mut body = json!({
            "model": "claude-x",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "hmm", "signature": "sig"},
                    {"type": "redacted_thinking", "data": "xxx"},
                    {"type": "text", "text": "hello"}
                ]},
                {"role": "user", "content": [{"type": "text", "text": "next"}]},
                {"role": "assistant", "content": [{"type": "thinking", "thinking": "only", "signature": "s"}]}
            ]
        });
        let n = strip_thinking_blocks(&mut body);
        assert_eq!(n, 3);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3, "empty-only message should be dropped");
        assert_eq!(msgs[1]["content"].as_array().unwrap().len(), 1);
        assert_eq!(msgs[1]["content"][0]["type"], "text");
    }

    #[test]
    fn strip_on_string_content_is_noop() {
        let mut body = json!({"messages": [{"role": "user", "content": "hi"}]});
        assert_eq!(strip_thinking_blocks(&mut body), 0);
        assert_eq!(body["messages"][0]["content"], "hi");
    }
}

#[cfg(test)]
mod thinking_stream_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn thinking_delta_becomes_reasoning_content_for_openai_client() {
        let mut t = SseTranslator::new(Protocol::Anthropic, ClientProtocol::OpenAi, "coder");
        let out = t.translate_data(
            &json!({
                "type": "content_block_delta", "index": 0,
                "delta": {"type": "thinking_delta", "thinking": "let me think"}
            })
            .to_string(),
        );
        assert_eq!(out.len(), 1);
        assert!(
            out[0].contains("\"reasoning_content\":\"let me think\""),
            "{}",
            out[0]
        );
        // 文本增量仍照常输出 content
        let out = t.translate_data(
            &json!({
                "type": "content_block_delta", "index": 1,
                "delta": {"type": "text_delta", "text": "42"}
            })
            .to_string(),
        );
        assert!(out[0].contains("\"content\":\"42\""), "{}", out[0]);
    }

    #[test]
    fn tool_calls_carry_index() {
        let mut t = SseTranslator::new(Protocol::Anthropic, ClientProtocol::OpenAi, "coder");
        t.translate_data(
            &json!({
                "type": "content_block_start", "index": 2,
                "content_block": {"type": "tool_use", "id": "call_1", "name": "noop", "input": {}}
            })
            .to_string(),
        );
        let ev = t.finish_events().join("");
        assert!(
            ev.contains("\"index\":0") && ev.contains("\"id\":\"call_1\""),
            "{}",
            ev
        );
    }
}

#[cfg(test)]
mod thinking_toggle_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn disable_thinking_overrides_existing_config() {
        let mut b = json!({"model": "glm", "thinking": {"type": "enabled", "budget_tokens": 1024}});
        force_disable_thinking(&mut b);
        assert_eq!(b["thinking"]["type"], "disabled");
        assert!(b["thinking"].get("budget_tokens").is_none());
        let mut c = json!({"model": "glm"});
        force_disable_thinking(&mut c);
        assert_eq!(c["thinking"], json!({"type": "disabled"}));
    }
}
