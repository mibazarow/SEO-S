use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use headless_chrome::protocol::cdp::Page;
use headless_chrome::{Browser, LaunchOptions};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::AppError;

static BROWSER_PATH: OnceLock<PathBuf> = OnceLock::new();

pub fn set_browser_path(path: PathBuf) {
    let _ = BROWSER_PATH.set(path);
}

fn candidate_paths() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(path) = std::env::var("SEO_S_CHROME") {
        if !path.trim().is_empty() {
            candidates.push(PathBuf::from(path));
        }
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from(
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        ));
        candidates.push(PathBuf::from(
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ));
        candidates.push(PathBuf::from(
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ));
    }
    #[cfg(target_os = "windows")]
    {
        candidates.push(PathBuf::from(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        ));
        candidates.push(PathBuf::from(
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ));
        candidates.push(PathBuf::from(
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        ));
    }
    #[cfg(target_os = "linux")]
    {
        for bin in [
            "google-chrome",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
        ] {
            if let Ok(output) = std::process::Command::new("which").arg(bin).output() {
                if output.status.success() {
                    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    if !path.is_empty() {
                        candidates.push(PathBuf::from(path));
                    }
                }
            }
        }
    }
    // Ресурс из поставки (dev-путь от src-tauri).
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let resources = manifest.join("resources/browser");
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    candidates.push(resources.join("chrome-headless-shell-mac-arm64/chrome-headless-shell"));
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    candidates.push(resources.join("chrome-headless-shell-mac-x64/chrome-headless-shell"));
    #[cfg(target_os = "windows")]
    candidates.push(resources.join("chrome-headless-shell-win64/chrome-headless-shell.exe"));
    #[cfg(target_os = "linux")]
    candidates.push(resources.join("chrome-headless-shell-linux64/chrome-headless-shell"));
    candidates
}

pub fn browser_path() -> Option<PathBuf> {
    if let Some(path) = BROWSER_PATH.get() {
        if path.is_file() {
            return Some(path.clone());
        }
    }
    candidate_paths().into_iter().find(|path| path.is_file())
}

pub fn browser_available() -> bool {
    browser_path().is_some()
}

fn launch() -> Result<Browser, AppError> {
    let path = browser_path().ok_or_else(|| {
        AppError::Tool("Chromium не найден: положите chrome-headless-shell в resources/browser или установите Chrome".into())
    })?;
    let args: Vec<&std::ffi::OsStr> = vec![
        std::ffi::OsStr::new("--disable-gpu"),
        std::ffi::OsStr::new("--no-sandbox"),
        std::ffi::OsStr::new("--disable-dev-shm-usage"),
    ];
    let options = LaunchOptions {
        headless: true,
        path: Some(path),
        args,
        ..Default::default()
    };
    Browser::new(options).map_err(|e| AppError::Tool(format!("Chrome не запускается: {e}")))
}

fn navigate(
    browser: &Browser,
    url: &str,
) -> Result<std::sync::Arc<headless_chrome::Tab>, AppError> {
    let parsed = crate::net::validate_url(url)?;
    let tab = browser
        .new_tab()
        .map_err(|e| AppError::Tool(format!("вкладка не создана: {e}")))?;
    tab.navigate_to(parsed.as_str())
        .map_err(|e| AppError::Tool(format!("переход не удался: {e}")))?;
    tab.wait_until_navigated()
        .map_err(|e| AppError::Tool(format!("страница не загрузилась: {e}")))?;
    std::thread::sleep(Duration::from_millis(250));
    Ok(tab)
}

fn remote_value(value: &headless_chrome::protocol::cdp::Runtime::RemoteObject) -> Value {
    if let Some(value) = &value.value {
        return value.clone();
    }
    if let Some(description) = &value.description {
        return Value::String(description.clone());
    }
    Value::Null
}

