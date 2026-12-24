use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde_json::{json, Value};

use crate::error::AppError;
use crate::net::{assert_public_host, validate_url};

static LIGHTHOUSE_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn set_lighthouse_dir(path: PathBuf) {
    let _ = LIGHTHOUSE_DIR.set(path);
}

fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(path) = std::env::var("SEO_S_LIGHTHOUSE_DIR") {
        if !path.trim().is_empty() {
            dirs.push(PathBuf::from(path));
        }
    }
    if let Some(path) = LIGHTHOUSE_DIR.get() {
        dirs.push(path.clone());
    }
    dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/lighthouse"));
    dirs
}

fn which(name: &str) -> Option<PathBuf> {
    let output = Command::new("which").arg(name).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    path.is_file().then_some(path)
}

fn resolve() -> Option<(PathBuf, PathBuf)> {
    for dir in candidate_dirs() {
        let cli = dir.join("node_modules/lighthouse/cli/index.js");
        if !cli.is_file() {
            continue;
        }
        for name in ["node", "node.exe"] {
            let node = dir.join(name);
            if node.is_file() {
                return Some((node, cli));
            }
        }
        if let Some(node) = which("node") {
            return Some((node, cli));
        }
    }
    None
}

pub fn available() -> bool {
    resolve().is_some() && crate::browser::browser_available()
}

pub fn resolved_dir() -> Option<PathBuf> {
    resolve().map(|(node, _)| node.parent().map(Path::to_path_buf).unwrap_or_default())
}

fn category_score(report: &Value, key: &str) -> Value {
    report
        .get("categories")
        .and_then(|categories| categories.get(key))
        .and_then(|category| category.get("score"))
        .and_then(Value::as_f64)
        .map(|score| json!((score * 100.0).round() as i64))
        .unwrap_or(Value::Null)
}

fn audit_number(report: &Value, id: &str) -> Value {
    let Some(value) = report
        .get("audits")
        .and_then(|audits| audits.get(id))
        .and_then(|audit| audit.get("numericValue"))
        .and_then(Value::as_f64)
    else {
        return Value::Null;
    };
    if id == "cumulative-layout-shift" {
        json!((value * 10_000.0).round() / 10_000.0)
    } else {
        json!(value.round() as i64)
    }
}

