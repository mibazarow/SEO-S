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
    analyze_html, build_findings, check_sitemaps, content_type_from_headers, fetch_robots,
    hash_short, is_deterministic_check, is_html_content_type, PageFacts, SitemapReport,
};
use crate::error::AppError;
use crate::mcp::{scrapling_fetch_once, McpManager};
use crate::net::{fetch_html, fetch_url, needs_browser_profile, FetchResult, UaProfile};
use crate::store::{AuditPageRow, Finding, NewFinding, Store};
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

pub fn analyze_fetch_result(
    base: &Url,
    url: &str,
    result: &FetchResult,
    rendered: bool,
) -> PageFacts {
    let content_type = content_type_from_headers(&result.headers);
    let mut facts = if is_html_content_type(&content_type) {
        analyze_html(
            base,
            url,
            &result.final_url,
            result.status,
            &result.text_lossy(),
            result.elapsed_ms,
            rendered,
        )
    } else {
        PageFacts {
            url: url.to_string(),
            final_url: result.final_url.clone(),
            template: template_of(&Url::parse(url).unwrap_or_else(|_| base.clone())),
            status: result.status,
            elapsed_ms: result.elapsed_ms,
            size_bytes: result.body.len(),
            content_type: content_type.clone(),
            rendered,
            ..Default::default()
        }
    };
    facts.content_type = content_type;
    facts.initial_status = result.initial_status;
    facts.redirects = result.redirects.clone();
    facts
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn x_robots_from_headers(headers: &[(String, String)]) -> Option<String> {
    let values: Vec<String> = headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("x-robots-tag"))
        .map(|(_, value)| value.to_lowercase())
        .collect();
    (!values.is_empty()).then(|| values.join(" "))
}

