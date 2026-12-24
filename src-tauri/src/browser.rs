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
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut args: Vec<&std::ffi::OsStr> = vec![
        std::ffi::OsStr::new("--disable-gpu"),
        std::ffi::OsStr::new("--disable-dev-shm-usage"),
    ];
    #[cfg(target_os = "linux")]
    args.push(std::ffi::OsStr::new("--no-sandbox"));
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

const VITALS_SCRIPT: &str = r#"
window.__seoSVitals = { lcp: 0, cls: 0, tbt: 0, longTasks: 0 };
try {
  new PerformanceObserver(function(list) {
    list.getEntries().forEach(function(entry) {
      if (entry.startTime && entry.startTime > window.__seoSVitals.lcp) window.__seoSVitals.lcp = entry.startTime;
    });
  }).observe({ type: 'largest-contentful-paint', buffered: true });
} catch (e) {}
try {
  new PerformanceObserver(function(list) {
    list.getEntries().forEach(function(entry) {
      if (!entry.hadRecentInput && entry.value) window.__seoSVitals.cls += entry.value;
    });
  }).observe({ type: 'layout-shift', buffered: true });
} catch (e) {}
try {
  new PerformanceObserver(function(list) {
    list.getEntries().forEach(function(entry) {
      var duration = entry.duration || 0;
      if (duration > 50) {
        window.__seoSVitals.tbt += duration - 50;
        window.__seoSVitals.longTasks += 1;
      }
    });
  }).observe({ type: 'longtask', buffered: true });
} catch (e) {}
"#;

pub fn metrics(url: &str) -> Result<BrowserMetrics, AppError> {
    let browser = launch()?;
    let tab = browser
        .new_tab()
        .map_err(|e| AppError::Tool(format!("вкладка не создана: {e}")))?;
    tab.call_method(Page::AddScriptToEvaluateOnNewDocument {
        source: VITALS_SCRIPT.to_string(),
        world_name: None,
        include_command_line_api: Some(false),
        run_immediately: Some(true),
    })
    .map_err(|e| AppError::Tool(format!("скрипт метрик не добавлен: {e}")))?;
    let parsed = crate::net::validate_url(url)?;
    tab.navigate_to(parsed.as_str())
        .map_err(|e| AppError::Tool(format!("переход не удался: {e}")))?;
    tab.wait_until_navigated()
        .map_err(|e| AppError::Tool(format!("страница не загрузилась: {e}")))?;
    std::thread::sleep(Duration::from_millis(700));
    let script = "(() => { const n = performance.getEntriesByType('navigation')[0] || {}; const res = performance.getEntriesByType('resource'); const paints = performance.getEntriesByType('paint'); const v = window.__seoSVitals || {}; const paint = (name) => { const p = paints.find((item) => item.name === name); return p ? Math.round(p.startTime) : null; }; return JSON.stringify({ ttfb_ms: Math.round(n.responseStart || 0), first_paint_ms: paint('first-paint'), fcp_ms: paint('first-contentful-paint'), lcp_ms: Math.round(v.lcp || 0), cls: Math.round((v.cls || 0) * 10000) / 10000, tbt_ms: Math.round(v.tbt || 0), long_tasks: v.longTasks || 0, inp_ms: null, lab: true, dom_interactive_ms: Math.round(n.domInteractive || 0), dom_content_loaded_ms: Math.round(n.domContentLoadedEventEnd || 0), load_ms: Math.round(n.loadEventEnd || 0), resources: res.length, transfer_size: res.reduce((s, r) => s + (r.transferSize || 0), 0), dom_nodes: document.getElementsByTagName('*').length, images: document.images.length, scripts: document.scripts.length, title: document.title, lang: document.documentElement.lang, viewport: !!document.querySelector('meta[name=viewport]') }); })()";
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
fn render_pdf(
    html: &str,
    options: headless_chrome::types::PrintToPdfOptions,
) -> Result<Vec<u8>, AppError> {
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
    tab.print_to_pdf(Some(options))
        .map_err(|e| AppError::Tool(format!("PDF не создан: {e}")))
}

pub fn html_to_pdf(html: &str) -> Result<Vec<u8>, AppError> {
    render_pdf(
        html,
        headless_chrome::types::PrintToPdfOptions {
            paper_width: Some(8.27),
            paper_height: Some(11.69),
            print_background: Some(true),
            prefer_css_page_size: Some(true),
            ..Default::default()
        },
    )
}

/// PDF с верхним и нижним колонтитулом на каждой странице (для отчётов аудита).
pub fn html_to_pdf_with_header_footer(
    html: &str,
    header: &str,
    footer: &str,
) -> Result<Vec<u8>, AppError> {
    render_pdf(
        html,
        headless_chrome::types::PrintToPdfOptions {
            paper_width: Some(8.27),
            paper_height: Some(11.69),
            margin_top: Some(0.55),
            margin_bottom: Some(0.55),
            margin_left: Some(0.55),
            margin_right: Some(0.55),
            print_background: Some(true),
            display_header_footer: Some(true),
            header_template: Some(header.to_string()),
            footer_template: Some(footer.to_string()),
            prefer_css_page_size: Some(false),
            ..Default::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn live_metrics_example_com() {
        let metrics = metrics("https://example.com").expect("метрики Chromium");
        println!("METRICS {}", metrics.data);
        assert_eq!(metrics.data["lab"], true);
        assert!(metrics.data["fcp_ms"].is_number());
    }
}
