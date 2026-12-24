use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::AppError;

pub const DEFAULT_CONTEXT_WINDOW: u32 = 240_000;
pub const MAX_CONTEXT_WINDOW: u32 = 2_000_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmProfile {
    pub endpoint: String,
    pub api_key: String,
    pub model: String,
}

impl LlmProfile {
    pub fn base(&self) -> String {
        let trimmed = self.endpoint.trim().trim_end_matches('/');
        trimmed
            .strip_suffix("/chat/completions")
            .unwrap_or(trimmed)
            .to_string()
    }

    pub fn chat_url(&self) -> String {
        format!("{}/chat/completions", self.base())
    }

    pub fn models_url(&self) -> String {
        format!("{}/models", self.base())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub context_window: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtocolMessage {
    /// system | user | assistant | tool
    pub role: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
}

impl ProtocolMessage {
    pub fn new(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_string(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            reasoning: None,
        }
    }

    pub fn tool_result(call_id: &str, content: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.to_string()),
            reasoning: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModelReply {
    pub message: ProtocolMessage,
}

pub type DeltaSink = Arc<dyn Fn(&str) + Send + Sync>;

fn validate_context_window(value: u32) -> Result<u32, AppError> {
    if value == 0 || value > MAX_CONTEXT_WINDOW {
        return Err(AppError::Llm(format!(
            "окно контекста должно быть от 1 до {MAX_CONTEXT_WINDOW} токенов"
        )));
    }
    Ok(value)
}

pub fn pick_context_window(
    explicit: Option<u32>,
    from_catalog: Option<u32>,
) -> Result<u32, AppError> {
    match explicit.or(from_catalog) {
        Some(value) => validate_context_window(value),
        None => Ok(DEFAULT_CONTEXT_WINDOW),
    }
}

fn model_context_window(model: &Value) -> Option<u32> {
    const FIELDS: &[&str] = &[
        "context_window",
        "context_length",
        "max_context_tokens",
        "max_input_tokens",
        "max_model_len",
    ];
    for field in FIELDS {
        if let Some(value) = model.get(field).and_then(Value::as_u64) {
            if value > 0 && value <= u64::from(MAX_CONTEXT_WINDOW) {
                return Some(value as u32);
            }
        }
    }
    if let Some(value) = model
        .get("top_provider")
        .and_then(|v| v.get("context_length"))
        .and_then(Value::as_u64)
    {
        if value > 0 && value <= u64::from(MAX_CONTEXT_WINDOW) {
            return Some(value as u32);
        }
    }
    None
}

fn short_error(text: &str) -> String {
    let cleaned = text.trim().replace('\n', " ");
    cleaned.chars().take(300).collect()
}

fn auth_headers(profile: &LlmProfile, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    let mut request = builder.header("Content-Type", "application/json");
    if !profile.api_key.trim().is_empty() {
        request = request.header(
            "Authorization",
            format!("Bearer {}", profile.api_key.trim()),
        );
    }
    request
}

fn http_client(timeout_secs: u64) -> Result<reqwest::Client, AppError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| AppError::Llm(format!("HTTP-клиент модели не создан: {e}")))
}

pub async fn list_models(profile: &LlmProfile) -> Result<Vec<ModelInfo>, AppError> {
    if profile.endpoint.trim().is_empty() {
        return Err(AppError::Llm("укажите API endpoint модели".into()));
    }
    let client = http_client(30)?;
    let request = auth_headers(profile, client.get(profile.models_url()));
    let response = request
        .send()
        .await
        .map_err(|e| AppError::Llm(format!("провайдер моделей недоступен: {e}")))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if matches!(status.as_u16(), 404 | 405 | 501) {
        return Ok(Vec::new());
    }
    if !status.is_success() {
        return Err(AppError::Llm(format!(
            "список моделей: HTTP {} — {}",
            status.as_u16(),
            short_error(&text)
        )));
    }
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Ok(Vec::new());
    };
    let Some(items) = value.get("data").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut models: Vec<ModelInfo> = items
        .iter()
        .filter_map(|model| {
            let id = model.get("id")?.as_str()?.to_string();
            Some(ModelInfo {
                id,
                context_window: model_context_window(model),
            })
        })
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(models)
}

fn to_openai_messages(messages: &[ProtocolMessage]) -> Vec<Value> {
    let mut out = Vec::new();
    for message in messages {
        let mut object = serde_json::Map::new();
        object.insert("role".into(), Value::String(message.role.clone()));
        match message.role.as_str() {
            "assistant" => {
                if !message.content.is_empty() {
                    object.insert("content".into(), Value::String(message.content.clone()));
                } else {
                    object.insert("content".into(), Value::Null);
                }
                if !message.tool_calls.is_empty() {
                    let calls: Vec<Value> = message
                        .tool_calls
                        .iter()
                        .map(|call| {
                            json!({
                                "id": call.id,
                                "type": "function",
                                "function": {
                                    "name": call.name,
                                    "arguments": serde_json::to_string(&call.arguments).unwrap_or_else(|_| "{}".into())
                                }
                            })
                        })
                        .collect();
                    object.insert("tool_calls".into(), Value::Array(calls));
                }
                if let Some(reasoning) = &message.reasoning {
                    if !reasoning.is_empty() {
                        object.insert("reasoning_content".into(), Value::String(reasoning.clone()));
                    }
                }
            }
            "tool" => {
                object.insert("content".into(), Value::String(message.content.clone()));
                if message.content.trim().is_empty() {
                    object.insert("content".into(), Value::String("(пустой результат)".into()));
                }
                if let Some(call_id) = &message.tool_call_id {
                    object.insert("tool_call_id".into(), Value::String(call_id.clone()));
                }
            }
            _ => {
                object.insert("content".into(), Value::String(message.content.clone()));
            }
        }
        out.push(Value::Object(object));
    }
    out
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

fn tool_schema_json(name: &str, description: &str, parameters: &Value) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": parameters
        }
    })
}