fn page_status(tab: &headless_chrome::Tab) -> u16 {
    tab.evaluate(
        "(() => { const n = performance.getEntriesByType('navigation')[0]; return (n && n.responseStatus) || 0; })()",
        false,
    )
    .ok()
    .and_then(|result| result.value)
    .and_then(|value| value.as_u64())
    .unwrap_or(0)
    .min(u16::MAX as u64) as u16
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserPage {
    pub url: String,
    pub title: Option<String>,
    pub status: u16,
    pub html: Option<String>,
    pub text: Option<String>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserScreenshot {
    pub url: String,
    pub title: Option<String>,
    pub path: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserMetrics {
    pub url: String,
    pub data: Value,
}

pub fn fetch_page(
    url: &str,
    selector: Option<&str>,
    want_html: bool,
) -> Result<BrowserPage, AppError> {
    let browser = launch()?;
    let tab = navigate(&browser, url)?;
    let title = tab.get_title().ok();
    let status = page_status(&tab);
    let html = if want_html || selector.is_some() {
        Some(
            tab.get_content()
                .map_err(|e| AppError::Tool(format!("HTML не получен: {e}")))?,
        )
    } else {
        None
    };
    let (text, warning) = if let Some(selector) = selector {
        match tab.find_element(selector) {
            Ok(element) => (
                Some(
                    element
                        .get_inner_text()
                        .map_err(|e| AppError::Tool(format!("текст не получен: {e}")))?,
                ),
                None,
            ),
            Err(_) => {
                let body = tab
                    .find_element("body")
                    .ok()
                    .and_then(|body| body.get_inner_text().ok())
                    .map(|text| text.chars().take(20_000).collect::<String>());
                (
                    body,
                    Some(format!(
                        "селектор {selector} не найден; возвращён текст body"
                    )),
                )
            }
        }
    } else {
        let body = tab
            .find_element("body")
            .ok()
            .and_then(|body| body.get_inner_text().ok())
            .map(|text| text.chars().take(20_000).collect::<String>());
        (body, None)
    };
    Ok(BrowserPage {
        url: url.to_string(),
        title,
        status,
        html,
        text,
        warning,
    })
}

pub fn screenshot(
    url: &str,
    target: &Path,
    full_page: bool,
) -> Result<BrowserScreenshot, AppError> {
    let browser = launch()?;
    let tab = navigate(&browser, url)?;
    let png = tab
        .capture_screenshot(
            Page::CaptureScreenshotFormatOption::Png,
            None,
            None,
            full_page,
        )
        .map_err(|e| AppError::Tool(format!("скриншот не получен: {e}")))?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(target, &png)?;
    Ok(BrowserScreenshot {
        url: url.to_string(),
        title: tab.get_title().ok(),
        path: target.to_string_lossy().to_string(),
        bytes: png.len() as u64,
    })
}

pub fn metrics(url: &str) -> Result<BrowserMetrics, AppError> {
    let browser = launch()?;
    let tab = navigate(&browser, url)?;
    let script = "(() => { const n = performance.getEntriesByType('navigation')[0] || {}; const res = performance.getEntriesByType('resource'); return JSON.stringify({ ttfb_ms: Math.round(n.responseStart || 0), dom_content_loaded_ms: Math.round(n.domContentLoadedEventEnd || 0), load_ms: Math.round(n.loadEventEnd || 0), resources: res.length, transfer_size: res.reduce((s, r) => s + (r.transferSize || 0), 0), dom_nodes: document.getElementsByTagName('*').length, images: document.images.length, scripts: document.scripts.length, title: document.title, lang: document.documentElement.lang, viewport: !!document.querySelector('meta[name=viewport]') }); })()";
    let result = tab
        .evaluate(script, true)
        .map_err(|e| AppError::Tool(format!("замер не выполнен: {e}")))?;
    let raw = remote_value(&result);
    let text = raw.as_str().unwrap_or("{}");
    let data: Value =
        serde_json::from_str(text).unwrap_or_else(|_| serde_json::json!({ "raw": text }));
    Ok(BrowserMetrics {
        url: url.to_string(),
        data,
    })
}

/// Рендерит произвольный HTML в PDF через тот же headless Chrome.
pub fn html_to_pdf(html: &str) -> Result<Vec<u8>, AppError> {
    let browser = launch()?;
    let tab = browser
        .new_tab()
        .map_err(|e| AppError::Tool(format!("вкладка не создана: {e}")))?;
    let script = format!(
        "document.open(); document.write({}); document.close();",
        serde_json::to_string(html)?
    );
    tab.evaluate(&script, true)
        .map_err(|e| AppError::Tool(format!("HTML не загружен: {e}")))?;
    std::thread::sleep(Duration::from_millis(300));
    let options = headless_chrome::types::PrintToPdfOptions {
        paper_width: Some(8.27),
        paper_height: Some(11.69),
        print_background: Some(true),
        prefer_css_page_size: Some(true),
        ..Default::default()
    };
    tab.print_to_pdf(Some(options))
        .map_err(|e| AppError::Tool(format!("PDF не создан: {e}")))
}
