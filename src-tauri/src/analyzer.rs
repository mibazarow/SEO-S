use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use reqwest::Url;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::error::AppError;
use crate::net::{fetch_url, UaProfile};
use crate::store::NewFinding;
use crate::urls::{normalize_url, same_site, site_host, template_of};

pub const AI_CRAWLERS: &[&str] = &[
    "GPTBot",
    "OAI-SearchBot",
    "ChatGPT-User",
    "ClaudeBot",
    "Claude-Web",
    "anthropic-ai",
    "PerplexityBot",
    "Google-Extended",
    "CCBot",
    "Bytespider",
    "YandexGPT",
    "YandexAdditionalBot",
];

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PageFacts {
    pub url: String,
    pub final_url: String,
    pub template: String,
    pub status: u16,
    pub elapsed_ms: u64,
    pub size_bytes: usize,
    pub content_type: String,
    pub title: Option<String>,
    pub meta_description: Option<String>,
    pub meta_robots: Option<String>,
    pub canonical: Option<String>,
    pub lang: Option<String>,
    pub viewport: bool,
    pub h1: Vec<String>,
    pub h1_count: usize,
    pub h2_count: usize,
    pub word_count: usize,
    pub text_len: usize,
    pub text_sample: String,
    pub images_total: usize,
    pub images_no_alt: usize,
    pub internal_links: Vec<String>,
    pub external_links: Vec<String>,
    pub has_og: bool,
    pub has_twitter: bool,
    pub jsonld_count: usize,
    pub jsonld_invalid: usize,
    pub jsonld_types: Vec<String>,
    pub hreflang: Vec<(String, String)>,
    pub has_analytics: bool,
    pub js_heavy: bool,
    pub rendered: bool,
}

