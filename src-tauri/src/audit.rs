use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use flate2::write::GzEncoder;
use flate2::Compression;
use futures_util::StreamExt;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::Emitter;

use crate::analyzer::{
    analyze_html, build_findings, check_sitemaps, fetch_robots, hash_short, is_deterministic_check,
    PageFacts,
};
use crate::error::AppError;
use crate::mcp::{scrapling_fetch_once, McpManager};
use crate::net::{fetch_html, needs_browser_profile, FetchResult};
use crate::store::{AuditPageRow, NewFinding, Store};
use crate::urls::{
    count_templates, in_scope, is_excluded_section, normalize_scope, normalize_site_input,
    normalize_url, same_site, sample_urls, section_of, site_host, template_of,
};
use crate::workspace::Workarea;
use crate::{browser, lighthouse, report as report_mod};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub audit_id: i64,
    pub session_id: i64,
    pub status: String,
    pub stage: String,
    pub message: String,
    pub found: usize,
    pub checked: usize,
    pub templates: usize,
    pub current_url: Option<String>,
    pub error: Option<String>,
    pub summary: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditSummary {
    pub audit_id: i64,
    pub session_id: i64,
    pub coverage: Value,
    pub summary: Value,
    pub document_id: Option<i64>,
    pub document_path: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct FullScanOptions {
    pub scope: Option<String>,
    pub max_pages: usize,
}

struct Progress<'a> {
    app: Option<&'a tauri::AppHandle>,
    audit_id: i64,
    session_id: i64,
    found: usize,
    checked: usize,
    templates: usize,
}

impl<'a> Progress<'a> {
    fn emit(
        &self,
        status: &str,
        stage: &str,
        message: &str,
        current_url: Option<String>,
        error: Option<String>,
        summary: Option<Value>,
    ) {
        if let Some(app) = self.app {
            let event = AuditEvent {
                audit_id: self.audit_id,
                session_id: self.session_id,
                status: status.to_string(),
                stage: stage.to_string(),
                message: message.to_string(),
                found: self.found,
                checked: self.checked,
                templates: self.templates,
                current_url,
                error,
                summary,
            };
            let _ = app.emit("audit-event", event);
        }
    }
}

fn cancelled(cancel: &AtomicBool) -> Result<(), AppError> {
    if cancel.load(Ordering::SeqCst) {
        Err(AppError::Cancelled)
    } else {
        Ok(())
    }
}

fn save_page_artifact(audit_dir: &Path, url: &str, html: &str) -> Option<(String, i64)> {
    let pages = audit_dir.join("pages");
    fs::create_dir_all(&pages).ok()?;
    let file = pages.join(format!("{}.html.gz", hash_short(url)));
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(html.as_bytes()).ok()?;
    let data = encoder.finish().ok()?;
    fs::write(&file, &data).ok()?;
    Some((file.to_string_lossy().to_string(), data.len() as i64))
}