pub async fn chat(
    profile: &LlmProfile,
    messages: &[ProtocolMessage],
    tools: &[(String, String, Value)],
    max_tokens: Option<u32>,
    on_delta: Option<&DeltaSink>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<ModelReply, AppError> {
    if profile.endpoint.trim().is_empty() {
        return Err(AppError::Llm("подключение модели не настроено".into()));
    }
    if profile.model.trim().is_empty() {
        return Err(AppError::Llm("не выбрана модель".into()));
    }
    let mut body = serde_json::Map::new();
    body.insert("model".into(), Value::String(profile.model.clone()));
    body.insert(
        "messages".into(),
        Value::Array(to_openai_messages(messages)),
    );
    body.insert("stream".into(), Value::Bool(true));
    if let Some(max_tokens) = max_tokens {
        body.insert("max_tokens".into(), Value::Number(max_tokens.into()));
    }
    if !tools.is_empty() {
        let schemas: Vec<Value> = tools
            .iter()
            .map(|(name, description, schema)| tool_schema_json(name, description, schema))
            .collect();
        body.insert("tools".into(), Value::Array(schemas));
        body.insert("tool_choice".into(), Value::String("auto".into()));
    }
    let body_value = Value::Object(body);
    let client = http_client(600)?;

    let mut attempt = 0;
    loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(AppError::Cancelled);
        }
        attempt += 1;
        let request = auth_headers(
            profile,
            client.post(profile.chat_url()).body(body_value.to_string()),
        );
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                if attempt < 3 {
                    tokio::time::sleep(Duration::from_millis(800 * attempt)).await;
                    continue;
                }
                return Err(AppError::Llm(format!("модель недоступна: {error}")));
            }
        };
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            let code = status.as_u16();
            if (code == 429 || code >= 500) && attempt < 3 {
                tokio::time::sleep(Duration::from_millis(1000 * attempt)).await;
                continue;
            }
            let hint = match code {
                401 | 403 => "проверьте API key и доступ к модели",
                404 => "проверьте endpoint и идентификатор модели",
                _ => "",
            };
            return Err(AppError::Llm(format!(
                "модель вернула HTTP {code}{}: {}",
                if hint.is_empty() {
                    String::new()
                } else {
                    format!(" ({hint})")
                },
                short_error(&text)
            )));
        }
        let stream_response = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .map(|value| value.to_lowercase().contains("event-stream"))
            .unwrap_or(false);
        if !stream_response {
            let text = response
                .text()
                .await
                .map_err(|e| AppError::Llm(format!("чтение ответа: {e}")))?;
            return parse_non_stream_reply(&text);
        }
        return read_stream(response, on_delta, cancel).await;
    }
}

fn parse_non_stream_reply(text: &str) -> Result<ModelReply, AppError> {
    let value: Value = serde_json::from_str(text)
        .map_err(|e| AppError::Llm(format!("ответ модели не JSON: {e}")))?;
    let choice = value.get("choices").and_then(|c| c.get(0)).ok_or_else(|| {
        AppError::Llm(format!(
            "в ответе модели нет choices: {}",
            short_error(text)
        ))
    })?;
    let message = choice.get("message").cloned().unwrap_or_else(|| json!({}));
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let reasoning = message
        .get("reasoning_content")
        .or_else(|| message.get("reasoning"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut tool_calls = Vec::new();
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for (index, call) in calls.iter().enumerate() {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_{index}"));
            let name = call
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                continue;
            }
            let raw_args = call
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let arguments =
                serde_json::from_str(raw_args).unwrap_or_else(|_| json!({ "_raw": raw_args }));
            tool_calls.push(ToolCall {
                id,
                name,
                arguments,
            });
        }
    }
    Ok(ModelReply {
        message: ProtocolMessage {
            role: "assistant".into(),
            content,
            tool_calls,
            tool_call_id: None,
            reasoning,
        },
    })
}