fn failed_category_audits(report: &Value, category: &str) -> Vec<Value> {
    let Some(refs) = report
        .get("categories")
        .and_then(|categories| categories.get(category))
        .and_then(|category| category.get("auditRefs"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut failures = Vec::new();
    for reference in refs {
        let Some(id) = reference.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(audit) = report.get("audits").and_then(|audits| audits.get(id)) else {
            continue;
        };
        let Some(score) = audit.get("score").and_then(Value::as_f64) else {
            continue;
        };
        if score >= 1.0 {
            continue;
        }
        failures.push(json!({
            "id": id,
            "title": audit.get("title").cloned().unwrap_or_else(|| json!(id)),
            "description": audit.get("description").cloned().unwrap_or(Value::Null),
            "displayValue": audit.get("displayValue").cloned().unwrap_or(Value::Null),
            "score": score,
        }));
        if failures.len() >= 15 {
            break;
        }
    }
    failures
}

fn summarize(report: &Value, url: &str, strategy: &str) -> Value {
    let mut opportunities = Vec::new();
    if let Some(audits) = report.get("audits").and_then(Value::as_object) {
        for (id, audit) in audits {
            let score = audit.get("score").and_then(Value::as_f64);
            if score.is_some_and(|value| value >= 0.9) {
                continue;
            }
            let details = audit.get("details");
            let is_opportunity = details
                .and_then(|value| value.get("type"))
                .and_then(Value::as_str)
                == Some("opportunity");
            if !is_opportunity {
                continue;
            }
            let savings_ms = details
                .and_then(|value| value.get("overallSavingsMs"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .round() as i64;
            let savings_bytes = details
                .and_then(|value| value.get("overallSavingsBytes"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .round() as i64;
            if savings_ms <= 0 && savings_bytes <= 0 {
                continue;
            }
            opportunities.push(json!({
                "id": id,
                "title": audit.get("title").cloned().unwrap_or_else(|| json!(id)),
                "description": audit.get("description").cloned().unwrap_or(Value::Null),
                "displayValue": audit.get("displayValue").cloned().unwrap_or(Value::Null),
                "score": score,
                "savings_ms": savings_ms,
                "savings_bytes": savings_bytes,
            }));
        }
    }
    opportunities.sort_by(|a, b| {
        let left = a["savings_ms"].as_i64().unwrap_or(0);
        let right = b["savings_ms"].as_i64().unwrap_or(0);
        right
            .cmp(&left)
            .then_with(|| {
                let left = a["savings_bytes"].as_i64().unwrap_or(0);
                let right = b["savings_bytes"].as_i64().unwrap_or(0);
                right.cmp(&left)
            })
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    opportunities.truncate(12);

    let seo_failures = failed_category_audits(report, "seo");
    let accessibility_failures = failed_category_audits(report, "accessibility");
    let best_practices_failures = failed_category_audits(report, "best-practices");
    let console_errors = report
        .get("audits")
        .and_then(|audits| audits.get("errors-in-console"))
        .and_then(|audit| audit.get("details"))
        .and_then(|details| details.get("items"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(10)
                .map(|item| {
                    json!({
                        "description": item.get("description").cloned().unwrap_or(Value::Null),
                        "source": item.get("source").cloned().unwrap_or(Value::Null),
                        "url": item.get("sourceLocation").and_then(|loc| loc.get("url")).cloned().unwrap_or(Value::Null)
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let lcp = audit_number(report, "largest-contentful-paint");
    let cls = audit_number(report, "cumulative-layout-shift");
    let tbt = audit_number(report, "total-blocking-time");
    let lab_passed = lcp.as_f64().is_some_and(|value| value <= 2500.0)
        && cls.as_f64().is_some_and(|value| value <= 0.1)
        && tbt.as_f64().is_some_and(|value| value <= 200.0);

    json!({
        "url": url,
        "final_url": report.get("finalDisplayedUrl").or_else(|| report.get("finalUrl")).cloned().unwrap_or_else(|| json!(url)),
        "strategy": strategy,
        "lighthouse_version": report.get("lighthouseVersion").cloned().unwrap_or(Value::Null),
        "fetch_time": report.get("fetchTime").cloned().unwrap_or(Value::Null),
        "run_warnings": report.get("runWarnings").cloned().unwrap_or_else(|| json!([])),
        "scores": {
            "performance": category_score(report, "performance"),
            "accessibility": category_score(report, "accessibility"),
            "best_practices": category_score(report, "best-practices"),
            "seo": category_score(report, "seo"),
        },
        "metrics": {
            "ttfb_ms": audit_number(report, "server-response-time"),
            "fcp_ms": audit_number(report, "first-contentful-paint"),
            "lcp_ms": lcp,
            "tbt_ms": tbt,
            "cls": cls,
            "speed_index_ms": audit_number(report, "speed-index"),
            "interactive_ms": audit_number(report, "interactive"),
            "total_byte_weight_bytes": audit_number(report, "total-byte-weight"),
        },
        "lab_passed": lab_passed,
        "seo_failures": seo_failures,
        "accessibility_failures": accessibility_failures,
        "best_practices_failures": best_practices_failures,
        "console_errors": console_errors,
        "performance_opportunities": opportunities,
        "note": "Локальный Lighthouse в Chromium: лабораторные метрики, без запросов к PageSpeed Insights и без отправки данных на серверы Google."
    })
}

/// Запускает Lighthouse CLI локально на встроенном Chromium и сохраняет полный JSON.
pub async fn run(url: &str, strategy: &str, output: &Path) -> Result<Value, AppError> {
    let parsed = validate_url(url)?;
    assert_public_host(&parsed).await?;
    let (node, cli) = resolve().ok_or_else(|| {
        AppError::Tool(
            "локальный Lighthouse не найден: положите node и lighthouse в resources/lighthouse (scripts/package-lighthouse.sh)"
                .into(),
        )
    })?;
    let chrome = crate::browser::browser_path().ok_or_else(|| {
        AppError::Tool("встроенный Chromium не найден — Lighthouse не запустить".into())
    })?;
    let strategy = if strategy.eq_ignore_ascii_case("desktop") {
        "desktop"
    } else {
        "mobile"
    }
    .to_string();
    let requested_url = parsed.to_string();
    let output = output.to_path_buf();
    let summary = tokio::task::spawn_blocking(move || -> Result<Value, AppError> {
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        if output.exists() {
            let _ = fs::remove_file(&output);
        }
        let mut command = Command::new(&node);
        command
            .arg(&cli)
            .arg(&requested_url)
            .arg("--output=json")
            .arg(format!("--output-path={}", output.display()))
            .arg("--only-categories=performance,seo,accessibility,best-practices")
            .arg("--quiet")
            .arg("--no-enable-error-reporting")
            .arg("--disable-full-page-screenshot")
            .arg("--max-wait-for-load=45000")
            .arg(if cfg!(target_os = "linux") {
                "--chrome-flags=--headless --no-sandbox --disable-gpu --disable-dev-shm-usage"
            } else {
                "--chrome-flags=--headless --disable-gpu --disable-dev-shm-usage"
            });
        if strategy == "desktop" {
            command.arg("--preset=desktop");
        } else {
            command.arg("--form-factor=mobile");
        }
        command.env("CHROME_PATH", &chrome);
        let result = command
            .output()
            .map_err(|e| AppError::Tool(format!("Lighthouse не запущен: {e}")))?;
        if !result.status.success() {
            let stderr = String::from_utf8_lossy(&result.stderr);
            let tail: Vec<&str> = stderr.lines().rev().take(8).collect();
            return Err(AppError::Tool(format!(
                "Lighthouse завершился с ошибкой ({}): {}",
                result.status,
                tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
            )));
        }
        let raw = fs::read_to_string(&output).map_err(|e| {
            AppError::Tool(format!(
                "Lighthouse не записал отчёт {}: {e}",
                output.display()
            ))
        })?;
        let report: Value = serde_json::from_str(&raw)
            .map_err(|e| AppError::Tool(format!("Lighthouse вернул некорректный JSON: {e}")))?;
        Ok(summarize(&report, &requested_url, &strategy))
    })
    .await
    .map_err(|e| AppError::Tool(format!("Lighthouse прерван: {e}")))??;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_extracts_scores_metrics_and_failures() {
        let report = json!({
            "lighthouseVersion": "13.9.1",
            "finalDisplayedUrl": "https://example.com/",
            "fetchTime": "2026-12-24T00:00:00Z",
            "categories": {
                "performance": {"score": 0.72},
                "accessibility": {"score": 0.96},
                "best-practices": {"score": 1.0},
                "seo": {"score": 0.8, "auditRefs": [{"id": "link-text"}]}
            },
            "audits": {
                "server-response-time": {"numericValue": 140.4},
                "first-contentful-paint": {"numericValue": 766.0},
                "largest-contentful-paint": {"numericValue": 2500.0},
                "total-blocking-time": {"numericValue": 120.0},
                "cumulative-layout-shift": {"numericValue": 0.10234},
                "speed-index": {"numericValue": 900.0},
                "total-byte-weight": {"numericValue": 123456.0},
                "link-text": {"score": 0, "title": "Links do not have descriptive text", "displayValue": ""},
                "unused-js": {
                    "score": 0.5,
                    "title": "Reduce unused JavaScript",
                    "details": {"type": "opportunity", "overallSavingsMs": 300.0, "overallSavingsBytes": 50000.0}
                }
            }
        });
        let summary = summarize(&report, "https://example.com/", "mobile");
        assert_eq!(summary["scores"]["performance"], 72);
        assert_eq!(summary["scores"]["best_practices"], 100);
        assert_eq!(summary["metrics"]["lcp_ms"], 2500);
        assert_eq!(summary["metrics"]["cls"], 0.1023);
        assert_eq!(summary["lab_passed"], false);
        assert_eq!(summary["seo_failures"][0]["id"], "link-text");
        assert_eq!(summary["performance_opportunities"][0]["id"], "unused-js");
        assert_eq!(summary["performance_opportunities"][0]["savings_ms"], 300);
    }

    #[tokio::test]
    #[ignore]
    async fn live_lighthouse_example_com() {
        assert!(
            available(),
            "Lighthouse должен быть собран в resources/lighthouse"
        );
        let output = std::env::temp_dir().join("seo-s-lighthouse-live.json");
        let summary = run("https://example.com", "mobile", &output)
            .await
            .expect("локальный Lighthouse");
        println!("LIGHTHOUSE {}", summary);
        assert!(summary["scores"]["performance"].is_number());
        assert!(summary["scores"]["seo"].is_number());
        assert!(output.is_file());
        let _ = fs::remove_file(output);
    }
}