fn render_with_scrapling(workarea: &Workarea, mcp: &McpManager, url: &str) -> Option<String> {
    scrapling_fetch_once(mcp, workarea, url).ok()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SectionPreview {
    pub path: String,
    pub count: usize,
    pub excludable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteStructurePreview {
    pub url: String,
    pub domain: String,
    pub total_urls: usize,
    pub sitemap_found: bool,
    pub sections: Vec<SectionPreview>,
    pub warnings: Vec<String>,
}

/// Быстро снимает структуру сайта до старта аудита, чтобы выбрать исключения.
pub async fn preview_structure(input: &str) -> Result<SiteStructurePreview, AppError> {
    let (start_url, domain) = normalize_site_input(input)?;
    let site_root = start_url.join("/").unwrap_or_else(|_| start_url.clone());
    let robots = fetch_robots(&site_root).await;
    let sitemap = check_sitemaps(&site_root, &robots).await;
    let mut warnings = Vec::new();
    let mut candidates: BTreeMap<String, Url> = BTreeMap::new();
    for raw in &sitemap.urls {
        if let Ok(parsed) = Url::parse(raw) {
            if same_site(&site_root, &parsed) {
                if let Some(url) = normalize_url(&site_root, parsed.as_str()) {
                    candidates.insert(url.to_string(), url);
                }
            }
        }
    }
    let mut homepage_ok = false;
    match fetch_html(site_root.as_str(), 25, 3 * 1024 * 1024).await {
        Ok((result, _)) => {
            homepage_ok = result.status < 500;
            if result.status >= 400 {
                warnings.push(format!("Главная страница вернула HTTP {}", result.status));
            }
            let facts = analyze_html(
                &site_root,
                site_root.as_str(),
                &result.final_url,
                result.status,
                &result.text_lossy(),
                result.elapsed_ms,
                false,
            );
            for link in &facts.internal_links {
                if let Ok(parsed) = Url::parse(link) {
                    if same_site(&site_root, &parsed) {
                        if let Some(url) = normalize_url(&site_root, parsed.as_str()) {
                            candidates.entry(url.to_string()).or_insert(url);
                        }
                    }
                }
            }
        }
        Err(error) => warnings.push(format!("Главная страница не получена: {error}")),
    }
    if candidates.is_empty() && !homepage_ok {
        return Err(AppError::Http(format!(
            "сайт {domain} недоступен: не удалось получить структуру"
        )));
    }
    // Если sitemap беден, быстро смотрим несколько внутренних страниц.
    if candidates.len() < 60 {
        let mut queue: Vec<Url> = candidates.values().cloned().collect();
        let mut fetched = 0usize;
        let mut index = 0usize;
        while index < queue.len() && fetched < 8 && candidates.len() < 300 {
            let url = queue[index].clone();
            index += 1;
            if url == site_root {
                continue;
            }
            let Ok((result, _)) = fetch_html(url.as_str(), 15, 1024 * 1024).await else {
                continue;
            };
            fetched += 1;
            if result.status >= 400 {
                continue;
            }
            let facts = analyze_html(
                &site_root,
                url.as_str(),
                &result.final_url,
                result.status,
                &result.text_lossy(),
                result.elapsed_ms,
                false,
            );
            for link in facts.internal_links {
                if let Ok(parsed) = Url::parse(&link) {
                    if same_site(&site_root, &parsed) {
                        if let Some(url) = normalize_url(&site_root, parsed.as_str()) {
                            let key = url.to_string();
                            if let std::collections::btree_map::Entry::Vacant(entry) =
                                candidates.entry(key)
                            {
                                entry.insert(url.clone());
                                if queue.len() < 300 {
                                    queue.push(url);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    candidates
        .entry(site_root.to_string())
        .or_insert_with(|| site_root.clone());
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for url in candidates.values() {
        *counts.entry(section_of(url)).or_default() += 1;
    }
    let mut sections: Vec<SectionPreview> = counts
        .into_iter()
        .map(|(path, count)| SectionPreview {
            excludable: path != "/",
            path,
            count,
        })
        .collect();
    sections.sort_by(|a, b| {
        (a.path != "/")
            .cmp(&(b.path != "/"))
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(SiteStructurePreview {
        url: site_root.to_string(),
        domain,
        total_urls: candidates.len(),
        sitemap_found: sitemap.found,
        sections,
        warnings,
    })
}

async fn extra_network_findings(
    site_root: &Url,
    excluded: &[String],
    pages: &[PageFacts],
) -> Vec<NewFinding> {
    let mut findings = Vec::new();

    // Проверка soft-404: заведомо несуществующий адрес не должен отдавать 200.
    let probe_path = format!(
        "/seo-s-missing-page-{}/",
        hash_short(&format!("{site_root}:{}", pages.len()))
    );
    if let Ok(probe_url) = site_root.join(&probe_path) {
        if let Ok((res, _)) = fetch_html(probe_url.as_str(), 15, 512 * 1024).await {
            if res.status == 200 {
                findings.push(NewFinding {
                    fingerprint: "status:soft_404:site".into(),
                    check_id: "soft_404_response".into(),
                    category: "status".into(),
                    title: "Сервер отдаёт 200 на несуществующий URL".into(),
                    description: format!(
                        "Запрос к заведомо несуществующему адресу {probe_url} вернул HTTP 200 (итоговый URL: {}). Это soft-404: поисковые системы могут индексировать пустые страницы и дубли.",
                        res.final_url
                    ),
                    target: "/".into(),
                    evidence: json!({
                        "url": probe_url.to_string(),
                        "status": res.status,
                        "final_url": res.final_url
                    }),
                    recommendation: "Настроить отдачу кода 404 или 410 для несуществующих адресов; не отдавать 200 и не редиректить на главную.".into(),
                    priority: "important".into(),
                    assignees: vec!["programmer".into()],
                    confidence: "confirmed".into(),
                });
            }
        }
    }

    // Битые внутренние ссылки: проверяем ссылки, которые не попали в выборку страниц.
    let checked_urls: BTreeSet<String> = pages
        .iter()
        .flat_map(|page| [page.url.clone(), page.final_url.clone()])
        .collect();
    let mut link_sources: BTreeMap<String, String> = BTreeMap::new();
    for page in pages {
        for link in &page.internal_links {
            if link_sources.len() >= 30 {
                break;
            }
            if checked_urls.contains(link) {
                continue;
            }
            if let Ok(parsed) = Url::parse(link) {
                if is_excluded_section(&parsed, excluded) {
                    continue;
                }
            }
            link_sources
                .entry(link.clone())
                .or_insert_with(|| page.url.clone());
        }
    }
    if !link_sources.is_empty() {
        let items: Vec<(String, String)> = link_sources.into_iter().collect();
        let results: Vec<(String, String, Option<u16>)> =
            futures_util::stream::iter(items.into_iter().map(|(link, source)| async move {
                let status = fetch_html(&link, 15, 512 * 1024)
                    .await
                    .ok()
                    .map(|(result, _)| result.status);
                (link, source, status)
            }))
            .buffer_unordered(6)
            .collect()
            .await;
        let mut broken = Vec::new();
        let mut server_errors = Vec::new();
        for (link, source, status) in results {
            match status {
                Some(code) if (400..500).contains(&code) && !matches!(code, 401 | 403 | 429) => {
                    broken.push(json!({"url": link, "status": code, "found_on": source}));
                }
                Some(code) if code >= 500 => {
                    server_errors.push(json!({"url": link, "status": code, "found_on": source}));
                }
                _ => {}
            }
        }
        if !broken.is_empty() {
            findings.push(NewFinding {
                fingerprint: "links:broken:site".into(),
                check_id: "broken_internal_links".into(),
                category: "links".into(),
                title: "Битые внутренние ссылки".into(),
                description: format!(
                    "Найдено битых внутренних ссылок: {}. Пользователь и поисковый робот попадают на ошибку. Примеры: {}.",
                    broken.len(),
                    broken
                        .iter()
                        .take(3)
                        .filter_map(|item| item["url"].as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                target: site_root.to_string(),
                evidence: json!({"count": broken.len(), "links": broken.iter().take(10).collect::<Vec<_>>()}),
                recommendation: "Исправить или удалить ссылки на несуществующие страницы, настроить 301 на актуальные адреса, где это уместно.".into(),
                priority: "important".into(),
                assignees: vec!["programmer".into(), "content_manager".into()],
                confidence: "confirmed".into(),
            });
        }
        if !server_errors.is_empty() {
            findings.push(NewFinding {
                fingerprint: "links:server_error:site".into(),
                check_id: "internal_links_server_error".into(),
                category: "links".into(),
                title: "Внутренние ссылки ведут на ошибки сервера".into(),
                description: format!(
                    "Найдено внутренних ссылок с ответом 5xx: {}. Это мешает обходу и пользователям.",
                    server_errors.len()
                ),
                target: site_root.to_string(),
                evidence: json!({"count": server_errors.len(), "links": server_errors.iter().take(10).collect::<Vec<_>>()}),
                recommendation: "Проверить обработчики и логи сервера для этих URL, вернуть страницу или 301/404.".into(),
                priority: "important".into(),
                assignees: vec!["programmer".into()],
                confidence: "confirmed".into(),
            });
        }
    }

    // Взаимность hreflang и доступность языковых версий.
    let mut page_facts: BTreeMap<String, &PageFacts> = BTreeMap::new();
    for page in pages {
        for raw in [&page.final_url, &page.url] {
            if let Ok(url) = Url::parse(raw) {
                if let Some(norm) = normalize_url(site_root, url.as_str()) {
                    page_facts.entry(norm.to_string()).or_insert(page);
                }
            }
        }
    }
    let mut hreflang_links: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for page in pages {
        if page.hreflang.is_empty() {
            continue;
        }
        let base_url = Url::parse(&page.final_url)
            .or_else(|_| Url::parse(&page.url))
            .unwrap_or_else(|_| site_root.clone());
        let Some(source) = normalize_url(site_root, base_url.as_str()).map(|u| u.to_string())
        else {
            continue;
        };
        for (_code, href) in &page.hreflang {
            if let Some(target) = normalize_url(&base_url, href) {
                let key = target.to_string();
                if key != source {
                    let entry = hreflang_links.entry(key).or_default();
                    if !entry.contains(&source) {
                        entry.push(source.clone());
                    }
                }
            }
        }
    }
    if !hreflang_links.is_empty() {
        let to_fetch: Vec<String> = hreflang_links
            .keys()
            .filter(|target| !page_facts.contains_key(*target))
            .take(12)
            .cloned()
            .collect();
        type FetchedHreflang = (String, Option<(u16, Vec<String>)>);
        let fetched: Vec<FetchedHreflang> =
            futures_util::stream::iter(to_fetch.into_iter().map(|target| async move {
                let data = match fetch_html(&target, 15, 1024 * 1024).await {
                    Ok((res, _)) => {
                        let facts = analyze_html(
                            site_root,
                            &target,
                            &res.final_url,
                            res.status,
                            &res.text_lossy(),
                            res.elapsed_ms,
                            false,
                        );
                        let base = Url::parse(&res.final_url)
                            .or_else(|_| Url::parse(&target))
                            .unwrap_or_else(|_| site_root.clone());
                        let mut back = Vec::new();
                        for (_code, href) in &facts.hreflang {
                            if let Some(url) = normalize_url(&base, href) {
                                back.push(url.to_string());
                            }
                        }
                        Some((res.status, back))
                    }
                    Err(_) => None,
                };
                (target, data)
            }))
            .buffer_unordered(4)
            .collect()
            .await;
        let fetched_map: BTreeMap<String, Option<(u16, Vec<String>)>> =
            fetched.into_iter().collect();
        let mut broken = Vec::new();
        let mut missing_return = Vec::new();
        for (target, sources) in &hreflang_links {
            let data = if let Some(page) = page_facts.get(target) {
                let base = Url::parse(&page.final_url)
                    .or_else(|_| Url::parse(&page.url))
                    .unwrap_or_else(|_| site_root.clone());
                let mut back = Vec::new();
                for (_code, href) in &page.hreflang {
                    if let Some(url) = normalize_url(&base, href) {
                        back.push(url.to_string());
                    }
                }
                Some((page.status, back))
            } else {
                fetched_map.get(target).cloned().flatten()
            };
            let Some((status, back)) = data else {
                continue;
            };
            if status == 0 {
                continue;
            }
            if status >= 400 {
                broken
                    .push(json!({"url": target, "status": status, "linked_from": sources.first()}));
                continue;
            }
            for source in sources {
                if !back.iter().any(|item| item == source) {
                    missing_return.push(json!({"from": source, "to": target}));
                }
            }
        }
        if !missing_return.is_empty() {
            findings.push(NewFinding {
                fingerprint: "hreflang:no_return:site".into(),
                check_id: "hreflang_no_return".into(),
                category: "hreflang".into(),
                title: "hreflang без взаимной ссылки".into(),
                description: format!(
                    "Найдено языковых связок без обратной ссылки hreflang: {}. Поисковик может не склеить версии.",
                    missing_return.len()
                ),
                target: site_root.to_string(),
                evidence: json!({"examples": missing_return.iter().take(10).collect::<Vec<_>>()}),
                recommendation: "Добавить взаимные hreflang на обе страницы либо убрать лишнюю ссылку.".into(),
                priority: "important".into(),
                assignees: vec!["programmer".into()],
                confidence: "confirmed".into(),
            });
        }
        if !broken.is_empty() {
            findings.push(NewFinding {
                fingerprint: "hreflang:broken:site".into(),
                check_id: "hreflang_broken".into(),
                category: "hreflang".into(),
                title: "hreflang ведёт на недоступные страницы".into(),
                description: format!(
                    "Языковые версии из hreflang отвечают ошибкой: {}.",
                    broken.len()
                ),
                target: site_root.to_string(),
                evidence: json!({"examples": broken.iter().take(10).collect::<Vec<_>>()}),
                recommendation:
                    "Проверить адреса языковых версий и обновить hreflang на рабочие URL.".into(),
                priority: "important".into(),
                assignees: vec!["programmer".into()],
                confidence: "confirmed".into(),
            });
        }
    }

    findings
}

fn lighthouse_findings(summary: &Value) -> Vec<NewFinding> {
    let mut findings = Vec::new();
    if !summary.is_object() {
        return findings;
    }
    let scores = &summary["scores"];
    if let Some(score) = scores["performance"].as_i64().filter(|score| *score < 90) {
        let opportunities = summary["performance_opportunities"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let titles: Vec<String> = opportunities
            .iter()
            .take(5)
            .filter_map(|item| item["title"].as_str().map(str::to_string))
            .collect();
        let metrics = &summary["metrics"];
        let lcp = metrics["lcp_ms"].as_f64();
        let cls = metrics["cls"].as_f64();
        let tbt = metrics["tbt_ms"].as_f64();
        findings.push(NewFinding {
            fingerprint: "lighthouse:performance:site".into(),
            check_id: "lighthouse_performance".into(),
            category: "speed".into(),
            title: if score < 50 {
                format!("Низкая оценка Lighthouse Performance: {score}/100")
            } else {
                format!("Lighthouse Performance требует улучшений: {score}/100")
            },
            description: format!(
                "Локальный Lighthouse (mobile) для главной: Performance {score}/100, LCP {}, CLS {}, TBT {}. Возможности ускорения: {}.",
                lcp.map(|value| format!("{value:.0} мс"))
                    .unwrap_or_else(|| "—".into()),
                cls.map(|value| format!("{value:.3}"))
                    .unwrap_or_else(|| "—".into()),
                tbt.map(|value| format!("{value:.0} мс"))
                    .unwrap_or_else(|| "—".into()),
                if titles.is_empty() {
                    "см. отчёт Lighthouse".to_string()
                } else {
                    titles.join("; ")
                }
            ),
            target: "/".into(),
            evidence: json!({
                "scores": scores,
                "metrics": metrics,
                "lab_passed": summary["lab_passed"],
                "opportunities": opportunities.iter().take(6).collect::<Vec<_>>()
            }),
            recommendation: if titles.is_empty() {
                "Разобрать отчёт Lighthouse и повторить замер после правок; проверить ключевые шаблоны через lighthouse_audit.".into()
            } else {
                format!(
                    "Устранить основные возможности ускорения: {}; после правок повторить lighthouse_audit.",
                    titles.join("; ")
                )
            },
            priority: if score < 50 {
                "important".into()
            } else {
                "nice_to_have".into()
            },
            assignees: vec!["programmer".into()],
            confidence: "confirmed".into(),
        });
    }
    let covered = [
        "is-crawlable",
        "document-title",
        "meta-description",
        "http-status-code",
        "robots-txt",
        "image-alt",
        "hreflang",
        "canonical",
    ];
    let seo_failures: Vec<Value> = summary["seo_failures"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter(|item| !covered.contains(&item["id"].as_str().unwrap_or("")))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if !seo_failures.is_empty() {
        let titles: Vec<String> = seo_failures
            .iter()
            .filter_map(|item| item["title"].as_str().map(str::to_string))
            .collect();
        findings.push(NewFinding {
            fingerprint: "lighthouse:seo:site".into(),
            check_id: "lighthouse_seo".into(),
            category: "technical".into(),
            title: "Lighthouse SEO: есть проваленные проверки".into(),
            description: format!(
                "Локальный Lighthouse (mobile) по главной нашёл проблемы SEO, не покрытые базовыми проверками: {}.",
                titles.join("; ")
            ),
            target: "/".into(),
            evidence: json!({
                "seo_score": scores["seo"],
                "failures": seo_failures.iter().take(10).collect::<Vec<_>>()
            }),
            recommendation: format!(
                "Исправить по отчёту Lighthouse: {}; полный JSON доступен через artifact_read или повторный lighthouse_audit.",
                titles.join("; ")
            ),
            priority: "important".into(),
            assignees: vec!["programmer".into()],
            confidence: "confirmed".into(),
        });
    }
    findings
}

#[allow(clippy::too_many_arguments)]
async fn run_audit_inner(
    workarea: &Workarea,
    store: &Arc<Store>,
    mcp: &McpManager,
    app: Option<&tauri::AppHandle>,
    session_id: i64,
    audit_id: i64,
    cancel: Arc<AtomicBool>,
    full_scan: Option<FullScanOptions>,
) -> Result<(Value, Value, Vec<String>), AppError> {
    let session = store.get_session(session_id)?;
    let excluded_sections = session.excluded_sections.clone();
    let mut excluded_urls = 0usize;
    let (start_url, _) = normalize_site_input(&session.start_url)?;
    let site_root = start_url.join("/").unwrap_or_else(|_| start_url.clone());
    let scope = full_scan
        .as_ref()
        .map(|options| normalize_scope(&site_root, options.scope.as_deref().unwrap_or("")))
        .unwrap_or_default();
    let full_limit = full_scan
        .as_ref()
        .map(|options| options.max_pages.clamp(1, 2000))
        .unwrap_or(0);
    let mut homepage_final_url: Option<String> = None;
    let host = site_host(&site_root);
    let audit_dir = workarea.audit_dir(session_id, audit_id);
    fs::create_dir_all(audit_dir.join("pages"))?;
    fs::create_dir_all(audit_dir.join("screenshots"))?;
    fs::create_dir_all(audit_dir.join("reports"))?;

    let mut progress = Progress {
        app,
        audit_id,
        session_id,
        found: 0,
        checked: 0,
        templates: 0,
    };
    progress.emit(
        "running",
        "availability",
        "Проверяем доступность сайта",
        None,
        None,
        None,
    );
    cancelled(&cancel)?;

    progress.emit(
        "running",
        "robots",
        "Проверяем robots.txt",
        None,
        None,
        None,
    );
    let robots = fetch_robots(&site_root).await;
    cancelled(&cancel)?;

    progress.emit(
        "running",
        "sitemap",
        "Проверяем sitemap.xml",
        None,
        None,
        None,
    );
    let sitemap = check_sitemaps(&site_root, &robots).await;
    cancelled(&cancel)?;

    progress.emit(
        "running",
        "discover",
        "Обнаруживаем URL сайта",
        None,
        None,
        None,
    );
    let mut warnings: Vec<String> = Vec::new();
    let mut candidates: BTreeMap<String, Url> = BTreeMap::new();
    let mut in_sitemap: BTreeSet<String> = BTreeSet::new();
    let mut sources: BTreeMap<String, String> = BTreeMap::new();
    for raw in &sitemap.urls {
        if let Ok(parsed) = Url::parse(raw) {
            if same_site(&site_root, &parsed) {
                if let Some(url) = normalize_url(&site_root, parsed.as_str()) {
                    if is_excluded_section(&url, &excluded_sections) {
                        excluded_urls += 1;
                        continue;
                    }
                    if !in_scope(&url, &scope) {
                        continue;
                    }
                    let key = url.to_string();
                    candidates.insert(key.clone(), url);
                    in_sitemap.insert(key.clone());
                    sources.insert(key, "sitemap".into());
                }
            }
        }
    }

    let mut cache: BTreeMap<String, FetchResult> = BTreeMap::new();
    let mut homepage_fetched = false;
    match fetch_html(site_root.as_str(), 25, 3 * 1024 * 1024).await {
        Ok((result, _profile)) => {
            homepage_fetched = result.status < 500;
            homepage_final_url = Some(result.final_url.clone());
            if result.status >= 400 {
                warnings.push(format!("главная страница вернула HTTP {}", result.status));
            }
            let facts = analyze_html(
                &site_root,
                site_root.as_str(),
                &result.final_url,
                result.status,
                &result.text_lossy(),
                result.elapsed_ms,
                false,
            );
            for link in &facts.internal_links {
                if let Ok(parsed) = Url::parse(link) {
                    if same_site(&site_root, &parsed) {
                        if is_excluded_section(&parsed, &excluded_sections) {
                            excluded_urls += 1;
                            continue;
                        }
                        if !in_scope(&parsed, &scope) {
                            continue;
                        }
                        let key = parsed.to_string();
                        candidates.entry(key.clone()).or_insert(parsed);
                        sources.entry(key).or_insert_with(|| "link".into());
                    }
                }
            }
            cache.insert(site_root.to_string(), result);
        }
        Err(error) => {
            warnings.push(format!("главная страница не получена: {error}"));
        }
    }
    if candidates.is_empty() && !homepage_fetched {
        return Err(AppError::Http(format!(
            "сайт {host} недоступен: не удалось получить ни главную, ни sitemap"
        )));
    }
    if scope.is_empty() || in_scope(&site_root, &scope) {
        candidates
            .entry(site_root.to_string())
            .or_insert_with(|| site_root.clone());
        sources
            .entry(site_root.to_string())
            .or_insert_with(|| "homepage".into());
    }

    // Если sitemap бедный (или это полный обход), добираем URL по ссылкам.
    let bfs_needed = if full_scan.is_some() {
        candidates.len() < full_limit.min(500)
    } else {
        candidates.len() < 60
    };
    if bfs_needed {
        let bfs_fetch_limit = if full_scan.is_some() {
            full_limit.min(300)
        } else {
            24
        };
        let candidate_cap = if full_scan.is_some() {
            (full_limit.max(300) * 2).min(20_000)
        } else {
            300
        };
        let queue_cap = if full_scan.is_some() {
            candidate_cap
        } else {
            600
        };
        let mut queue: Vec<Url> = candidates.values().cloned().collect();
        let mut bfs_fetched = 0usize;
        let mut index = 0usize;
        while index < queue.len()
            && bfs_fetched < bfs_fetch_limit
            && candidates.len() < candidate_cap
        {
            cancelled(&cancel)?;
            let url = queue[index].clone();
            index += 1;
            if url == site_root || !in_scope(&url, &scope) {
                continue;
            }
            let key = url.to_string();
            let result = if let Some(cached) = cache.get(&key) {
                cached.clone()
            } else {
                match fetch_html(url.as_str(), 20, 2 * 1024 * 1024).await {
                    Ok((result, _)) => {
                        bfs_fetched += 1;
                        cache.insert(key.clone(), result.clone());
                        result
                    }
                    Err(_) => continue,
                }
            };
            if result.status >= 400 {
                continue;
            }
            let facts = analyze_html(
                &site_root,
                url.as_str(),
                &result.final_url,
                result.status,
                &result.text_lossy(),
                result.elapsed_ms,
                false,
            );
            for link in facts.internal_links {
                if let Ok(parsed) = Url::parse(&link) {
                    if same_site(&site_root, &parsed) {
                        if is_excluded_section(&parsed, &excluded_sections) {
                            excluded_urls += 1;
                            continue;
                        }
                        if !in_scope(&parsed, &scope) {
                            continue;
                        }
                        let link_key = parsed.to_string();
                        if !candidates.contains_key(&link_key) {
                            candidates.insert(link_key.clone(), parsed.clone());
                            sources.insert(link_key.clone(), "link".into());
                            if queue.len() < queue_cap {
                                queue.push(parsed);
                            }
                        }
                    }
                }
            }
        }
    }

    progress.found = candidates.len();
    let urls: Vec<Url> = candidates.values().cloned().collect();
    if full_scan.is_some() && !scope.is_empty() && urls.is_empty() {
        return Err(AppError::State(format!(
            "в разделе {scope} не найдено URL для полного обхода"
        )));
    }
    let template_counts = count_templates(&urls);
    progress.templates = template_counts.len();

    // Инвентарь URL (ограничиваем объём записи в БД разумным пределом).
    let inventory_rows: Vec<(String, String, String, bool, String)> = candidates
        .iter()
        .take(20_000)
        .map(|(key, url)| {
            (
                key.clone(),
                key.clone(),
                template_of(url),
                in_sitemap.contains(key),
                sources.get(key).cloned().unwrap_or_else(|| "link".into()),
            )
        })
        .collect();
    let _ = store.add_url_inventory_many(audit_id, &inventory_rows);

    let settings = workarea.load_settings().unwrap_or_default();
    let per_template = settings.sample_per_template.clamp(1, 10) as usize;
    let max_deep = if full_scan.is_some() {
        full_limit
    } else {
        (per_template * template_counts.len().max(1) + 8).min(90)
    };
    let mut sample = if full_scan.is_some() {
        let mut all = urls.clone();
        all.sort_by(|a, b| {
            (a.as_str() != site_root.as_str())
                .cmp(&(b.as_str() != site_root.as_str()))
                .then_with(|| a.as_str().cmp(b.as_str()))
        });
        all.truncate(max_deep);
        all
    } else {
        sample_urls(&urls, per_template, max_deep)
    };
    let full_scan_truncated = full_scan.is_some() && urls.len() > max_deep;
    if full_scan_truncated {
        warnings.push(format!(
            "полный обход ограничен лимитом {} URL из {} найденных",
            max_deep,
            urls.len()
        ));
    }
    if full_scan.is_none() {
        // Обязательно добавляем главную и типовые уникальные страницы.
        let mut add_unique = |url: &Url| {
            if sample.len() < max_deep + 12
                && !sample.iter().any(|item| item.as_str() == url.as_str())
            {
                sample.push(url.clone());
            }
        };
        add_unique(&site_root);
        let interesting = [
            "contact",
            "contact-us",
            "contacts",
            "about",
            "o-nas",
            "kontakty",
            "404",
        ];
        for url in &urls {
            let path = url.path().to_lowercase();
            if interesting.iter().any(|needle| path.contains(needle)) {
                add_unique(url);
            }
        }
    }

    progress.emit(
        "running",
        "crawl",
        &format!(
            "{}: {} страниц",
            if full_scan.is_some() {
                "Полный обход"
            } else {
                "Проверяем выборку"
            },
            sample.len()
        ),
        None,
        None,
        None,
    );

    let mut pages: Vec<PageFacts> = Vec::new();
    let mut rendered_count = 0usize;
    let mut fetch_errors = Vec::new();
    for url in &sample {
        cancelled(&cancel)?;
        progress.checked = pages.len();
        progress.emit(
            "running",
            "crawl",
            &format!("Проверяем {}", url),
            Some(url.to_string()),
            None,
            None,
        );
        let key = url.to_string();
        let mut result = match cache.get(&key) {
            Some(cached) => Some(cached.clone()),
            None => match fetch_html(url.as_str(), 25, 3 * 1024 * 1024).await {
                Ok((result, _)) => Some(result),
                Err(error) => {
                    // Если обычный HTTP не пустил — пробуем Scrapling.
                    match render_with_scrapling(workarea, mcp, url.as_str()) {
                        Some(html) if !html.is_empty() => Some(FetchResult {
                            status: 200,
                            final_url: url.to_string(),
                            headers: Vec::new(),
                            body: html.into_bytes(),
                            elapsed_ms: 0,
                            truncated: false,
                        }),
                        _ => {
                            fetch_errors.push(format!("{url}: {error}"));
                            None
                        }
                    }
                }
            },
        };
        let Some(ref mut res) = result else {
            let template = template_of(url);
            pages.push(PageFacts {
                url: url.to_string(),
                final_url: url.to_string(),
                template,
                status: 0,
                ..Default::default()
            });
            continue;
        };
        if needs_browser_profile(res) {
            if let Some(html) = render_with_scrapling(workarea, mcp, url.as_str()) {
                if !html.is_empty() {
                    res.body = html.into_bytes();
                    res.status = 200;
                }
            }
        }
        let x_robots_tag = res
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("x-robots-tag"))
            .map(|(_, value)| value.to_lowercase());
        let mut facts = analyze_html(
            &site_root,
            url.as_str(),
            &res.final_url,
            res.status,
            &res.text_lossy(),
            res.elapsed_ms,
            false,
        );
        facts.x_robots_tag = x_robots_tag.clone();
        if facts.js_heavy && browser::browser_available() {
            let u = url.to_string();
            let rendered =
                tokio::task::spawn_blocking(move || browser::fetch_page(&u, None, true)).await;
            if let Ok(Ok(page)) = rendered {
                if let Some(html) = page.html {
                    facts = analyze_html(
                        &site_root,
                        url.as_str(),
                        &page.url,
                        page.status.max(200),
                        &html,
                        res.elapsed_ms,
                        true,
                    );
                    facts.x_robots_tag = x_robots_tag;
                    rendered_count += 1;
                    res.body = html.into_bytes();
                    res.status = page.status.max(200);
                }
            }
        }
        if let Some((artifact_path, size)) =
            save_page_artifact(&audit_dir, url.as_str(), &res.text_lossy())
        {
            let _ = store.add_artifact(
                Some(audit_id),
                Some(session_id),
                "page_html",
                &artifact_path,
                size,
                None,
            );
        }
        let artifact_path = audit_dir
            .join("pages")
            .join(format!("{}.html.gz", hash_short(url.as_str())))
            .to_string_lossy()
            .to_string();
        let row = AuditPageRow {
            id: 0,
            audit_id,
            url: url.to_string(),
            template: facts.template.clone(),
            status_code: Some(facts.status as i64),
            content_type: Some(facts.content_type.clone()),
            rendered: facts.rendered,
            depth: 0,
            artifact_path: Some(artifact_path),
            facts: serde_json::to_value(&facts)?,
        };
        let _ = store.add_audit_page(&row);
        pages.push(facts);
    }
    progress.checked = pages.len();
    cancelled(&cancel)?;

    // Замер скорости главной через Chromium, если доступен.
    let mut homepage_metrics = Value::Null;
    if browser::browser_available() {
        let url = site_root.to_string();
        if let Ok(Ok(metrics)) = tokio::task::spawn_blocking(move || browser::metrics(&url)).await {
            homepage_metrics = metrics.data;
        }
    }

    // Локальный Lighthouse главной через встроенный Chromium (без серверов Google).
    let mut homepage_lighthouse = Value::Null;
    if lighthouse::available() {
        progress.emit(
            "running",
            "analyze",
            "Запускаем локальный Lighthouse для главной",
            None,
            None,
            None,
        );
        let url = site_root.to_string();
        let output = audit_dir.join("lighthouse").join("homepage-mobile.json");
        match lighthouse::run(&url, "mobile", &output).await {
            Ok(summary) => {
                if let Ok(meta) = fs::metadata(&output) {
                    let _ = store.add_artifact(
                        Some(audit_id),
                        Some(session_id),
                        "lighthouse_json",
                        &output.to_string_lossy(),
                        meta.len() as i64,
                        None,
                    );
                }
                homepage_lighthouse = summary;
            }
            Err(error) => warnings.push(format!("Lighthouse главной не выполнен: {error}")),
        }
    }

    progress.emit(
        "running",
        "analyze",
        "Анализируем собранные факты",
        None,
        None,
        None,
    );
    // Если http:// редиректит на https://, не считаем сайт работающим по HTTP.
    let findings_base = homepage_final_url
        .as_deref()
        .and_then(|raw| Url::parse(raw).ok())
        .filter(|url| url.scheme() == "https" && same_site(&site_root, url))
        .and_then(|url| url.join("/").ok())
        .unwrap_or_else(|| site_root.clone());
    let mut deterministic = build_findings(&findings_base, &robots, &sitemap, &pages);
    deterministic.extend(lighthouse_findings(&homepage_lighthouse));
    deterministic.extend(extra_network_findings(&site_root, &excluded_sections, &pages).await);
    let unreachable: Vec<&PageFacts> = pages.iter().filter(|page| page.status == 0).collect();
    if !unreachable.is_empty() {
        let templates: BTreeSet<String> = unreachable
            .iter()
            .map(|page| page.template.clone())
            .collect();
        let details: Vec<String> = unreachable
            .iter()
            .map(|page| format!("{} ({})", page.url, page.template))
            .collect();
        deterministic.push(NewFinding {
            fingerprint: "fetch:error:site".into(),
            check_id: "page_fetch_error".into(),
            category: "status".into(),
            title: "Страницы недоступны".into(),
            description: format!(
                "Не удалось получить {} страниц ни обычным HTTP, ни через браузер/Scrapling. В проверенной выборке: {}.",
                unreachable.len(),
                details.join("; ")
            ),
            target: templates.into_iter().collect::<Vec<_>>().join(", "),
            evidence: json!({
                "count": unreachable.len(),
                "pages": unreachable
                    .iter()
                    .take(10)
                    .map(|page| json!({"url": page.url, "template": page.template}))
                    .collect::<Vec<_>>()
            }),
            recommendation: "Проверить доступность URL и настройки сервера/защиты; страница должна отвечать 200 для поисковых роботов.".into(),
            priority: "important".into(),
            assignees: vec!["programmer".into()],
            confidence: "confirmed".into(),
        });
    }
    let old_open = store
        .list_findings(session_id, None, Some("open"))
        .unwrap_or_default();
    let mut produced = BTreeSet::new();
    let mut new_count = 0usize;
    for item in &deterministic {
        produced.insert(item.fingerprint.clone());
        if let Some(existing) = store.find_finding_by_fingerprint(session_id, &item.fingerprint)? {
            store.update_finding_seen(existing.id, audit_id, item)?;
            let run_status = match existing.status.as_str() {
                "ignored" => "ignored",
                "fixed" => {
                    let _ = store.set_finding_status(existing.id, "open");
                    "regressed"
                }
                _ => "still_open",
            };
            store.set_finding_run(existing.id, audit_id, run_status)?;
        } else {
            let saved = store.insert_finding(session_id, audit_id, item)?;
            store.set_finding_run(saved.id, audit_id, "new")?;
            new_count += 1;
        }
    }
    let mut fixed_count = 0usize;
    for old in &old_open {
        if produced.contains(&old.fingerprint) {
            continue;
        }
        if is_deterministic_check(&old.check_id) && old.status == "open" {
            let _ = store.set_finding_run(old.id, audit_id, "fixed");
            let _ = store.set_finding_status(old.id, "fixed");
            fixed_count += 1;
        }
    }

    let all_findings = store.list_findings(session_id, Some(audit_id), None)?;
    let blocker = all_findings
        .iter()
        .filter(|f| f.priority == "blocker" && f.status != "ignored")
        .count();
    let important = all_findings
        .iter()
        .filter(|f| f.priority == "important" && f.status != "ignored")
        .count();
    let nice = all_findings
        .iter()
        .filter(|f| f.priority == "nice_to_have" && f.status != "ignored")
        .count();
    let still_open = all_findings
        .iter()
        .filter(|f| f.run_status.as_deref() == Some("still_open"))
        .count();
    let regressed = all_findings
        .iter()
        .filter(|f| f.run_status.as_deref() == Some("regressed"))
        .count();
    let coverage = json!({
        "domain": host,
        "start_url": site_root.to_string(),
        "found_urls": candidates.len(),
        "checked_deep": pages.len(),
        "templates_count": template_counts.len(),
        "templates": template_counts,
        "robots_exists": robots.exists,
        "robots_status": robots.status,
        "sitemap_urls": sitemap.urls.len(),
        "sitemap_checked": sitemap.sitemaps_checked,
        "sitemap_found": sitemap.found,
        "rendered": rendered_count,
        "warnings": warnings,
        "fetch_errors": fetch_errors,
        "homepage_metrics": homepage_metrics,
        "homepage_lighthouse": homepage_lighthouse,
        "sample_limit": max_deep,
        "per_template": per_template,
        "excluded_sections": excluded_sections,
        "excluded_urls": excluded_urls,
        "full_scan": full_scan.is_some(),
        "full_scan_scope": if scope.is_empty() { Value::Null } else { Value::String(scope.clone()) },
        "full_scan_requested": urls.len(),
        "full_scan_truncated": full_scan_truncated
    });
    let summary = json!({
        "total": all_findings.iter().filter(|f| f.status != "ignored").count(),
        "blocker": blocker,
        "important": important,
        "nice_to_have": nice,
        "new": new_count,
        "still_open": still_open,
        "regressed": regressed,
        "fixed": fixed_count
    });
    Ok((coverage, summary, warnings))
}

pub async fn run_audit(
    workarea: Workarea,
    store: Arc<Store>,
    mcp: Arc<McpManager>,
    app: Option<tauri::AppHandle>,
    session_id: i64,
    audit_id: i64,
    cancel: Arc<AtomicBool>,
) -> Result<AuditSummary, AppError> {
    run_audit_scoped(
        workarea, store, mcp, app, session_id, audit_id, cancel, None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_audit_scoped(
    workarea: Workarea,
    store: Arc<Store>,
    mcp: Arc<McpManager>,
    app: Option<tauri::AppHandle>,
    session_id: i64,
    audit_id: i64,
    cancel: Arc<AtomicBool>,
    full_scan: Option<FullScanOptions>,
) -> Result<AuditSummary, AppError> {
    let result = run_audit_inner(
        &workarea,
        &store,
        &mcp,
        app.as_ref(),
        session_id,
        audit_id,
        cancel.clone(),
        full_scan,
    )
    .await;
    match result {
        Ok((mut coverage, mut summary, mut warnings)) => {
            // Автоматический PDF-отчёт.
            let workarea_clone = workarea.clone();
            let store_clone = store.clone();
            let report_result = tokio::task::spawn_blocking(move || {
                report_mod::generate_report(
                    &workarea_clone,
                    &store_clone,
                    session_id,
                    audit_id,
                    false,
                )
            })
            .await
            .map_err(|e| AppError::Tool(format!("генерация PDF прервана: {e}")))?;
            let (document_id, document_path, report_error) = match report_result {
                Ok(doc) => (Some(doc.id), Some(doc.path), None),
                Err(error) => {
                    warnings.push(format!("PDF не сформирован: {error}"));
                    (None, None, Some(error.to_string()))
                }
            };
            if let Some(error) = &report_error {
                coverage["report_error"] = Value::String(error.clone());
            }
            if let Ok(mut map) = serde_json::to_value(&summary) {
                if let Some(object) = map.as_object_mut() {
                    object.insert("warnings".into(), json!(warnings));
                    object.insert("report_error".into(), json!(report_error));
                }
                summary = map;
            }
            store.finish_audit(
                audit_id,
                "complete",
                Some(&coverage),
                Some(&summary),
                report_error.as_deref(),
            )?;
            store.log_action(
                "agent",
                "audit_complete",
                &format!("audit:{audit_id}"),
                "ok",
            )?;
            if let Some(app) = app.as_ref() {
                let event = AuditEvent {
                    audit_id,
                    session_id,
                    status: "complete".into(),
                    stage: "done".into(),
                    message: "Аудит завершён".into(),
                    found: coverage["found_urls"].as_u64().unwrap_or(0) as usize,
                    checked: coverage["checked_deep"].as_u64().unwrap_or(0) as usize,
                    templates: coverage["templates_count"].as_u64().unwrap_or(0) as usize,
                    current_url: None,
                    error: None,
                    summary: Some(summary.clone()),
                };
                let _ = app.emit("audit-event", event);
            }
            Ok(AuditSummary {
                audit_id,
                session_id,
                coverage,
                summary,
                document_id,
                document_path,
            })
        }
        Err(error) => {
            let status = match error {
                AppError::Cancelled => "aborted",
                _ => "failed",
            };
            let message = if status == "aborted" {
                "аудит отменён пользователем".to_string()
            } else {
                error.to_string()
            };
            let _ = store.finish_audit(audit_id, status, None, None, Some(&message));
            let _ = store.log_action(
                "agent",
                "audit_finished",
                &format!("audit:{audit_id}"),
                &message,
            );
            if let Some(app) = app.as_ref() {
                let event = AuditEvent {
                    audit_id,
                    session_id,
                    status: status.into(),
                    stage: "error".into(),
                    message: message.clone(),
                    found: 0,
                    checked: 0,
                    templates: 0,
                    current_url: None,
                    error: Some(message.clone()),
                    summary: None,
                };
                let _ = app.emit("audit-event", event);
            }
            Err(error)
        }
    }
}

/// Сравнение двух прогонов по находкам.
pub fn compare_audits(
    store: &Store,
    session_id: i64,
    from_audit: i64,
    to_audit: i64,
) -> Result<Value, AppError> {
    let old = store.findings_for_run(from_audit)?;
    let new = store.findings_for_run(to_audit)?;
    let old_map: BTreeMap<&str, &crate::store::Finding> =
        old.iter().map(|f| (f.fingerprint.as_str(), f)).collect();
    let new_map: BTreeMap<&str, &crate::store::Finding> =
        new.iter().map(|f| (f.fingerprint.as_str(), f)).collect();
    let mut added = Vec::new();
    let mut fixed = Vec::new();
    let mut remained = Vec::new();
    let mut regressed = Vec::new();
    for (fp, item) in &new_map {
        let run_status = item.run_status.as_deref().unwrap_or("");
        match run_status {
            "new" => added.push(json!({"id": item.id, "title": item.title, "priority": item.priority, "fingerprint": fp})),
            "fixed" => fixed.push(json!({"id": item.id, "title": item.title, "priority": item.priority, "fingerprint": fp})),
            "regressed" => regressed.push(json!({"id": item.id, "title": item.title, "priority": item.priority, "fingerprint": fp})),
            "ignored" => {}
            _ => remained.push(json!({"id": item.id, "title": item.title, "priority": item.priority, "fingerprint": fp})),
        }
    }
    for (fp, item) in &old_map {
        if new_map.contains_key(fp) {
            continue;
        }
        let old_run = item.run_status.as_deref().unwrap_or("");
        if matches!(old_run, "new" | "still_open") {
            fixed.push(json!({"id": item.id, "title": item.title, "priority": item.priority, "fingerprint": fp}));
        }
    }
    let _ = session_id;
    Ok(json!({
        "from_audit": from_audit,
        "to_audit": to_audit,
        "counts": {
            "new": added.len(),
            "fixed": fixed.len(),
            "remained": remained.len(),
            "regressed": regressed.len()
        },
        "new": added,
        "fixed": fixed,
        "remained": remained,
        "regressed": regressed
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_serializes() {
        let event = AuditEvent {
            audit_id: 1,
            session_id: 2,
            status: "running".into(),
            stage: "crawl".into(),
            message: "Проверяем".into(),
            found: 10,
            checked: 2,
            templates: 3,
            current_url: Some("https://example.com/".into()),
            error: None,
            summary: None,
        };
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["stage"], "crawl");
        assert_eq!(value["found"], 10);
    }

    #[tokio::test]
    #[ignore]
    async fn live_preview_example_com() {
        let url = std::env::var("SEO_S_PREVIEW_URL")
            .unwrap_or_else(|_| "https://example.com".to_string());
        let preview = preview_structure(&url).await.unwrap();
        println!("STRUCTURE {}", serde_json::to_string(&preview).unwrap());
        assert!(preview
            .sections
            .iter()
            .any(|section| section.path == "/" && !section.excludable));
    }

    #[tokio::test]
    #[ignore]
    async fn live_full_scan_example_com() {
        let dir = std::env::temp_dir().join(format!("seo-s-full-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wa = Workarea::at(dir.clone());
        wa.ensure().unwrap();
        let store = Arc::new(Store::open(&wa.db_path(), &wa.backups_dir()).unwrap());
        let session = store
            .create_session("example.com", "example.com", "https://example.com/")
            .unwrap();
        let audit = store.create_audit(session.id).unwrap();
        let summary = run_audit_scoped(
            wa.clone(),
            store.clone(),
            Arc::new(McpManager::new()),
            None,
            session.id,
            audit.id,
            Arc::new(AtomicBool::new(false)),
            Some(FullScanOptions {
                scope: None,
                max_pages: 5,
            }),
        )
        .await
        .expect("полный обход example.com");
        println!("FULL COVERAGE {}", summary.coverage);
        assert_eq!(summary.coverage["full_scan"], true);
        assert_eq!(summary.coverage["full_scan_truncated"], false);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    #[ignore]
    async fn live_audit_example_com() {
        let dir = std::env::temp_dir().join(format!("seo-s-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("SEO_S_WORKAREA", &dir);
        let wa = Workarea::detect();
        wa.ensure().unwrap();
        let store = Arc::new(Store::open(&wa.db_path(), &wa.backups_dir()).unwrap());
        let session = store
            .create_session("example.com", "example.com", "https://example.com/")
            .unwrap();
        let audit = store.create_audit(session.id).unwrap();
        let summary = run_audit(
            wa.clone(),
            store.clone(),
            Arc::new(McpManager::new()),
            None,
            session.id,
            audit.id,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .expect("аудит example.com");
        println!("COVERAGE {}", summary.coverage);
        println!("SUMMARY {}", summary.summary);
        println!("DOC {:?}", summary.document_path);
        assert!(summary.document_path.is_some(), "PDF должен сформироваться");
        let path = std::path::PathBuf::from(summary.document_path.unwrap());
        assert!(path.is_file());
        assert!(
            std::fs::metadata(&path).unwrap().len() > 5000,
            "PDF не должен быть пустым"
        );
        let findings = store
            .list_findings(session.id, Some(audit.id), None)
            .unwrap();
        assert!(!findings.is_empty(), "должны быть находки");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn compare_detects_new_and_fixed() {
        let dir = std::env::temp_dir().join(format!("seo-s-compare-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("app.db"), &dir.join("bak")).unwrap();
        let session = store
            .create_session("example.com", "example.com", "https://example.com")
            .unwrap();
        let a1 = store.create_audit(session.id).unwrap();
        let item = NewFinding {
            fingerprint: "fp1".into(),
            check_id: "meta_missing_description".into(),
            category: "meta".into(),
            title: "Нет description".into(),
            description: "d".into(),
            target: "/".into(),
            evidence: json!({}),
            recommendation: "r".into(),
            priority: "important".into(),
            assignees: vec![],
            confidence: "confirmed".into(),
        };
        let saved = store.insert_finding(session.id, a1.id, &item).unwrap();
        store.set_finding_run(saved.id, a1.id, "new").unwrap();
        store.set_finding_status(saved.id, "fixed").unwrap();
        let a2 = store.create_audit(session.id).unwrap();
        let item2 = NewFinding {
            fingerprint: "fp2".into(),
            check_id: "title_missing".into(),
            category: "meta".into(),
            title: "Нет title".into(),
            description: "d".into(),
            target: "/".into(),
            evidence: json!({}),
            recommendation: "r".into(),
            priority: "blocker".into(),
            assignees: vec![],
            confidence: "confirmed".into(),
        };
        let saved2 = store.insert_finding(session.id, a2.id, &item2).unwrap();
        store.set_finding_run(saved2.id, a2.id, "new").unwrap();
        let diff = compare_audits(&store, session.id, a1.id, a2.id).unwrap();
        assert_eq!(diff["counts"]["new"], 1);
        assert_eq!(diff["counts"]["fixed"], 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