pub fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn hash_short(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    digest
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn analyze_html(
    base: &Url,
    request_url: &str,
    final_url: &str,
    status: u16,
    html: &str,
    elapsed_ms: u64,
    rendered: bool,
) -> PageFacts {
    let document = Html::parse_document(html);
    let request_target = Url::parse(request_url).unwrap_or_else(|_| base.clone());
    let doc_base = Url::parse(final_url).unwrap_or_else(|_| request_target.clone());
    let select = |query: &str| Selector::parse(query).ok();

    let text_of_first = |query: &str| -> Option<String> {
        let selector = select(query)?;
        document
            .select(&selector)
            .next()
            .map(|element| collapse_ws(&element.text().collect::<Vec<_>>().join(" ")))
            .filter(|text| !text.is_empty())
    };

    let title = text_of_first("title");
    let meta_description = select("meta[name='description']")
        .and_then(|selector| document.select(&selector).next())
        .and_then(|element| element.value().attr("content"))
        .map(collapse_ws);
    let meta_robots = select("meta[name='robots'], meta[name='googlebot']")
        .and_then(|selector| document.select(&selector).next())
        .and_then(|element| element.value().attr("content"))
        .map(|value| value.to_lowercase());
    let canonical = select("link[rel='canonical']")
        .and_then(|selector| document.select(&selector).next())
        .and_then(|element| element.value().attr("href"))
        .map(str::to_string);
    let lang = select("html")
        .and_then(|selector| document.select(&selector).next())
        .and_then(|element| element.value().attr("lang"))
        .map(str::to_string);
    let viewport = select("meta[name='viewport']")
        .and_then(|selector| document.select(&selector).next())
        .is_some();

    let h1_selector = select("h1");
    let h1: Vec<String> = h1_selector
        .as_ref()
        .map(|selector| {
            document
                .select(selector)
                .map(|element| collapse_ws(&element.text().collect::<Vec<_>>().join(" ")))
                .filter(|text| !text.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let h2_count = select("h2")
        .as_ref()
        .map(|selector| document.select(selector).count())
        .unwrap_or(0);

    let body_text = select("body")
        .and_then(|selector| document.select(&selector).next())
        .map(|element| collapse_ws(&element.text().collect::<Vec<_>>().join(" ")))
        .unwrap_or_default();
    let word_count = body_text.split_whitespace().count();
    let text_len = body_text.chars().count();
    let text_sample: String = body_text.chars().take(1200).collect();

    let mut internal_links = Vec::new();
    let mut external_links = Vec::new();
    let mut seen_internal = BTreeSet::new();
    let mut seen_external = BTreeSet::new();
    let mut has_analytics = false;
    if let Some(selector) = select("a[href]") {
        for element in document.select(&selector) {
            let Some(href) = element.value().attr("href") else {
                continue;
            };
            let Some(url) = normalize_url(&doc_base, href) else {
                continue;
            };
            if same_site(base, &url) {
                let text = url.to_string();
                if seen_internal.len() < 800 && seen_internal.insert(text.clone()) {
                    internal_links.push(text);
                }
            } else if seen_external.len() < 100 && seen_external.insert(url.to_string()) {
                external_links.push(url.to_string());
            }
        }
    }
    let mut images_total = 0;
    let mut images_no_alt = 0;
    if let Some(selector) = select("img") {
        for element in document.select(&selector) {
            images_total += 1;
            let alt = element.value().attr("alt").map(str::trim).unwrap_or("");
            if alt.is_empty() {
                images_no_alt += 1;
            }
        }
    }

    let mut has_og = false;
    let mut has_twitter = false;
    if let Some(selector) = select("meta[property], meta[name]") {
        for element in document.select(&selector) {
            let key = element
                .value()
                .attr("property")
                .or_else(|| element.value().attr("name"))
                .unwrap_or("")
                .to_lowercase();
            if key.starts_with("og:") {
                has_og = true;
            }
            if key.starts_with("twitter:") {
                has_twitter = true;
            }
        }
    }

    let mut jsonld_count = 0;
    let mut jsonld_invalid = 0;
    let mut jsonld_types = Vec::new();
    if let Some(selector) = select("script[type='application/ld+json']") {
        for element in document.select(&selector) {
            jsonld_count += 1;
            let raw = element.text().collect::<Vec<_>>().join("");
            match serde_json::from_str::<Value>(&raw) {
                Ok(value) => collect_jsonld_types(&value, &mut jsonld_types),
                Err(_) => jsonld_invalid += 1,
            }
        }
    }

    let mut hreflang = Vec::new();
    if let Some(selector) = select("link[rel='alternate'][hreflang]") {
        for element in document.select(&selector) {
            if let (Some(lang), Some(href)) = (
                element.value().attr("hreflang"),
                element.value().attr("href"),
            ) {
                hreflang.push((lang.to_string(), href.to_string()));
                if hreflang.len() >= 50 {
                    break;
                }
            }
        }
    }
    if let Some(selector) = select("script[src]") {
        for element in document.select(&selector) {
            let src = element.value().attr("src").unwrap_or("").to_lowercase();
            if src.contains("mc.yandex.ru")
                || src.contains("googletagmanager.com")
                || src.contains("google-analytics.com")
            {
                has_analytics = true;
            }
        }
    }
    if let Some(selector) = select("script:not([src])") {
        let inline: String = document
            .select(&selector)
            .flat_map(|element| element.text())
            .collect::<String>();
        if inline.contains("ym(") || inline.contains("gtag(") {
            has_analytics = true;
        }
    }
    let script_count = select("script")
        .as_ref()
        .map(|selector| document.select(selector).count())
        .unwrap_or(0);
    let js_heavy = word_count < 80 && script_count >= 2;

    PageFacts {
        url: request_url.to_string(),
        final_url: final_url.to_string(),
        template: template_of(&request_target),
        status,
        elapsed_ms,
        size_bytes: html.len(),
        content_type: "text/html".into(),
        title,
        meta_description,
        meta_robots,
        canonical,
        lang,
        viewport,
        h1_count: h1.len(),
        h1,
        h2_count,
        word_count,
        text_len,
        text_sample,
        images_total,
        images_no_alt,
        internal_links,
        external_links,
        has_og,
        has_twitter,
        jsonld_count,
        jsonld_invalid,
        jsonld_types,
        hreflang,
        has_analytics,
        js_heavy,
        rendered,
    }
}

fn collect_jsonld_types(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_jsonld_types(item, out);
            }
        }
        Value::Object(map) => {
            if let Some(kind) = map.get("@type") {
                match kind {
                    Value::String(text) => out.push(text.clone()),
                    Value::Array(items) => {
                        for item in items {
                            if let Some(text) = item.as_str() {
                                out.push(text.to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
            if let Some(graph) = map.get("@graph") {
                collect_jsonld_types(graph, out);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RobotsReport {
    pub base_url: String,
    pub status: u16,
    pub exists: bool,
    pub sitemaps: Vec<String>,
    pub groups: Vec<String>,
    pub fixed: Vec<String>,
    pub clean_params: Vec<String>,
    pub blocked_ai: Vec<String>,
    pub issues: Vec<String>,
    pub excerpt: String,
}

pub fn parse_robots(base: &Url, status: u16, body: &str) -> RobotsReport {
    let robots_url = base
        .join("/robots.txt")
        .map(|u| u.to_string())
        .unwrap_or_default();
    let mut report = RobotsReport {
        base_url: base.to_string(),
        status,
        exists: status == 200,
        excerpt: body.chars().take(2000).collect(),
        ..Default::default()
    };
    if status == 404 {
        report.issues.push("robots.txt не найден (404)".into());
    } else if status >= 400 {
        report
            .issues
            .push(format!("robots.txt вернул HTTP {status}"));
    }
    let mut current_agents: Vec<String> = Vec::new();
    let mut last_was_agent = false;
    for raw_line in body.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            last_was_agent = false;
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_lowercase();
        let value = value.trim();
        match key.as_str() {
            "user-agent" => {
                if !last_was_agent {
                    current_agents.clear();
                }
                current_agents.push(value.to_string());
                last_was_agent = true;
            }
            "disallow" | "allow" => {
                last_was_agent = false;
                if value == "/" && key == "disallow" {
                    if current_agents.iter().any(|agent| agent == "*") {
                        report.issues.push(
                            "robots.txt запрещает обход всего сайта для всех (* → Disallow: /)"
                                .into(),
                        );
                    }
                    for agent in &current_agents {
                        if AI_CRAWLERS.iter().any(|ai| ai.eq_ignore_ascii_case(agent)) {
                            report.blocked_ai.push(agent.clone());
                        }
                    }
                }
                if current_agents.iter().any(|agent| agent == "*")
                    && key == "disallow"
                    && !value.is_empty()
                {
                    report.groups.push(format!("Disallow: {value}"));
                }
            }
            "sitemap" => {
                last_was_agent = false;
                if !report.sitemaps.iter().any(|item| item == value) {
                    report.sitemaps.push(value.to_string());
                }
            }
            "crawl-delay" => {
                report.fixed.push(format!("Crawl-delay: {value}"));
            }
            "clean-param" => {
                report.clean_params.push(value.to_string());
            }
            _ => {
                last_was_agent = false;
            }
        }
    }
    if body.trim().is_empty() && status == 200 {
        report.issues.push("robots.txt пустой".into());
    }
    if report.sitemaps.is_empty() && status == 200 {
        report.issues.push("в robots.txt не указан Sitemap".into());
    }
    if !report.blocked_ai.is_empty() {
        report.blocked_ai.sort();
        report.blocked_ai.dedup();
    }
    let _ = robots_url;
    report
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SitemapReport {
    pub url: String,
    pub found: bool,
    pub status: u16,
    pub valid_xml: bool,
    pub urls: Vec<String>,
    pub sitemaps_checked: usize,
    pub issues: Vec<String>,
    pub lastmod_count: usize,
}

async fn fetch_sitemap_doc(url: &str) -> Result<(u16, String), AppError> {
    let (result, _) = crate::net::fetch_html(url, 20, 8 * 1024 * 1024).await?;
    Ok((result.status, result.text_lossy()))
}

async fn collect_sitemap(
    url: &str,
    base: &Url,
    report: &mut SitemapReport,
    depth: usize,
    visited: &mut BTreeSet<String>,
) {
    if depth > 2 || report.sitemaps_checked >= 20 || !visited.insert(url.to_string()) {
        return;
    }
    report.sitemaps_checked += 1;
    let (status, body) = match fetch_sitemap_doc(url).await {
        Ok(value) => value,
        Err(error) => {
            report.issues.push(format!("{url}: {error}"));
            return;
        }
    };
    if status != 200 {
        report.issues.push(format!("{url} вернул HTTP {status}"));
        return;
    }
    let Ok(doc) = roxmltree::Document::parse(&body) else {
        report.issues.push(format!("{url}: битый XML в sitemap"));
        return;
    };
    let root = doc.root_element().tag_name().name().to_lowercase();
    let locs: Vec<(String, bool)> = doc
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name().eq_ignore_ascii_case("loc"))
        .map(|node| {
            let text = node.text().unwrap_or("").trim().to_string();
            let is_lastmod = false;
            (text, is_lastmod)
        })
        .collect();
    if root == "sitemapindex" {
        let mut nested = Vec::new();
        for (loc, _) in locs {
            if loc.is_empty() {
                continue;
            }
            nested.push(loc);
        }
        if nested.is_empty() {
            report
                .issues
                .push(format!("{url}: sitemap-индекс без ссылок"));
        }
        for loc in nested {
            let future = Box::pin(collect_sitemap(&loc, base, report, depth + 1, visited));
            future.await;
        }
    } else if root == "urlset" {
        report.valid_xml = true;
        if locs.is_empty() {
            report.issues.push(format!("{url}: sitemap без URL"));
        }
        let mut seen = BTreeSet::new();
        for (loc, _) in locs {
            if loc.is_empty() {
                continue;
            }
            if !seen.insert(loc.clone()) {
                report.issues.push(format!("дубль URL в sitemap: {loc}"));
                continue;
            }
            if let Ok(parsed) = Url::parse(&loc) {
                if !matches!(parsed.scheme(), "http" | "https") {
                    report
                        .issues
                        .push(format!("недопустимый URL в sitemap: {loc}"));
                    continue;
                }
                if !same_site(base, &parsed) {
                    report.issues.push(format!("чужой домен в sitemap: {loc}"));
                }
            } else {
                report
                    .issues
                    .push(format!("некорректный URL в sitemap: {loc}"));
                continue;
            }
            report.urls.push(loc);
        }
        if let Some(count) = doc
            .descendants()
            .filter(|node| {
                node.is_element() && node.tag_name().name().eq_ignore_ascii_case("lastmod")
            })
            .count()
            .checked_sub(0)
        {
            report.lastmod_count += count;
        }
    } else {
        report
            .issues
            .push(format!("{url}: неизвестный корневой тег <{root}>"));
    }
}

pub async fn check_sitemaps(base: &Url, robots: &RobotsReport) -> SitemapReport {
    let mut candidates: Vec<String> = robots.sitemaps.clone();
    if candidates.is_empty() {
        if let Ok(url) = base.join("/sitemap.xml") {
            candidates.push(url.to_string());
        }
    }
    let mut report = SitemapReport {
        url: candidates.first().cloned().unwrap_or_default(),
        ..Default::default()
    };
    let mut visited = BTreeSet::new();
    for url in candidates {
        let future = Box::pin(collect_sitemap(&url, base, &mut report, 0, &mut visited));
        future.await;
    }
    report.found = report.sitemaps_checked > 0 && !report.urls.is_empty();
    if report.urls.is_empty() && report.issues.is_empty() {
        report.issues.push("sitemap не найден или пуст".into());
    }
    if report.urls.len() > 50_000 {
        report
            .issues
            .push("в sitemap больше 50 000 URL — превышен лимит протокола".into());
    }
    report.status = if report.found { 200 } else { 0 };
    report
}

pub async fn fetch_robots(base: &Url) -> RobotsReport {
    let url = base
        .join("/robots.txt")
        .map(|u| u.to_string())
        .unwrap_or_default();
    match fetch_url(&url, UaProfile::SelfUa, 15, 1024 * 1024).await {
        Ok(result) => parse_robots(base, result.status, &result.text_lossy()),
        Err(error) => {
            let mut report = parse_robots(base, 0, "");
            report.exists = false;
            report
                .issues
                .push(format!("robots.txt не получен: {error}"));
            report
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finding(
    fingerprint: String,
    check_id: &str,
    category: &str,
    title: impl Into<String>,
    description: impl Into<String>,
    target: impl Into<String>,
    evidence: Value,
    recommendation: impl Into<String>,
    priority: &str,
    assignees: &[&str],
) -> NewFinding {
    NewFinding {
        fingerprint,
        check_id: check_id.to_string(),
        category: category.to_string(),
        title: title.into(),
        description: description.into(),
        target: target.into(),
        evidence,
        recommendation: recommendation.into(),
        priority: priority.to_string(),
        assignees: assignees.iter().map(|role| role.to_string()).collect(),
        confidence: "confirmed".into(),
    }
}

fn push_site_findings(
    base: &Url,
    robots: &RobotsReport,
    sitemap: &SitemapReport,
    pages: &[PageFacts],
    findings: &mut Vec<NewFinding>,
) {
    let host = site_host(base);
    if !robots.exists {
        findings.push(finding(
            "robots:missing:site".into(),
            "robots_missing",
            "robots",
            "robots.txt не найден",
            format!("Файл /robots.txt на {host} недоступен (HTTP {}). Поисковики не получают директив обхода и ссылки на sitemap.", robots.status),
            "/robots.txt",
            json!({"status": robots.status, "issues": robots.issues}),
            "Создать /robots.txt: разрешить обход нужных разделов, закрыть служебные, указать Sitemap: <url>.",
            "important",
            &["programmer"],
        ));
    } else {
        for (index, issue) in robots.issues.iter().enumerate() {
            findings.push(finding(
                format!("robots:issue:{}", hash_short(issue)),
                "robots_issue",
                "robots",
                "Проблема в robots.txt",
                issue.clone(),
                "/robots.txt",
                json!({"issue": issue, "excerpt": robots.excerpt.chars().take(300).collect::<String>()}),
                "Проверить директивы robots.txt: не закрывать важные разделы, добавить Sitemap, не ломать синтаксис.",
                "important",
                &["programmer"],
            ));
            let _ = index;
        }
        if !robots.blocked_ai.is_empty() {
            findings.push(finding(
                "robots:ai_blocked:site".into(),
                "robots_block_ai",
                "ai_search",
                "AI-краулеры закрыты в robots.txt",
                format!("В robots.txt запрещён обход AI-краулеров: {}. Сайт может хуже попадать в ответы AI-поиска.", robots.blocked_ai.join(", ")),
                "/robots.txt",
                json!({"blocked": robots.blocked_ai}),
                "Если важна видимость в AI-поиске (ChatGPT, Perplexity, Яндекс Нейро) — открыть нужных AI-краулеров; если это осознанное решение — оставить как есть.",
                "nice_to_have",
                &["marketer", "programmer"],
            ));
        }
    }
    if sitemap.urls.is_empty() {
        findings.push(finding(
            "sitemap:missing:site".into(),
            "sitemap_missing",
            "sitemap",
            "Sitemap не найден или не отдаёт URL",
            format!("Проверка sitemap на {host} не дала ни одного URL. Причины: {}", if sitemap.issues.is_empty() { "файл отсутствует или пуст".into() } else { sitemap.issues.join("; ") }),
            "/sitemap.xml",
            json!({"issues": sitemap.issues, "checked": sitemap.sitemaps_checked}),
            "Собрать актуальный sitemap.xml из индексируемых страниц, отдавать 200 и указать его в robots.txt.",
            "important",
            &["programmer"],
        ));
    } else {
        for issue in &sitemap.issues {
            findings.push(finding(
                format!("sitemap:issue:{}", hash_short(issue)),
                "sitemap_issue",
                "sitemap",
                "Проблема в sitemap",
                issue.clone(),
                sitemap.url.clone(),
                json!({"issue": issue, "checked": sitemap.sitemaps_checked}),
                "Исправить sitemap: валидный XML, только 200/индексируемые URL своего домена, актуальный lastmod, без дублей.",
                "important",
                &["programmer"],
            ));
        }
        if sitemap.lastmod_count == 0 {
            findings.push(finding(
                "sitemap:no_lastmod:site".into(),
                "sitemap_no_lastmod",
                "sitemap",
                "В sitemap отсутствует lastmod",
                "Ни у одного URL в sitemap нет lastmod — поисковику сложнее понять, что страницы обновились.",
                "/sitemap.xml",
                json!({"urls": sitemap.urls.len()}),
                "Добавить честный lastmod (дату реального изменения страницы).",
                "nice_to_have",
                &["programmer"],
            ));
        }
    }

    // Общие проверки по страницам и шаблонам.
    let mut title_groups: BTreeMap<String, Vec<&PageFacts>> = BTreeMap::new();
    let mut desc_groups: BTreeMap<String, Vec<&PageFacts>> = BTreeMap::new();
    for page in pages {
        if page.status >= 400 {
            findings.push(finding(
                format!("status:{}:{}", page.status, page.template),
                "page_error_status",
                "status",
                format!("Страницы шаблона {} отвечают ошибкой {}", page.template, page.status),
                format!("При обходе страница {} вернула HTTP {}. Это мешает индексации и пользователям.", page.url, page.status),
                page.template.clone(),
                json!({"url": page.url, "status": page.status, "template": page.template}),
                "Проверить маршрут/шаблон: страница должна отдавать 200 или 301 туда, где есть контент; 404/410 — только для реально удалённых.",
                if page.status >= 500 { "blocker" } else { "important" },
                &["programmer"],
            ));
        }
        if page
            .meta_description
            .as_deref()
            .is_none_or(|v| v.trim().is_empty())
        {
            findings.push(finding(
                format!("meta:no_description:{}", page.template),
                "meta_missing_description",
                "meta",
                format!("Нет meta description в шаблоне {}", page.template),
                format!("У страниц шаблона {} (пример: {}) не заполнен meta description. Поисковик формирует сниппет сам, кликабельность падает.", page.template, page.url),
                page.template.clone(),
                json!({"url": page.url, "count": pages.iter().filter(|p| p.template == page.template && p.meta_description.as_deref().unwrap_or("").trim().is_empty()).count()}),
                "Заполнить уникальный description (примерно 120–160 символов) с сутью страницы и призывом к действию.",
                "important",
                &["copywriter", "programmer"],
            ));
        }
        if !page.viewport {
            findings.push(finding(
                format!("mobile:viewport:{}", page.template),
                "mobile_no_viewport",
                "mobile",
                format!("Нет viewport в шаблоне {}", page.template),
                format!("Страница {} не содержит meta viewport — мобильная версия будет масштабироваться неправильно.", page.url),
                page.template.clone(),
                json!({"url": page.url}),
                "Добавить <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">.",
                "important",
                &["programmer"],
            ));
        }
        if page.lang.as_deref().unwrap_or("").trim().is_empty() {
            findings.push(finding(
                format!("html:no_lang:{}", page.template),
                "html_no_lang",
                "technical",
                format!("Не указан lang в шаблоне {}", page.template),
                format!("У <html> на странице {} нет атрибута lang.", page.url),
                page.template.clone(),
                json!({"url": page.url}),
                "Указать корректный lang (например, ru) в шаблоне.",
                "nice_to_have",
                &["programmer"],
            ));
        }
        if page.canonical.as_deref().unwrap_or("").trim().is_empty() {
            findings.push(finding(
                format!("canonical:missing:{}", page.template),
                "canonical_missing",
                "canonical",
                format!("Нет canonical в шаблоне {}", page.template),
                format!("Страница {} не содержит rel=canonical — при параметрах и дублях поисковик может выбрать не тот URL.", page.url),
                page.template.clone(),
                json!({"url": page.url}),
                "Добавить абсолютный canonical на саму страницу (или на приоритетный URL для дублей).",
                "important",
                &["programmer"],
            ));
        }
        if page.h1_count == 0 {
            findings.push(finding(
                format!("heading:no_h1:{}", page.template),
                "h1_missing",
                "content",
                format!("Нет H1 в шаблоне {}", page.template),
                format!("На странице {} отсутствует заголовок H1.", page.url),
                page.template.clone(),
                json!({"url": page.url}),
                "Добавить один осмысленный H1, отражающий тему страницы.",
                "important",
                &["copywriter", "programmer"],
            ));
        } else if page.h1_count > 1 {
            findings.push(finding(
                format!("heading:multiple_h1:{}", page.template),
                "h1_multiple",
                "content",
                format!("Несколько H1 в шаблоне {}", page.template),
                format!(
                    "На странице {} найдено H1: {}. Поисковику сложнее понять главную тему.",
                    page.url, page.h1_count
                ),
                page.template.clone(),
                json!({"url": page.url, "h1": page.h1}),
                "Оставить один H1, остальные заголовки перевести в H2/H3.",
                "nice_to_have",
                &["copywriter", "programmer"],
            ));
        }
        if page.word_count > 0 && page.word_count < 150 && page.status < 400 {
            findings.push(finding(
                format!("content:thin:{}", page.template),
                "thin_content",
                "content",
                format!("Тонкий контент в шаблоне {}", page.template),
                format!("На странице {} всего ~{} слов. Поисковик может считать страницу малополезной.", page.url, page.word_count),
                page.template.clone(),
                json!({"url": page.url, "words": page.word_count}),
                "Дополнить страницу полезным текстом по интенту (или закрыть/объединить, если она не нужна).",
                "important",
                &["copywriter", "content_manager"],
            ));
        }
        if page.images_no_alt > 0 {
            findings.push(finding(
                format!("image:no_alt:{}", page.template),
                "image_no_alt",
                "images",
                format!("Картинки без alt в шаблоне {}", page.template),
                format!(
                    "На странице {} из {} изображений у {} пустой alt.",
                    page.url, page.images_total, page.images_no_alt
                ),
                page.template.clone(),
                json!({"url": page.url, "images": page.images_total, "no_alt": page.images_no_alt}),
                "Заполнить alt по смыслу изображения; декоративным — alt=\"\".",
                "nice_to_have",
                &["copywriter", "content_manager"],
            ));
        }
        if page.jsonld_invalid > 0 {
            findings.push(finding(
                format!("schema:invalid:{}", page.template),
                "schema_invalid",
                "schema",
                format!("Битая JSON-LD разметка в шаблоне {}", page.template),
                format!("На странице {} найдено битых JSON-LD блоков: {}. Поисковик не сможет прочитать разметку.", page.url, page.jsonld_invalid),
                page.template.clone(),
                json!({"url": page.url, "invalid": page.jsonld_invalid}),
                "Проверить JSON-LD валидатором и исправить синтаксис.",
                "important",
                &["programmer"],
            ));
        }
        if page.elapsed_ms > 2000 {
            findings.push(finding(
                format!("speed:slow:{}", page.template),
                "speed_slow_response",
                "speed",
                format!("Медленный ответ в шаблоне {}", page.template),
                format!("Страница {} отвечала {} мс — это больше 2 секунд, страдает TTFB и Core Web Vitals.", page.url, page.elapsed_ms),
                page.template.clone(),
                json!({"url": page.url, "elapsed_ms": page.elapsed_ms}),
                "Ускорить ответ сервера: кеширование, CDN, оптимизация запросов и TTFB.",
                "important",
                &["programmer"],
            ));
        }
        if page.js_heavy && !page.rendered {
            findings.push(finding(
                format!("render:js_only:{}", page.template),
                "js_content_not_rendered",
                "technical",
                format!("Страница шаблона {} почти пустая без JS", page.template),
                format!("Страница {} отдаёт мало текста в HTML и много скриптов — контент может быть не виден поисковику без рендера.", page.url),
                page.template.clone(),
                json!({"url": page.url, "words": page.word_count}),
                "Сделать контент доступным в серверном HTML (SSR/предрендер) или проверить рендер в Google/Яндекс Вебмастере.",
                "blocker",
                &["programmer"],
            ));
        }
        if let Some(title) = page.title.as_deref() {
            let norm = collapse_ws(title).to_lowercase();
            if !norm.is_empty() && page.status < 400 {
                title_groups.entry(norm).or_default().push(page);
            }
        }
        if let Some(desc) = page.meta_description.as_deref() {
            let norm = collapse_ws(desc).to_lowercase();
            if !norm.is_empty() && page.status < 400 {
                desc_groups.entry(norm).or_default().push(page);
            }
        }
        if page.status < 400 {
            let title_len = page.title.as_deref().unwrap_or("").chars().count();
            if title_len > 0 && !(15..=70).contains(&title_len) {
                findings.push(finding(
                    format!("meta:title_len:{}", page.template),
                    "title_length",
                    "meta",
                    format!("Неудачная длина title в шаблоне {}", page.template),
                    format!("Title страницы {} — {} символов (рекомендуется 30–60). В выдаче он может обрезаться или быть слишком коротким.", page.url, title_len),
                    page.template.clone(),
                    json!({"url": page.url, "title": page.title, "length": title_len}),
                    "Сделать title информативным и в пределах ~30–60 символов.",
                    "important",
                    &["copywriter", "programmer"],
                ));
            }
            if title_len == 0 {
                findings.push(finding(
                    format!("meta:no_title:{}", page.template),
                    "title_missing",
                    "meta",
                    format!("Нет title в шаблоне {}", page.template),
                    format!("Страница {} не содержит <title>.", page.url),
                    page.template.clone(),
                    json!({"url": page.url}),
                    "Добавить уникальный title в шаблон.",
                    "blocker",
                    &["copywriter", "programmer"],
                ));
            }
        }
    }
    for (title, group) in title_groups {
        if group.len() > 1 {
            let templates: BTreeSet<String> = group.iter().map(|p| p.template.clone()).collect();
            let examples: Vec<String> = group.iter().take(5).map(|p| p.url.clone()).collect();
            findings.push(finding(
                format!("meta:dup_title:{}", hash_short(&title)),
                "meta_duplicate_title",
                "meta",
                "Дублирующиеся title",
                format!("Найдено {} страниц с одинаковым title «{}». Поисковик не различает их и выбирает одну.", group.len(), group[0].title.clone().unwrap_or_default()),
                templates.iter().cloned().collect::<Vec<_>>().join(", "),
                json!({"title": group[0].title, "count": group.len(), "examples": examples}),
                "Сделать title уникальным для каждой страницы по шаблону с подстановкой названия/категории.",
                "important",
                &["copywriter", "programmer"],
            ));
        }
    }
    for (desc, group) in desc_groups {
        if group.len() > 1 {
            let templates: BTreeSet<String> = group.iter().map(|p| p.template.clone()).collect();
            let examples: Vec<String> = group.iter().take(5).map(|p| p.url.clone()).collect();
            findings.push(finding(
                format!("meta:dup_description:{}", hash_short(&desc)),
                "meta_duplicate_description",
                "meta",
                "Дублирующиеся description",
                format!("Найдено {} страниц с одинаковым description «{}». Сниппеты будут одинаковыми, поисковик может заменить их сам.", group.len(), group[0].meta_description.clone().unwrap_or_default().chars().take(120).collect::<String>()),
                templates.iter().cloned().collect::<Vec<_>>().join(", "),
                json!({"description": group[0].meta_description, "count": group.len(), "examples": examples}),
                "Сделать description уникальным для каждой страницы.",
                "important",
                &["copywriter", "programmer"],
            ));
        }
    }
    if base.scheme() == "http" {
        findings.push(finding(
            "https:site".into(),
            "no_https",
            "technical",
            "Сайт работает по HTTP",
            "Стартовый URL использует http:// вместо https://. Это влияет на доверие, безопасность и ранжирование.",
            base.to_string(),
            json!({"url": base.to_string()}),
            "Настроить HTTPS и 301-редирект со всех http-URL на https.",
            "blocker",
            &["programmer"],
        ));
    }
    let _ = Duration::from_secs(1);
}

const DETERMINISTIC_CHECKS: &[&str] = &[
    "robots_missing",
    "robots_issue",
    "robots_block_ai",
    "sitemap_missing",
    "sitemap_issue",
    "sitemap_no_lastmod",
    "page_error_status",
    "page_fetch_error",
    "meta_missing_description",
    "mobile_no_viewport",
    "html_no_lang",
    "canonical_missing",
    "h1_missing",
    "h1_multiple",
    "thin_content",
    "image_no_alt",
    "schema_invalid",
    "speed_slow_response",
    "js_content_not_rendered",
    "title_length",
    "title_missing",
    "meta_duplicate_title",
    "meta_duplicate_description",
    "no_https",
];

pub fn is_deterministic_check(check_id: &str) -> bool {
    DETERMINISTIC_CHECKS.contains(&check_id)
}

pub fn build_findings(
    base: &Url,
    robots: &RobotsReport,
    sitemap: &SitemapReport,
    pages: &[PageFacts],
) -> Vec<NewFinding> {
    let mut findings = Vec::new();
    push_site_findings(base, robots, sitemap, pages, &mut findings);
    // Убираем точные дубли fingerprint (оставляем первое).
    let mut seen = BTreeSet::new();
    findings
        .into_iter()
        .filter(|item| seen.insert(item.fingerprint.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://example.com/").unwrap()
    }

    #[test]
    fn extracts_basic_html_facts() {
        let html = r#"<html lang="ru"><head>
            <title>Пример страницы</title>
            <meta name="description" content="Описание страницы">
            <meta name="viewport" content="width=device-width">
            <link rel="canonical" href="https://example.com/page">
            <script type="application/ld+json">{"@type":"Product","name":"Товар"}</script>
            <meta property="og:title" content="t">
        </head><body>
            <h1>Главный заголовок</h1><h2>Подзаголовок</h2>
            <p>Полезный текст страницы с несколькими словами для проверки объёма.</p>
            <img src="a.jpg" alt="Картинка"><img src="b.jpg">
            <a href="/about">О нас</a><a href="https://external.example/">Внешняя</a>
        </body></html>"#;
        let facts = analyze_html(
            &base(),
            "https://example.com/page",
            "https://example.com/page",
            200,
            html,
            120,
            false,
        );
        assert_eq!(facts.title.as_deref(), Some("Пример страницы"));
        assert_eq!(facts.h1_count, 1);
        assert_eq!(facts.h2_count, 1);
        assert_eq!(facts.images_total, 2);
        assert_eq!(facts.images_no_alt, 1);
        assert!(facts.viewport);
        assert_eq!(facts.lang.as_deref(), Some("ru"));
        assert_eq!(facts.jsonld_types, vec!["Product".to_string()]);
        assert_eq!(
            facts.internal_links,
            vec!["https://example.com/about".to_string()]
        );
        assert_eq!(
            facts.external_links,
            vec!["https://external.example/".to_string()]
        );
    }

    #[test]
    fn robots_parses_sitemaps_and_blocks() {
        let body = "User-agent: *\nDisallow: /admin/\nSitemap: https://example.com/sitemap.xml\n\nUser-agent: GPTBot\nDisallow: /\n";
        let report = parse_robots(&base(), 200, body);
        assert!(report.exists);
        assert_eq!(report.sitemaps, vec!["https://example.com/sitemap.xml"]);
        assert!(report.blocked_ai.contains(&"GPTBot".to_string()));
        assert!(report.groups.contains(&"Disallow: /admin/".to_string()));
    }

    #[test]
    fn findings_catch_missing_meta_and_duplicates() {
        let mut robots = parse_robots(
            &base(),
            200,
            "User-agent: *\nSitemap: https://example.com/sitemap.xml",
        );
        robots.exists = true;
        let sitemap = SitemapReport {
            url: "https://example.com/sitemap.xml".into(),
            found: true,
            status: 200,
            valid_xml: true,
            urls: vec![
                "https://example.com/a".into(),
                "https://example.com/b".into(),
            ],
            lastmod_count: 2,
            ..Default::default()
        };
        let html = r#"<html lang="ru"><head><title>Одинаковый заголовок страницы</title><link rel="canonical" href="/x"><meta name="viewport" content="width=device-width"></head><body><h1>Заголовок</h1><p>Текст</p></body></html>"#;
        let p1 = analyze_html(
            &base(),
            "https://example.com/product/1",
            "https://example.com/product/1",
            200,
            html,
            100,
            false,
        );
        let p2 = analyze_html(
            &base(),
            "https://example.com/product/2",
            "https://example.com/product/2",
            200,
            html,
            100,
            false,
        );
        let findings = build_findings(&base(), &robots, &sitemap, &[p1, p2]);
        let checks: Vec<&str> = findings.iter().map(|f| f.check_id.as_str()).collect();
        assert!(checks.contains(&"meta_duplicate_title"));
        assert!(checks.contains(&"meta_missing_description"));
        assert!(checks.contains(&"thin_content"));
    }
}
