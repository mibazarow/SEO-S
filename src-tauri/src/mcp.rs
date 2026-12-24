use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::AppError;
use crate::workspace::Workarea;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

pub struct StdioMcp {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<String>,
    next_id: i64,
}

impl StdioMcp {
    pub fn start_with_env(
        command: &str,
        args: &[String],
        envs: &[(String, String)],
    ) -> Result<Self, AppError> {
        let mut process = Command::new(command);
        process
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (key, value) in envs {
            process.env(key, value);
        }
        let mut child = process
            .spawn()
            .map_err(|e| AppError::Tool(format!("MCP-сервер {command} не запущен: {e}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AppError::Tool("MCP: нет stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AppError::Tool("MCP: нет stdout".into()))?;
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::Builder::new()
            .name("seo-s-mcp-reader".into())
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    match line {
                        Ok(line) => {
                            if tx.send(line).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
            .ok();
        let mut client = Self {
            child,
            stdin,
            rx,
            next_id: 1,
        };
        client.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "SEO-S", "version": env!("CARGO_PKG_VERSION") }
            }),
        )?;
        client.notify("notifications/initialized", json!({}))?;
        Ok(client)
    }

    fn send_line(&mut self, value: &Value) -> Result<(), AppError> {
        let line = serde_json::to_string(value)?;
        writeln!(self.stdin, "{line}").map_err(|e| AppError::Tool(format!("MCP запись: {e}")))?;
        self.stdin
            .flush()
            .map_err(|e| AppError::Tool(format!("MCP flush: {e}")))?;
        Ok(())
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), AppError> {
        self.send_line(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, AppError> {
        let id = self.next_id;
        self.next_id += 1;
        self.send_line(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        loop {
            let remaining = deadline
                .checked_duration_since(std::time::Instant::now())
                .unwrap_or_default();
            if remaining.is_zero() {
                return Err(AppError::Tool(format!("MCP {method}: таймаут")));
            }
            let line = self
                .rx
                .recv_timeout(remaining)
                .map_err(|_| AppError::Tool(format!("MCP {method}: таймаут")))?;
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("id").and_then(Value::as_i64) != Some(id) {
                continue;
            }
            if let Some(error) = value.get("error") {
                return Err(AppError::Tool(format!(
                    "MCP {method}: {}",
                    error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("ошибка")
                )));
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    pub fn list_tools(&mut self) -> Result<Vec<McpToolInfo>, AppError> {
        let result = self.request("tools/list", json!({}))?;
        let tools = result
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(tools
            .into_iter()
            .map(|tool| McpToolInfo {
                name: tool
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                description: tool
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                input_schema: tool
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"})),
            })
            .collect())
    }
}

impl Drop for StdioMcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

static SCRAPLING_PATH: OnceLock<PathBuf> = OnceLock::new();
static SCRAPLING_BROWSERS_PATH: OnceLock<PathBuf> = OnceLock::new();

pub fn set_scrapling_path(path: PathBuf) {
    let _ = SCRAPLING_PATH.set(path);
}

pub fn set_scrapling_browsers_path(path: PathBuf) {
    let _ = SCRAPLING_BROWSERS_PATH.set(path);
}

pub fn scrapling_browsers_path() -> Option<PathBuf> {
    if let Some(path) = SCRAPLING_BROWSERS_PATH.get() {
        if path.is_dir() {
            return Some(path.clone());
        }
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/scrapling/browsers");
    dev.is_dir().then_some(dev)
}

pub fn scrapling_path(workarea: &Workarea) -> Option<PathBuf> {
    if let Ok(settings) = workarea.load_settings() {
        if let Some(path) = settings.scrapling_path {
            let path = PathBuf::from(path);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    if let Ok(path) = std::env::var("SEO_S_SCRAPLING_MCP") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(path) = SCRAPLING_PATH.get() {
        if path.is_file() {
            return Some(path.clone());
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let bundled = manifest.join("resources/scrapling");
    for name in ["scrapling-mcp", "scrapling-mcp.exe"] {
        let candidate = bundled.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Ok(output) = std::process::Command::new("which")
        .arg("scrapling-mcp")
        .output()
    {
        if output.status.success() {
            let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn start_scrapling(path: &Path) -> Result<StdioMcp, AppError> {
    let mut envs = Vec::new();
    if let Some(browsers) = scrapling_browsers_path() {
        envs.push((
            "PLAYWRIGHT_BROWSERS_PATH".to_string(),
            browsers.to_string_lossy().to_string(),
        ));
    }
    StdioMcp::start_with_env(&path.to_string_lossy(), &[], &envs)
}

pub struct McpManager {
    scrapling: Mutex<Option<StdioMcp>>,
}

impl McpManager {
    pub fn new() -> Self {
        Self {
            scrapling: Mutex::new(None),
        }
    }

    pub fn scrapling_request(
        &self,
        workarea: &Workarea,
        method: &str,
        params: Value,
    ) -> Result<Value, AppError> {
        let mut guard = self
            .scrapling
            .lock()
            .map_err(|_| AppError::Tool("MCP Scrapling заблокирован".into()))?;
        if guard.is_none() {
            let path = scrapling_path(workarea).ok_or_else(|| {
                AppError::Tool(
                    "встроенный MCP Scrapling не найден: положите sidecar в resources/scrapling или укажите путь в настройках".into(),
                )
            })?;
            let client = start_scrapling(&path)?;
            *guard = Some(client);
        }
        let client = guard
            .as_mut()
            .ok_or_else(|| AppError::Tool("MCP Scrapling не запущен".into()))?;
        let result = client.request(method, params);
        if result.is_err() {
            // При сбое перезапустим клиент при следующем вызове.
            *guard = None;
        }
        result
    }

    pub fn scrapling_tools(&self, workarea: &Workarea) -> Result<Vec<McpToolInfo>, AppError> {
        let mut guard = self
            .scrapling
            .lock()
            .map_err(|_| AppError::Tool("MCP Scrapling заблокирован".into()))?;
        if guard.is_none() {
            let path = scrapling_path(workarea)
                .ok_or_else(|| AppError::Tool("встроенный MCP Scrapling не найден".into()))?;
            *guard = Some(start_scrapling(&path)?);
        }
        guard
            .as_mut()
            .ok_or_else(|| AppError::Tool("MCP Scrapling не запущен".into()))?
            .list_tools()
    }

    pub fn scrapling_call(
        &self,
        workarea: &Workarea,
        name: &str,
        arguments: Value,
    ) -> Result<Value, AppError> {
        let result = self.scrapling_request(
            workarea,
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )?;
        Ok(result)
    }
}

impl Default for McpManager {
    fn default() -> Self {
        Self::new()
    }
}

pub fn mcp_result_text(result: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(items) = result.get("content").and_then(Value::as_array) {
        for item in items {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                parts.push(text.to_string());
            }
        }
    }
    if parts.is_empty() {
        serde_json::to_string_pretty(result).unwrap_or_default()
    } else {
        parts.join("\n")
    }
}

/// Запасной путь для защищённых сайтов: пробуем Scrapling MCP.
pub fn scrapling_fetch_once(
    manager: &McpManager,
    workarea: &Workarea,
    url: &str,
) -> Result<String, AppError> {
    let arguments = json!({
        "url": url,
        "solve_cloudflare": true,
        "extraction_type": "html",
        "main_content_only": false,
        "timeout": 45000
    });
    let result = manager.scrapling_call(workarea, "browser_fetch_once", arguments)?;
    let text = mcp_result_text(&result);
    if text.trim().is_empty() {
        return Err(AppError::Tool("Scrapling вернул пустой результат".into()));
    }
    Ok(text)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserMcpServer {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

pub fn user_servers(workarea: &Workarea) -> Vec<UserMcpServer> {
    let path = workarea.config_dir().join("mcp.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    if let Some(array) = value.as_array() {
        return serde_json::from_value(Value::Array(array.clone())).unwrap_or_default();
    }
    value
        .get("servers")
        .and_then(|v| serde_json::from_value::<Vec<UserMcpServer>>(v.clone()).ok())
        .unwrap_or_default()
}

pub async fn http_mcp_request(
    server: &UserMcpServer,
    method: &str,
    params: Value,
) -> Result<Value, AppError> {
    let url = crate::net::validate_url(&server.url)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| AppError::Tool(format!("MCP HTTP-клиент: {e}")))?;
    let mut request = client
        .post(url)
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }));
    for (key, value) in &server.headers {
        request = request.header(key, value);
    }
    let response = request
        .send()
        .await
        .map_err(|e| AppError::Tool(format!("MCP {}: {e}", server.name)))?;
    let text = response.text().await.unwrap_or_default();
    if let Ok(value) = serde_json::from_str::<Value>(&text) {
        if let Some(error) = value.get("error") {
            return Err(AppError::Tool(format!(
                "MCP {}: {}",
                server.name,
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("ошибка")
            )));
        }
        return Ok(value.get("result").cloned().unwrap_or(Value::Null));
    }
    // Streamable HTTP может ответить SSE-потоком.
    for line in text.lines() {
        if let Some(data) = line.trim().strip_prefix("data:") {
            if let Ok(value) = serde_json::from_str::<Value>(data.trim()) {
                if value.get("error").is_some() {
                    return Err(AppError::Tool(format!("MCP {}: ошибка", server.name)));
                }
                return Ok(value.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }
    Err(AppError::Tool(format!(
        "MCP {}: неожиданный ответ: {}",
        server.name,
        text.chars().take(200).collect::<String>()
    )))
}

pub fn find_server(workarea: &Workarea, name: &str) -> Option<UserMcpServer> {
    user_servers(workarea)
        .into_iter()
        .find(|server| server.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[ignore]
    #[test]
    fn live_scrapling_lists_tools() {
        let dir = std::env::temp_dir().join(format!("seo-s-mcp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let wa = Workarea::at(dir.clone());
        wa.ensure().unwrap();
        let path = scrapling_path(&wa).expect("Scrapling MCP должен быть найден");
        println!("scrapling: {}", path.display());
        let manager = McpManager::new();
        let tools = manager.scrapling_tools(&wa).expect("tools/list");
        println!("tools: {}", tools.len());
        assert!(tools.len() >= 10);
        assert!(tools.iter().any(|tool| tool.name == "make_request"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