async fn read_stream(
    response: reqwest::Response,
    on_delta: Option<&DeltaSink>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<ModelReply, AppError> {
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls: BTreeMap<usize, PartialCall> = BTreeMap::new();

    while let Some(chunk) = stream.next().await {
        if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(AppError::Cancelled);
        }
        let chunk = chunk.map_err(|e| AppError::Llm(format!("поток модели оборван: {e}")))?;
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(position) = buffer.find('\n') {
            let line = buffer[..position].trim().to_string();
            buffer.drain(..=position);
            let Some(payload) = line.strip_prefix("data:") else {
                continue;
            };
            let payload = payload.trim();
            if payload.is_empty() {
                continue;
            }
            if payload == "[DONE]" {
                return finish_reply(content, reasoning, calls);
            }
            let Ok(value) = serde_json::from_str::<Value>(payload) else {
                continue;
            };
            if let Some(error) = value.get("error") {
                return Err(AppError::Llm(format!(
                    "ошибка провайдера: {}",
                    short_error(&error.to_string())
                )));
            }
            let Some(choice) = value.get("choices").and_then(|c| c.get(0)) else {
                continue;
            };
            let delta = choice.get("delta").or_else(|| choice.get("message"));
            let Some(delta) = delta else {
                continue;
            };
            if let Some(text) = delta.get("content").and_then(Value::as_str) {
                if !text.is_empty() {
                    content.push_str(text);
                    if let Some(sink) = on_delta {
                        sink(text);
                    }
                }
            }
            if let Some(text) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(Value::as_str)
            {
                reasoning.push_str(text);
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for (fallback_index, call) in tool_calls.iter().enumerate() {
                    let index = call
                        .get("index")
                        .and_then(Value::as_u64)
                        .map(|v| v as usize)
                        .unwrap_or(fallback_index);
                    let entry = calls.entry(index).or_default();
                    if let Some(id) = call.get("id").and_then(Value::as_str) {
                        if !id.is_empty() {
                            entry.id = id.to_string();
                        }
                    }
                    if let Some(function) = call.get("function") {
                        if let Some(name) = function.get("name").and_then(Value::as_str) {
                            entry.name.push_str(name);
                        }
                        if let Some(args) = function.get("arguments") {
                            if let Some(args) = args.as_str() {
                                entry.arguments.push_str(args);
                            } else if !args.is_null() {
                                entry.arguments.push_str(&args.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    finish_reply(content, reasoning, calls)
}

fn finish_reply(
    content: String,
    reasoning: String,
    calls: BTreeMap<usize, PartialCall>,
) -> Result<ModelReply, AppError> {
    let mut tool_calls = Vec::new();
    for (index, call) in calls {
        if call.name.is_empty() {
            continue;
        }
        let id = if call.id.is_empty() {
            format!("call_{index}")
        } else {
            call.id
        };
        let raw = call.arguments.trim();
        let arguments = if raw.is_empty() {
            json!({})
        } else {
            serde_json::from_str(raw).unwrap_or_else(|_| json!({ "_raw": raw }))
        };
        tool_calls.push(ToolCall {
            id,
            name: call.name,
            arguments,
        });
    }
    Ok(ModelReply {
        message: ProtocolMessage {
            role: "assistant".into(),
            content,
            tool_calls,
            tool_call_id: None,
            reasoning: if reasoning.is_empty() {
                None
            } else {
                Some(reasoning)
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_window_fallback_and_validation() {
        assert_eq!(
            pick_context_window(None, None).unwrap(),
            DEFAULT_CONTEXT_WINDOW
        );
        assert_eq!(pick_context_window(Some(128_000), None).unwrap(), 128_000);
        assert_eq!(pick_context_window(None, Some(64_000)).unwrap(), 64_000);
        assert!(pick_context_window(Some(0), None).is_err());
        assert!(pick_context_window(Some(MAX_CONTEXT_WINDOW + 1), None).is_err());
    }

    #[test]
    fn model_context_detection() {
        let model = json!({"id": "x", "context_length": 128000});
        assert_eq!(model_context_window(&model), Some(128_000));
        let model = json!({"id": "y", "top_provider": {"context_length": 200000}});
        assert_eq!(model_context_window(&model), Some(200_000));
        let model = json!({"id": "z"});
        assert_eq!(model_context_window(&model), None);
    }

    #[test]
    fn chat_url_and_base() {
        let profile = LlmProfile {
            endpoint: "https://api.example.com/v1/".into(),
            api_key: "k".into(),
            model: "m".into(),
        };
        assert_eq!(
            profile.chat_url(),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(profile.models_url(), "https://api.example.com/v1/models");
        let profile2 = LlmProfile {
            endpoint: "https://api.example.com/v1/chat/completions".into(),
            api_key: String::new(),
            model: "m".into(),
        };
        assert_eq!(
            profile2.chat_url(),
            "https://api.example.com/v1/chat/completions"
        );
    }

    #[test]
    fn non_stream_reply_parses_tool_calls() {
        let raw = json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "c1",
                        "type": "function",
                        "function": {"name": "web_fetch", "arguments": "{\"url\":\"https://example.com\"}"}
                    }]
                }
            }]
        })
        .to_string();
        let reply = parse_non_stream_reply(&raw).unwrap();
        assert_eq!(reply.message.tool_calls.len(), 1);
        assert_eq!(reply.message.tool_calls[0].name, "web_fetch");
        assert_eq!(
            reply.message.tool_calls[0].arguments["url"],
            "https://example.com"
        );
    }
}