fn has_noindex(facts: &PageFacts) -> bool {
    let text = format!(
        "{} {}",
        facts.meta_robots.as_deref().unwrap_or(""),
        facts.x_robots_tag.as_deref().unwrap_or("")
    )
    .to_lowercase();
    text.split(|ch: char| ch == ',' || ch.is_whitespace())
        .any(|token| token == "noindex" || token == "none")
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
            let facts = analyze_fetch_result(&site_root, site_root.as_str(), &result, false);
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
            let facts = analyze_fetch_result(&site_root, url.as_str(), &result, false);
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

#[derive(Default)]
struct ExtraCheckState {
    soft404_checked: bool,
    broken_links_complete: bool,
    hreflang_complete: bool,
    canonical_complete: bool,
    sitemap_urls_complete: bool,
    resources_complete: bool,
    external_links_complete: bool,
}

fn urls_equal_normalized(base: &Url, left: &str, right: &str) -> bool {
    match (normalize_url(base, left), normalize_url(base, right)) {
        (Some(a), Some(b)) => a == b,
        _ => left == right,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn finding_link(
    check_id: &str,
    category: &str,
    title: &str,
    description: String,
    target: String,
    evidence: Value,
    recommendation: &str,
    priority: &str,
    assignees: &[&str],
) -> NewFinding {
    NewFinding {
        fingerprint: format!("{check_id}:site"),
        check_id: check_id.into(),
        category: category.into(),
        title: title.into(),
        description,
        target,
        evidence,
        recommendation: recommendation.into(),
        priority: priority.into(),
        assignees: assignees.iter().map(|role| (*role).to_string()).collect(),
        confidence: "confirmed".into(),
    }
}

type LinkCheckItem = (String, String, Result<(u16, String), String>);
type CanonicalFetchItem = (String, Option<(u16, String, bool)>);
type SitemapFetchData = Option<(u16, String, bool, Vec<String>)>;
type SitemapFetchItem = (String, SitemapFetchData);

async fn extra_network_findings(
    site_root: &Url,
    excluded: &[String],
    pages: &[PageFacts],
    sitemap: &SitemapReport,
    homepage_headers: Option<&[(String, String)]>,
    homepage_final_url: Option<&str>,
) -> (Vec<NewFinding>, ExtraCheckState) {
    let mut findings = Vec::new();
    let mut state = ExtraCheckState::default();

    // Проверка soft-404: заведомо несуществующий адрес не должен отдавать 200.
    let probe_path = format!(
        "/seo-s-missing-page-{}/",
        hash_short(&format!("{site_root}:{}", pages.len()))
    );
    if let Ok(probe_url) = site_root.join(&probe_path) {
        if let Ok((res, _)) = fetch_html(probe_url.as_str(), 15, 512 * 1024).await {
            state.soft404_checked = true;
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

    // Битые, редиректные и серверные внутренние ссылки, не попавшие в выборку.
    let checked_urls: BTreeSet<String> = pages
        .iter()
        .flat_map(|page| [page.url.clone(), page.final_url.clone()])
        .collect();
    let mut link_sources: BTreeMap<String, String> = BTreeMap::new();
    for page in pages {
        for link in &page.internal_links {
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
    const LINK_CAP: usize = 300;
    state.broken_links_complete = link_sources.len() <= LINK_CAP;
    if !link_sources.is_empty() {
        let items: Vec<(String, String)> = link_sources.into_iter().take(LINK_CAP).collect();
        let results: Vec<LinkCheckItem> =
            futures_util::stream::iter(items.into_iter().map(|(link, source)| async move {
                let status = fetch_html(&link, 15, 512 * 1024)
                    .await
                    .map(|(result, _)| (result.status, result.final_url))
                    .map_err(|error| error.to_string());
                (link, source, status)
            }))
            .buffer_unordered(6)
            .collect()
            .await;
        let mut broken = Vec::new();
        let mut server_errors = Vec::new();
        let mut redirected = Vec::new();
        for (link, source, result) in results {
            let Ok((code, final_url)) = result else {
                continue;
            };
            match code {
                400..=499 if !matches!(code, 401 | 403 | 429) => {
                    broken.push(json!({"url": link, "status": code, "found_on": source}));
                }
                500..=599 => {
                    server_errors.push(json!({"url": link, "status": code, "found_on": source}));
                }
                code if code < 400 && !urls_equal_normalized(site_root, &link, &final_url) => {
                    redirected.push(json!({
                        "url": link,
                        "final_url": final_url,
                        "found_on": source
                    }));
                }
                _ => {}
            }
        }
        if !broken.is_empty() {
            findings.push(finding_link(
                "broken_internal_links",
                "links",
                "Битые внутренние ссылки",
                format!(
                    "Найдено битых внутренних ссылок: {}. Пользователь и поисковый робот попадают на ошибку. Примеры: {}.",
                    broken.len(),
                    broken
                        .iter()
                        .take(3)
                        .filter_map(|item| item["url"].as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                site_root.to_string(),
                json!({"count": broken.len(), "links": broken.iter().take(10).collect::<Vec<_>>()}),
                "Исправить или удалить ссылки на несуществующие страницы, настроить 301 на актуальные адреса, где это уместно.",
                "important",
                &["programmer", "content_manager"],
            ));
        }
        if !server_errors.is_empty() {
            findings.push(finding_link(
                "internal_links_server_error",
                "links",
                "Внутренние ссылки ведут на ошибки сервера",
                format!(
                    "Найдено внутренних ссылок с ответом 5xx: {}. Это мешает обходу и пользователям.",
                    server_errors.len()
                ),
                site_root.to_string(),
                json!({"count": server_errors.len(), "links": server_errors.iter().take(10).collect::<Vec<_>>()}),
                "Проверить обработчики и логи сервера для этих URL, вернуть страницу или 301/404.",
                "important",
                &["programmer"],
            ));
        }
        if !redirected.is_empty() {
            findings.push(finding_link(
                "links_redirect",
                "links",
                "Внутренние ссылки ведут на редиректы",
                format!(
                    "Найдено внутренних ссылок с редиректом: {}. Лучше сразу ссылаться на конечный URL.",
                    redirected.len()
                ),
                site_root.to_string(),
                json!({"count": redirected.len(), "links": redirected.iter().take(10).collect::<Vec<_>>()}),
                "Заменить внутренние ссылки на конечные URL без цепочки редиректов.",
                "nice_to_have",
                &["programmer", "content_manager"],
            ));
        }
    }

    // Карта фактов по нормализованным URL — пригодится для hreflang, canonical и sitemap.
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

    // Битые ресурсы страницы: картинки, скрипты, стили, iframe.
    let mut resource_urls: BTreeMap<String, String> = BTreeMap::new();
    for page in pages {
        for resource in &page.resource_urls {
            resource_urls
                .entry(resource.clone())
                .or_insert_with(|| page.url.clone());
        }
    }
    const RESOURCE_CAP: usize = 200;
    state.resources_complete = resource_urls.len() <= RESOURCE_CAP;
    if !resource_urls.is_empty() {
        let items: Vec<String> = resource_urls.keys().take(RESOURCE_CAP).cloned().collect();
        let results: Vec<(String, Result<u16, String>)> =
            futures_util::stream::iter(items.into_iter().map(|url| async move {
                let status = fetch_url(&url, UaProfile::SelfUa, 10, 512 * 1024)
                    .await
                    .map(|result| result.status)
                    .map_err(|error| error.to_string());
                (url, status)
            }))
            .buffer_unordered(6)
            .collect()
            .await;
        let mut broken = Vec::new();
        for (url, result) in results {
            match result {
                Ok(code) if code >= 400 && !matches!(code, 401 | 403 | 429) => {
                    broken.push(json!({
                        "url": url,
                        "status": code,
                        "found_on": resource_urls.get(&url)
                    }));
                }
                Err(error) if !error.contains("внутреннюю сеть") => {
                    broken.push(json!({
                        "url": url,
                        "error": error.chars().take(160).collect::<String>(),
                        "found_on": resource_urls.get(&url)
                    }));
                }
                _ => {}
            }
        }
        if !broken.is_empty() {
            findings.push(finding_link(
                "broken_resources",
                "technical",
                "Битые ресурсы страницы",
                format!(
                    "Найдено недоступных ресурсов страницы: {} (картинки, скрипты, стили, iframe). Ломается отображение и поведение сайта.",
                    broken.len()
                ),
                site_root.to_string(),
                json!({"count": broken.len(), "resources": broken.iter().take(10).collect::<Vec<_>>()}),
                "Исправить пути к ресурсам или вернуть им 200; удалить неиспользуемые подключения.",
                "important",
                &["programmer"],
            ));
        }
    }

    // Битые внешние ссылки.
    let mut external_urls: BTreeMap<String, String> = BTreeMap::new();
    for page in pages {
        for link in &page.external_links {
            external_urls
                .entry(link.clone())
                .or_insert_with(|| page.url.clone());
        }
    }
    const EXTERNAL_CAP: usize = 80;
    state.external_links_complete = external_urls.len() <= EXTERNAL_CAP;
    if !external_urls.is_empty() {
        let items: Vec<String> = external_urls.keys().take(EXTERNAL_CAP).cloned().collect();
        let results: Vec<(String, Result<u16, String>)> =
            futures_util::stream::iter(items.into_iter().map(|url| async move {
                let status = fetch_url(&url, UaProfile::SelfUa, 10, 256 * 1024)
                    .await
                    .map(|result| result.status)
                    .map_err(|error| error.to_string());
                (url, status)
            }))
            .buffer_unordered(6)
            .collect()
            .await;
        let mut broken = Vec::new();
        for (url, result) in results {
            if let Ok(code) = result {
                if code >= 400 && !matches!(code, 401 | 403 | 429) {
                    broken.push(json!({
                        "url": url,
                        "status": code,
                        "found_on": external_urls.get(&url)
                    }));
                }
            }
        }
        if !broken.is_empty() {
            findings.push(finding_link(
                "broken_external_links",
                "links",
                "Битые внешние ссылки",
                format!(
                    "Найдено недоступных внешних ссылок: {}. Они ведут пользователя на ошибку и подрывают доверие.",
                    broken.len()
                ),
                site_root.to_string(),
                json!({"count": broken.len(), "links": broken.iter().take(10).collect::<Vec<_>>()}),
                "Проверить и обновить истёкшие внешние ссылки, заменить на актуальные источники или удалить.",
                "nice_to_have",
                &["content_manager", "copywriter"],
            ));
        }
    }

    // Взаимность hreflang и доступность языковых версий.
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
    const HREFLANG_CAP: usize = 80;
    let hreflang_keys: Vec<String> = hreflang_links
        .keys()
        .filter(|target| !page_facts.contains_key(*target))
        .cloned()
        .collect();
    state.hreflang_complete = hreflang_keys.len() <= HREFLANG_CAP;
    if !hreflang_links.is_empty() {
        let to_fetch: Vec<String> = hreflang_keys.into_iter().take(HREFLANG_CAP).collect();
        type FetchedHreflang = (String, Option<(u16, Vec<String>)>);
        let fetched: Vec<FetchedHreflang> =
            futures_util::stream::iter(to_fetch.into_iter().map(|target| async move {
                let data = match fetch_html(&target, 15, 1024 * 1024).await {
                    Ok((res, _)) => {
                        let facts = analyze_fetch_result(site_root, &target, &res, false);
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
            findings.push(finding_link(
                "hreflang_no_return",
                "hreflang",
                "hreflang без взаимной ссылки",
                format!(
                    "Найдено языковых связок без обратной ссылки hreflang: {}. Поисковик может не склеить версии.",
                    missing_return.len()
                ),
                site_root.to_string(),
                json!({"examples": missing_return.iter().take(10).collect::<Vec<_>>()}),
                "Добавить взаимные hreflang на обе страницы либо убрать лишнюю ссылку.",
                "important",
                &["programmer"],
            ));
        }
        if !broken.is_empty() {
            findings.push(finding_link(
                "hreflang_broken",
                "hreflang",
                "hreflang ведёт на недоступные страницы",
                format!(
                    "Языковые версии из hreflang отвечают ошибкой: {}.",
                    broken.len()
                ),
                site_root.to_string(),
                json!({"examples": broken.iter().take(10).collect::<Vec<_>>()}),
                "Проверить адреса языковых версий и обновить hreflang на рабочие URL.",
                "important",
                &["programmer"],
            ));
        }
    }

    // Проверка целей canonical: доступность, редиректы, noindex.
    let mut canonical_targets: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for page in pages
        .iter()
        .filter(|page| is_html_content_type(&page.content_type))
    {
        let Some(raw) = page
            .canonical
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        else {
            continue;
        };
        let base_url = Url::parse(&page.final_url)
            .or_else(|_| Url::parse(&page.url))
            .unwrap_or_else(|_| site_root.clone());
        let Some(target) = normalize_url(&base_url, raw) else {
            continue;
        };
        if !same_site(site_root, &target) {
            continue;
        }
        let self_url = normalize_url(&base_url, base_url.as_str());
        if self_url.as_ref().map(|item| item.to_string()) != Some(target.to_string()) {
            canonical_targets
                .entry(target.to_string())
                .or_default()
                .push(page.url.clone());
        }
    }
    const CANONICAL_CAP: usize = 50;
    let canonical_to_fetch: Vec<String> = canonical_targets
        .keys()
        .filter(|target| !page_facts.contains_key(*target))
        .cloned()
        .collect();
    state.canonical_complete = canonical_to_fetch.len() <= CANONICAL_CAP;
    if !canonical_targets.is_empty() {
        let to_fetch: Vec<String> = canonical_to_fetch.into_iter().take(CANONICAL_CAP).collect();
        let fetched: Vec<CanonicalFetchItem> =
            futures_util::stream::iter(to_fetch.into_iter().map(|target| async move {
                let data = match fetch_html(&target, 15, 1024 * 1024).await {
                    Ok((res, _)) => {
                        let mut facts = analyze_fetch_result(site_root, &target, &res, false);
                        facts.x_robots_tag = x_robots_from_headers(&res.headers);
                        Some((res.status, res.final_url, has_noindex(&facts)))
                    }
                    Err(_) => None,
                };
                (target, data)
            }))
            .buffer_unordered(4)
            .collect()
            .await;
        let fetched_map: BTreeMap<String, Option<(u16, String, bool)>> =
            fetched.into_iter().collect();
        let mut broken = Vec::new();
        let mut redirected = Vec::new();
        let mut noindex_targets = Vec::new();
        for (target, sources) in &canonical_targets {
            let data = if let Some(page) = page_facts.get(target) {
                Some((page.status, page.final_url.clone(), has_noindex(page)))
            } else {
                fetched_map.get(target).cloned().flatten()
            };
            let Some((status, final_url, noindex)) = data else {
                continue;
            };
            if status >= 400 {
                broken.push(json!({
                    "url": target,
                    "status": status,
                    "sources": sources.iter().take(5).collect::<Vec<_>>()
                }));
                continue;
            }
            if !urls_equal_normalized(site_root, target, &final_url) {
                redirected.push(json!({
                    "url": target,
                    "final_url": final_url,
                    "sources": sources.iter().take(5).collect::<Vec<_>>()
                }));
            }
            if noindex {
                noindex_targets.push(json!({
                    "url": target,
                    "sources": sources.iter().take(5).collect::<Vec<_>>()
                }));
            }
        }
        if !broken.is_empty() {
            findings.push(finding_link(
                "canonical_broken",
                "canonical",
                "Canonical ведёт на недоступную страницу",
                format!("Canonical указывает на URL с ошибкой: {}.", broken.len()),
                site_root.to_string(),
                json!({"examples": broken.iter().take(10).collect::<Vec<_>>()}),
                "Исправить canonical на рабочий URL или убрать ссылку на несуществующую страницу.",
                "important",
                &["programmer"],
            ));
        }
        if !redirected.is_empty() {
            findings.push(finding_link(
                "canonical_redirect",
                "canonical",
                "Canonical ведёт на редирект",
                format!(
                    "Canonical указывает на URL, который редиректит: {}. Поисковик может проигнорировать такой canonical.",
                    redirected.len()
                ),
                site_root.to_string(),
                json!({"examples": redirected.iter().take(10).collect::<Vec<_>>()}),
                "Указать в canonical конечный URL без редиректа.",
                "important",
                &["programmer"],
            ));
        }
        if !noindex_targets.is_empty() {
            findings.push(finding_link(
                "canonical_noindex",
                "canonical",
                "Canonical ведёт на страницу с noindex",
                format!(
                    "Canonical указывает на страницы с noindex: {}. Страницы-источники тоже могут выпасть из индекса.",
                    noindex_targets.len()
                ),
                site_root.to_string(),
                json!({"examples": noindex_targets.iter().take(10).collect::<Vec<_>>()}),
                "Убрать noindex с целевой страницы или перестать склеивать на неё canonical.",
                "important",
                &["programmer"],
            ));
        }
    }

    // Проверка URL из sitemap: статус, редиректы, noindex, попутно граф ссылок.
    const SITEMAP_CAP: usize = 200;
    let mut sitemap_urls: Vec<String> = Vec::new();
    let mut seen_sitemap = BTreeSet::new();
    for raw in &sitemap.urls {
        if let Ok(url) = Url::parse(raw) {
            if same_site(site_root, &url) {
                if let Some(norm) = normalize_url(site_root, url.as_str()) {
                    let key = norm.to_string();
                    if seen_sitemap.insert(key.clone()) {
                        sitemap_urls.push(key);
                    }
                }
            }
        }
    }
    state.sitemap_urls_complete = !sitemap.truncated && sitemap_urls.len() <= SITEMAP_CAP;
    if !sitemap_urls.is_empty() {
        let mut linked_from_sitemap: BTreeSet<String> = BTreeSet::new();
        for page in pages {
            for link in &page.internal_links {
                linked_from_sitemap.insert(link.clone());
            }
        }
        let to_fetch: Vec<String> = sitemap_urls
            .iter()
            .filter(|url| !page_facts.contains_key(*url))
            .take(SITEMAP_CAP)
            .cloned()
            .collect();
        let fetched: Vec<SitemapFetchItem> =
            futures_util::stream::iter(to_fetch.into_iter().map(|target| async move {
                let data = match fetch_html(&target, 15, 1024 * 1024).await {
                    Ok((res, _)) => {
                        let mut facts = analyze_fetch_result(site_root, &target, &res, false);
                        facts.x_robots_tag = x_robots_from_headers(&res.headers);
                        Some((
                            res.status,
                            res.final_url,
                            has_noindex(&facts),
                            facts.internal_links,
                        ))
                    }
                    Err(_) => None,
                };
                (target, data)
            }))
            .buffer_unordered(6)
            .collect()
            .await;
        let fetched_map: BTreeMap<String, SitemapFetchData> = fetched.into_iter().collect();
        let mut errors = Vec::new();
        let mut redirected = Vec::new();
        let mut noindex_urls = Vec::new();
        for target in &sitemap_urls {
            let data = if let Some(page) = page_facts.get(target) {
                Some((
                    page.status,
                    page.final_url.clone(),
                    has_noindex(page),
                    page.internal_links.clone(),
                ))
            } else {
                fetched_map.get(target).cloned().flatten()
            };
            let Some((status, final_url, noindex, links)) = data else {
                continue;
            };
            for link in links {
                linked_from_sitemap.insert(link);
            }
            if status >= 400 || status == 0 {
                errors.push(json!({"url": target, "status": status}));
                continue;
            }
            if !urls_equal_normalized(site_root, target, &final_url) {
                redirected.push(json!({"url": target, "final_url": final_url}));
            }
            if noindex {
                noindex_urls.push(json!({"url": target}));
            }
        }
        if !errors.is_empty() {
            findings.push(finding_link(
                "sitemap_url_error",
                "sitemap",
                "В sitemap есть недоступные URL",
                format!(
                    "URL из sitemap отвечают ошибкой: {}. Поисковик будет тратить обход на битые адреса.",
                    errors.len()
                ),
                sitemap.url.clone(),
                json!({"count": errors.len(), "examples": errors.iter().take(10).collect::<Vec<_>>()}),
                "Убрать из sitemap недоступные URL или восстановить страницы; в sitemap должны быть только 200-страницы.",
                "important",
                &["programmer"],
            ));
        }
        if !redirected.is_empty() {
            findings.push(finding_link(
                "sitemap_url_redirect",
                "sitemap",
                "URL в sitemap отдают редиректы",
                format!("URL из sitemap редиректят: {}.", redirected.len()),
                sitemap.url.clone(),
                json!({"count": redirected.len(), "examples": redirected.iter().take(10).collect::<Vec<_>>()}),
                "Заменить в sitemap адреса на конечные URL без редиректа.",
                "important",
                &["programmer"],
            ));
        }
        if !noindex_urls.is_empty() {
            findings.push(finding_link(
                "sitemap_url_noindex",
                "sitemap",
                "В sitemap есть страницы с noindex",
                format!(
                    "URL из sitemap закрыты от индексации: {}. Это противоречит sitemap и размывает обход.",
                    noindex_urls.len()
                ),
                sitemap.url.clone(),
                json!({"count": noindex_urls.len(), "examples": noindex_urls.iter().take(10).collect::<Vec<_>>()}),
                "Убрать noindex-страницы из sitemap или открыть их для индексации, если они нужны в поиске.",
                "important",
                &["programmer"],
            ));
        }
        if state.sitemap_urls_complete && !sitemap_urls.is_empty() {
            let root_norm = normalize_url(site_root, site_root.as_str()).map(|u| u.to_string());
            let mut orphans: Vec<String> = sitemap_urls
                .iter()
                .filter(|url| {
                    root_norm.as_deref() != Some(url.as_str())
                        && !linked_from_sitemap.contains(*url)
                })
                .cloned()
                .collect();
            orphans.sort();
            if !orphans.is_empty() {
                findings.push(finding_link(
                    "orphan_pages",
                    "links",
                    "Страницы из sitemap без внутренних ссылок",
                    format!(
                        "В sitemap есть {} URL, на которые не ссылается ни одна проверенная страница сайта (сироты или слабо связанные страницы).",
                        orphans.len()
                    ),
                    site_root.to_string(),
                    json!({"count": orphans.len(), "examples": orphans.iter().take(20).collect::<Vec<_>>()}),
                    "Добавить внутренние ссылки на важные страницы с релевантных разделов или убрать лишние URL из sitemap.",
                    "nice_to_have",
                    &["content_manager", "programmer"],
                ));
            }
        }
    }

    // Базовые проверки безопасности по заголовкам главной.
    if let (Some(headers), Some(final_url)) = (homepage_headers, homepage_final_url) {
        if final_url.starts_with("https://") {
            let missing = [
                ("strict-transport-security", "HSTS"),
                ("x-content-type-options", "X-Content-Type-Options"),
                ("referrer-policy", "Referrer-Policy"),
                ("content-security-policy", "Content-Security-Policy"),
            ]
            .iter()
            .filter(|(header, _)| header_value(headers, header).is_none())
            .map(|(_, label)| *label)
            .collect::<Vec<_>>();
            if !missing.is_empty() {
                findings.push(finding_link(
                    "security_headers",
                    "security",
                    "Не хватает базовых security-заголовков",
                    format!(
                        "На главной не найдены заголовки: {}. Это не влияет напрямую на ранжирование, но снижает защищённость и доверие браузеров.",
                        missing.join(", ")
                    ),
                    site_root.to_string(),
                    json!({"missing": missing}),
                    "Добавить HSTS, X-Content-Type-Options: nosniff, Referrer-Policy и Content-Security-Policy на уровне сервера/приложения.",
                    "nice_to_have",
                    &["programmer"],
                ));
            }
        }
    }

    (findings, state)
}

fn lighthouse_findings(summary: &Value, target: &str, fp_suffix: &str) -> Vec<NewFinding> {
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
        let strategy = summary["strategy"].as_str().unwrap_or("mobile");
        let lcp = metrics["lcp_ms"].as_f64();
        let cls = metrics["cls"].as_f64();
        let tbt = metrics["tbt_ms"].as_f64();
        findings.push(NewFinding {
            fingerprint: format!("lighthouse:performance:{fp_suffix}"),
            check_id: "lighthouse_performance".into(),
            category: "speed".into(),
            title: if score < 50 {
                format!("Низкая оценка Lighthouse Performance: {score}/100")
            } else {
                format!("Lighthouse Performance требует улучшений: {score}/100")
            },
            description: format!(
                "Локальный Lighthouse ({strategy}, {target}): Performance {score}/100, LCP {}, CLS {}, TBT {}. Возможности ускорения: {}.",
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
            target: target.to_string(),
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
    if let Some(score) = scores["accessibility"].as_i64().filter(|score| *score < 90) {
        let failures = summary["accessibility_failures"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let titles: Vec<String> = failures
            .iter()
            .filter_map(|item| item["title"].as_str().map(str::to_string))
            .collect();
        findings.push(NewFinding {
            fingerprint: format!("lighthouse:accessibility:{fp_suffix}"),
            check_id: "lighthouse_accessibility".into(),
            category: "technical".into(),
            title: format!("Lighthouse Accessibility требует улучшений: {score}/100"),
            description: format!(
                "Локальный Lighthouse (mobile, {target}): Accessibility {score}/100. Основные замечания: {}.",
                if titles.is_empty() { "см. отчёт Lighthouse".to_string() } else { titles.join("; ") }
            ),
            target: target.to_string(),
            evidence: json!({"accessibility_score": score, "failures": failures.iter().take(10).collect::<Vec<_>>()}),
            recommendation: format!("Разобрать замечания доступности по отчёту Lighthouse для {target}: контраст, alt, подписи к полям, semantic HTML."),
            priority: if score < 70 { "important".into() } else { "nice_to_have".into() },
            assignees: vec!["programmer".into()],
            confidence: "confirmed".into(),
        });
    }
    if let Some(score) = scores["best_practices"]
        .as_i64()
        .filter(|score| *score < 90)
    {
        let failures = summary["best_practices_failures"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let titles: Vec<String> = failures
            .iter()
            .filter_map(|item| item["title"].as_str().map(str::to_string))
            .collect();
        findings.push(NewFinding {
            fingerprint: format!("lighthouse:best-practices:{fp_suffix}"),
            check_id: "lighthouse_best_practices".into(),
            category: "technical".into(),
            title: format!("Lighthouse Best Practices требует улучшений: {score}/100"),
            description: format!(
                "Локальный Lighthouse (mobile, {target}): Best Practices {score}/100. Замечания: {}.",
                if titles.is_empty() { "см. отчёт Lighthouse".to_string() } else { titles.join("; ") }
            ),
            target: target.to_string(),
            evidence: json!({"best_practices_score": score, "failures": failures.iter().take(10).collect::<Vec<_>>()}),
            recommendation: format!("Исправить замечания Best Practices по отчёту Lighthouse для {target}: устаревшие API, ошибки консоли, безопасность ресурсов."),
            priority: "nice_to_have".into(),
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
        let strategy = summary["strategy"].as_str().unwrap_or("mobile");
        let titles: Vec<String> = seo_failures
            .iter()
            .filter_map(|item| item["title"].as_str().map(str::to_string))
            .collect();
        findings.push(NewFinding {
            fingerprint: format!("lighthouse:seo:{fp_suffix}"),
            check_id: "lighthouse_seo".into(),
            category: "technical".into(),
            title: "Lighthouse SEO: есть проваленные проверки".into(),
            description: format!(
                "Локальный Lighthouse ({strategy}, {target}) нашёл проблемы SEO, не покрытые базовыми проверками: {}.",
                titles.join("; ")
            ),
            target: target.to_string(),
            evidence: json!({
                "seo_score": scores["seo"],
                "failures": seo_failures.iter().take(10).collect::<Vec<_>>()
            }),
            recommendation: format!(
                "Исправить по отчёту Lighthouse для {target}: {}; полный JSON доступен через artifact_read или повторный lighthouse_audit.",
                titles.join("; ")
            ),
            priority: "important".into(),
            assignees: vec!["programmer".into()],
            confidence: "confirmed".into(),
        });
    }
    let console_errors = summary["console_errors"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !console_errors.is_empty() {
        findings.push(NewFinding {
            fingerprint: format!("lighthouse:console:{fp_suffix}"),
            check_id: "lighthouse_console_errors".into(),
            category: "technical".into(),
            title: "Ошибки JavaScript в консоли".into(),
            description: format!(
                "В браузере на {target} зафиксировано ошибок в консоли: {}. Ошибки JS могут ломать интерактивность и влиять на индексацию динамического контента.",
                console_errors.len()
            ),
            target: target.to_string(),
            evidence: json!({"count": console_errors.len(), "errors": console_errors.iter().take(10).collect::<Vec<_>>()}),
            recommendation: format!(
                "Открыть DevTools → Console на {target} и исправить ошибки скриптов; проверить ключевые шаблоны через lighthouse_audit."
            ),
            priority: "important".into(),
            assignees: vec!["programmer".into()],
            confidence: "confirmed".into(),
        });
    }
    findings
}

fn finding_templates(finding: &Finding) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(evidence) = finding.evidence.as_object() else {
        return out;
    };
    if let Some(items) = evidence.get("templates").and_then(Value::as_array) {
        for item in items {
            if let Some(text) = item.as_str() {
                for part in text
                    .split(", ")
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                {
                    out.insert(part.to_string());
                }
            }
        }
    }
    if let Some(items) = evidence.get("examples").and_then(Value::as_array) {
        for item in items {
            if let Some(template) = item.get("template").and_then(Value::as_str) {
                for part in template
                    .split(", ")
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                {
                    out.insert(part.to_string());
                }
            }
        }
    }
    if let Some(items) = evidence.get("pages").and_then(Value::as_array) {
        for item in items {
            if let Some(template) = item.get("template").and_then(Value::as_str) {
                out.insert(template.to_string());
            }
        }
    }
    out
}

fn is_site_check(check_id: &str) -> bool {
    matches!(
        check_id,
        "robots_missing"
            | "robots_issue"
            | "robots_block_ai"
            | "robots_blocked_urls"
            | "sitemap_missing"
            | "sitemap_issue"
            | "sitemap_no_lastmod"
            | "sitemap_url_error"
            | "sitemap_url_redirect"
            | "sitemap_url_noindex"
            | "no_https"
            | "broken_internal_links"
            | "internal_links_server_error"
            | "links_redirect"
            | "broken_resources"
            | "broken_external_links"
            | "soft_404_response"
            | "hreflang_no_return"
            | "hreflang_broken"
            | "canonical_broken"
            | "canonical_redirect"
            | "canonical_noindex"
            | "orphan_pages"
            | "lighthouse_performance"
            | "lighthouse_seo"
            | "lighthouse_console_errors"
            | "lighthouse_accessibility"
            | "lighthouse_best_practices"
            | "security_headers"
    )
}

fn can_close_finding(
    finding: &Finding,
    current_templates: &BTreeSet<String>,
    complete_checks: &BTreeSet<String>,
) -> bool {
    if is_site_check(&finding.check_id) {
        return complete_checks.contains(&finding.check_id);
    }
    let templates = finding_templates(finding);
    if templates.is_empty() {
        return false;
    }
    templates
        .iter()
        .all(|template| current_templates.contains(template))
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
    let mut blocked_by_robots: BTreeSet<String> = BTreeSet::new();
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
                    if robots.blocked_by_robots(&url) {
                        blocked_by_robots.insert(url.to_string());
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
            let facts = analyze_fetch_result(&site_root, site_root.as_str(), &result, false);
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
                        if let Some(norm) = normalize_url(&site_root, parsed.as_str()) {
                            if robots.blocked_by_robots(&norm) {
                                blocked_by_robots.insert(norm.to_string());
                                continue;
                            }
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
            if robots.blocked_by_robots(&url) {
                blocked_by_robots.insert(url.to_string());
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
            let facts = analyze_fetch_result(&site_root, url.as_str(), &result, false);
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
                        if let Some(norm) = normalize_url(&site_root, parsed.as_str()) {
                            if robots.blocked_by_robots(&norm) {
                                blocked_by_robots.insert(norm.to_string());
                                continue;
                            }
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
        if store.get_session(session_id).is_err() {
            return Err(AppError::State("сессия удалена".into()));
        }
        if let Some(delay) = robots.crawl_delay {
            if delay > 0.0 && !cache.contains_key(url.as_str()) {
                tokio::time::sleep(std::time::Duration::from_secs_f32(delay.min(3.0))).await;
            }
        }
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
                            initial_status: 200,
                            final_url: url.to_string(),
                            headers: Vec::new(),
                            body: html.into_bytes(),
                            elapsed_ms: 0,
                            truncated: false,
                            redirects: Vec::new(),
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
        let x_robots_tag = x_robots_from_headers(&res.headers);
        let mut facts = analyze_fetch_result(&site_root, url.as_str(), res, false);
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
                    facts.initial_status = res.initial_status;
                    facts.redirects = res.redirects.clone();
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

    // Локальный Lighthouse главной и ключевого шаблона через встроенный Chromium.
    let mut homepage_lighthouse = Value::Null;
    let mut homepage_lighthouse_desktop = Value::Null;
    let mut template_lighthouse: Vec<Value> = Vec::new();
    let mut lighthouse_complete = lighthouse::available();
    if lighthouse::available() {
        for (strategy, file_name, slot) in [
            ("mobile", "homepage-mobile.json", "homepage"),
            ("desktop", "homepage-desktop.json", "desktop"),
        ] {
            progress.emit(
                "running",
                "analyze",
                &format!("Запускаем локальный Lighthouse для главной ({strategy})"),
                None,
                None,
                None,
            );
            let url = site_root.to_string();
            let output = audit_dir.join("lighthouse").join(file_name);
            match lighthouse::run(&url, strategy, &output).await {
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
                    if slot == "homepage" {
                        homepage_lighthouse = summary;
                    } else {
                        homepage_lighthouse_desktop = summary;
                    }
                }
                Err(error) => {
                    lighthouse_complete = false;
                    warnings.push(format!(
                        "Lighthouse главной ({strategy}) не выполнен: {error}"
                    ));
                }
            }
        }
        if let Some(template_url) = pages
            .iter()
            .find(|page| {
                page.template != "/"
                    && page.status < 400
                    && is_html_content_type(&page.content_type)
            })
            .map(|page| page.url.clone())
        {
            progress.emit(
                "running",
                "analyze",
                &format!("Запускаем локальный Lighthouse для шаблона {template_url}"),
                None,
                None,
                None,
            );
            let output = audit_dir.join("lighthouse").join(format!(
                "template-mobile-{}.json",
                hash_short(&template_url)
            ));
            match lighthouse::run(&template_url, "mobile", &output).await {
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
                    template_lighthouse.push(summary);
                }
                Err(error) => {
                    lighthouse_complete = false;
                    warnings.push(format!("Lighthouse шаблона не выполнен: {error}"));
                }
            }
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
    deterministic.extend(lighthouse_findings(&homepage_lighthouse, "/", "site"));
    if !homepage_lighthouse_desktop.is_null() {
        deterministic.extend(lighthouse_findings(
            &homepage_lighthouse_desktop,
            "/",
            "desktop",
        ));
    }
    for (index, summary) in template_lighthouse.iter().enumerate() {
        let target = summary["url"].as_str().unwrap_or("/");
        let suffix = format!("template-{}-{index}", hash_short(target));
        deterministic.extend(lighthouse_findings(summary, target, &suffix));
    }
    let homepage_headers = cache
        .get(site_root.as_str())
        .map(|result| result.headers.clone());
    let (extra_findings, extra_state) = extra_network_findings(
        &site_root,
        &excluded_sections,
        &pages,
        &sitemap,
        homepage_headers.as_deref(),
        homepage_final_url.as_deref(),
    )
    .await;
    deterministic.extend(extra_findings);
    if store.get_session(session_id).is_err() {
        return Err(AppError::State("сессия удалена".into()));
    }
    if !blocked_by_robots.is_empty() {
        let examples: Vec<&String> = blocked_by_robots.iter().take(20).collect();
        deterministic.push(finding_link(
            "robots_blocked_urls",
            "robots",
            "robots.txt закрывает URL из sitemap и ссылок",
            format!(
                "Найдено {} URL из sitemap или внутренних ссылок, закрытых правилами robots.txt. Поисковик не сможет их обойти.",
                blocked_by_robots.len()
            ),
            "/robots.txt".into(),
            json!({"count": blocked_by_robots.len(), "examples": examples}),
            "Проверить правила Disallow в robots.txt: открыть важные разделы и ресурсы, которые должны индексироваться, оставив закрытыми только служебные.",
            "important",
            &["programmer"],
        ));
    }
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
    let current_templates: BTreeSet<String> =
        pages.iter().map(|page| page.template.clone()).collect();
    let mut complete_checks: BTreeSet<String> = BTreeSet::new();
    for check in [
        "robots_missing",
        "robots_issue",
        "robots_block_ai",
        "robots_blocked_urls",
        "sitemap_missing",
        "sitemap_issue",
        "sitemap_no_lastmod",
    ] {
        complete_checks.insert(check.to_string());
    }
    if homepage_fetched {
        complete_checks.insert("no_https".into());
        if homepage_final_url
            .as_deref()
            .is_some_and(|url| url.starts_with("https://"))
        {
            complete_checks.insert("security_headers".into());
        }
    }
    if extra_state.soft404_checked {
        complete_checks.insert("soft_404_response".into());
    }
    if extra_state.broken_links_complete {
        for check in [
            "broken_internal_links",
            "internal_links_server_error",
            "links_redirect",
        ] {
            complete_checks.insert(check.into());
        }
    }
    if extra_state.hreflang_complete {
        complete_checks.insert("hreflang_no_return".into());
        complete_checks.insert("hreflang_broken".into());
    }
    if extra_state.canonical_complete {
        for check in [
            "canonical_broken",
            "canonical_redirect",
            "canonical_noindex",
        ] {
            complete_checks.insert(check.into());
        }
    }
    if extra_state.sitemap_urls_complete {
        for check in [
            "sitemap_url_error",
            "sitemap_url_redirect",
            "sitemap_url_noindex",
            "orphan_pages",
        ] {
            complete_checks.insert(check.into());
        }
    }
    if extra_state.resources_complete {
        complete_checks.insert("broken_resources".into());
    }
    if extra_state.external_links_complete {
        complete_checks.insert("broken_external_links".into());
    }
    if lighthouse_complete && !homepage_lighthouse.is_null() {
        for check in [
            "lighthouse_performance",
            "lighthouse_seo",
            "lighthouse_console_errors",
            "lighthouse_accessibility",
            "lighthouse_best_practices",
        ] {
            complete_checks.insert(check.into());
        }
    }
    let mut fixed_count = 0usize;
    for old in &old_open {
        if produced.contains(&old.fingerprint) || old.status != "open" {
            continue;
        }
        if is_deterministic_check(&old.check_id)
            && can_close_finding(old, &current_templates, &complete_checks)
        {
            let _ = store.set_finding_run(old.id, audit_id, "fixed");
            let _ = store.set_finding_status(old.id, "fixed");
            fixed_count += 1;
        } else {
            let _ = store.set_finding_run(old.id, audit_id, "not_checked");
        }
    }

    let all_findings = store.findings_for_run(audit_id)?;
    let active = |f: &Finding| {
        f.status != "ignored"
            && !matches!(
                f.run_status.as_deref(),
                Some("fixed" | "not_checked" | "ignored")
            )
    };
    let blocker = all_findings
        .iter()
        .filter(|f| active(f) && f.priority == "blocker")
        .count();
    let important = all_findings
        .iter()
        .filter(|f| active(f) && f.priority == "important")
        .count();
    let nice = all_findings
        .iter()
        .filter(|f| active(f) && f.priority == "nice_to_have")
        .count();
    let still_open = all_findings
        .iter()
        .filter(|f| f.run_status.as_deref() == Some("still_open"))
        .count();
    let regressed = all_findings
        .iter()
        .filter(|f| f.run_status.as_deref() == Some("regressed"))
        .count();
    let not_checked_count = all_findings
        .iter()
        .filter(|f| f.run_status.as_deref() == Some("not_checked"))
        .count();
    let audit_run_number = store.list_audits(session_id)?.len();
    let lh_status = if !lighthouse::available() {
        "not_checked"
    } else if lighthouse_complete && !homepage_lighthouse.is_null() {
        "checked"
    } else {
        "partial"
    };
    let checks = json!([
        {"id": "robots", "label": "robots.txt и запреты обхода", "status": "checked"},
        {"id": "sitemap", "label": "sitemap.xml", "status": if sitemap.truncated { "partial" } else { "checked" }, "note": if sitemap.truncated { "часть sitemap не проверена из-за лимита" } else { "" }},
        {"id": "availability", "label": "Доступность и редиректы", "status": if homepage_fetched { "checked" } else { "not_checked" }},
        {"id": "pages", "label": "HTML-проверки страниц", "status": if pages.is_empty() { "not_checked" } else { "checked" }},
        {"id": "canonical", "label": "Canonical", "status": if extra_state.canonical_complete { "checked" } else { "partial" }},
        {"id": "hreflang", "label": "hreflang", "status": if extra_state.hreflang_complete { "checked" } else { "partial" }},
        {"id": "internal_links", "label": "Внутренние ссылки", "status": if extra_state.broken_links_complete { "checked" } else { "partial" }},
        {"id": "resources", "label": "Ресурсы страниц", "status": if extra_state.resources_complete { "checked" } else { "partial" }},
        {"id": "external_links", "label": "Внешние ссылки", "status": if extra_state.external_links_complete { "checked" } else { "partial" }},
        {"id": "sitemap_urls", "label": "URL из sitemap (статусы, редиректы, noindex)", "status": if extra_state.sitemap_urls_complete { "checked" } else { "partial" }},
        {"id": "lighthouse", "label": "Локальный Lighthouse (главная mobile/desktop, шаблон)", "status": lh_status},
        {"id": "speed_metrics", "label": "Замер скорости Chromium", "status": if homepage_metrics.is_object() { "checked" } else { "not_checked" }},
        {"id": "security_headers", "label": "Security-заголовки", "status": if complete_checks.contains("security_headers") { "checked" } else { "not_checked" }},
        {"id": "structured_data", "label": "Структурированная разметка (JSON-LD, Microdata, RDFa)", "status": if pages.is_empty() { "not_checked" } else { "checked" }},
        {"id": "skills", "label": "Анализ по скиллам и контенту моделью", "status": "agent"}
    ]);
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
        "homepage_lighthouse_desktop": homepage_lighthouse_desktop,
        "template_lighthouse": template_lighthouse,
        "audit_run_number": audit_run_number,
        "blocked_by_robots": blocked_by_robots.len(),
        "blocked_urls_sample": blocked_by_robots.iter().take(20).collect::<Vec<_>>(),
        "checks": checks,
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
        "total": all_findings.iter().filter(|f| active(f)).count(),
        "blocker": blocker,
        "important": important,
        "nice_to_have": nice,
        "new": new_count,
        "still_open": still_open,
        "regressed": regressed,
        "fixed": fixed_count,
        "not_checked": not_checked_count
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
            // Сохраняем охват до генерации PDF, иначе промежуточный отчёт его не увидит.
            store.finish_audit(audit_id, "complete", Some(&coverage), Some(&summary), None)?;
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
    let mut not_checked = Vec::new();
    for (fp, item) in &new_map {
        let run_status = item.run_status.as_deref().unwrap_or("");
        match run_status {
            "new" => added.push(json!({"id": item.id, "title": item.title, "priority": item.priority, "fingerprint": fp})),
            "fixed" => fixed.push(json!({"id": item.id, "title": item.title, "priority": item.priority, "fingerprint": fp})),
            "regressed" => regressed.push(json!({"id": item.id, "title": item.title, "priority": item.priority, "fingerprint": fp})),
            "not_checked" => not_checked.push(json!({"id": item.id, "title": item.title, "priority": item.priority, "fingerprint": fp})),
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
            "regressed": regressed.len(),
            "not_checked": not_checked.len()
        },
        "new": added,
        "fixed": fixed,
        "remained": remained,
        "regressed": regressed,
        "not_checked": not_checked
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_html_content_type_is_not_parsed_as_html() {
        let result = FetchResult {
            status: 200,
            initial_status: 200,
            final_url: "https://example.com/file.pdf".into(),
            headers: vec![("content-type".into(), "application/pdf".into())],
            body: b"%PDF-1.7".to_vec(),
            elapsed_ms: 5,
            truncated: false,
            redirects: Vec::new(),
        };
        let facts =
            analyze_fetch_result(&base_url(), "https://example.com/file.pdf", &result, false);
        assert_eq!(facts.content_type, "application/pdf");
        assert!(facts.title.is_none());
        assert!(!is_html_content_type(&facts.content_type));
    }

    #[test]
    fn scoped_audit_does_not_close_findings_from_unchecked_templates() {
        let finding = Finding {
            id: 1,
            session_id: 1,
            fingerprint: "meta_missing_description:site".into(),
            check_id: "meta_missing_description".into(),
            category: "meta".into(),
            title: "Нет description".into(),
            description: String::new(),
            target: "/blog".into(),
            evidence: json!({"templates": ["/blog"]}),
            recommendation: String::new(),
            priority: "important".into(),
            assignees: vec![],
            confidence: "confirmed".into(),
            status: "open".into(),
            first_audit_id: Some(1),
            last_audit_id: Some(1),
            created_at: String::new(),
            updated_at: String::new(),
            run_status: None,
        };
        let current: BTreeSet<String> = ["/catalog"].iter().map(|s| s.to_string()).collect();
        let complete: BTreeSet<String> =
            ["broken_internal_links".to_string()].into_iter().collect();
        assert!(!can_close_finding(&finding, &current, &complete));
        let current: BTreeSet<String> = ["/blog"].iter().map(|s| s.to_string()).collect();
        assert!(can_close_finding(&finding, &current, &complete));
    }

    fn base_url() -> Url {
        Url::parse("https://example.com/").unwrap()
    }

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
