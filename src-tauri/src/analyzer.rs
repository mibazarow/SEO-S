use std::collections::{BTreeMap, BTreeSet};

use reqwest::Url;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::error::AppError;
use crate::net::{fetch_url, RedirectHop, UaProfile};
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
    #[serde(default)]
    pub title_count: usize,
    pub meta_description: Option<String>,
    #[serde(default)]
    pub description_count: usize,
    pub meta_robots: Option<String>,
    #[serde(default)]
    pub x_robots_tag: Option<String>,
    pub canonical: Option<String>,
    #[serde(default)]
    pub canonical_count: usize,
    pub lang: Option<String>,
    pub viewport: bool,
    pub h1: Vec<String>,
    pub h1_count: usize,
    pub h2_count: usize,
    #[serde(default)]
    pub heading_order_issues: usize,
    #[serde(default)]
    pub empty_headings: usize,
    pub word_count: usize,
    pub text_len: usize,
    pub text_sample: String,
    pub images_total: usize,
    pub images_no_alt: usize,
    #[serde(default)]
    pub images_without_dimensions: usize,
    #[serde(default)]
    pub images_legacy_format: usize,
    #[serde(default)]
    pub mixed_content: usize,
    #[serde(default)]
    pub resource_urls: Vec<String>,
    pub internal_links: Vec<String>,
    pub external_links: Vec<String>,
    #[serde(default)]
    pub internal_nofollow: usize,
    #[serde(default)]
    pub empty_anchors: usize,
    pub has_og: bool,
    pub has_twitter: bool,
    pub jsonld_count: usize,
    pub jsonld_invalid: usize,
    pub jsonld_types: Vec<String>,
    #[serde(default)]
    pub jsonld_issues: Vec<String>,
    #[serde(default)]
    pub microdata_count: usize,
    #[serde(default)]
    pub microdata_types: Vec<String>,
    #[serde(default)]
    pub microdata_issues: Vec<String>,
    #[serde(default)]
    pub rdfa_count: usize,
    #[serde(default)]
    pub rdfa_types: Vec<String>,
    #[serde(default)]
    pub rdfa_issues: Vec<String>,
    /// Все типы структурированных данных на странице: JSON-LD, Microdata и RDFa.
    #[serde(default)]
    pub structured_data_types: Vec<String>,
    /// Форматы структурированных данных: "json-ld", "microdata", "rdfa".
    #[serde(default)]
    pub structured_data_formats: Vec<String>,
    #[serde(default)]
    pub initial_status: u16,
    #[serde(default)]
    pub redirects: Vec<RedirectHop>,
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

    let title_count = select("title")
        .as_ref()
        .map(|selector| document.select(selector).count())
        .unwrap_or(0);
    let title = text_of_first("title");
    let description_count = select("meta[name='description']")
        .as_ref()
        .map(|selector| document.select(selector).count())
        .unwrap_or(0);
    let meta_description = select("meta[name='description']")
        .and_then(|selector| document.select(&selector).next())
        .and_then(|element| element.value().attr("content"))
        .map(collapse_ws);
    let meta_robots = select("meta[name='robots'], meta[name='googlebot']").and_then(|selector| {
        let values: Vec<String> = document
            .select(&selector)
            .filter_map(|element| element.value().attr("content"))
            .map(|value| value.to_lowercase())
            .collect();
        (!values.is_empty()).then(|| values.join(" "))
    });
    let canonical_count = select("link[rel='canonical']")
        .as_ref()
        .map(|selector| document.select(selector).count())
        .unwrap_or(0);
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
    let mut heading_order_issues = 0usize;
    let mut empty_headings = 0usize;
    if let Some(selector) = select("h1, h2, h3, h4, h5, h6") {
        let mut prev_level = 0u8;
        for element in document.select(&selector) {
            let level = element
                .value()
                .name()
                .chars()
                .nth(1)
                .and_then(|ch| ch.to_digit(10))
                .unwrap_or(0) as u8;
            let text = collapse_ws(&element.text().collect::<Vec<_>>().join(" "));
            if text.is_empty() {
                empty_headings += 1;
            }
            if prev_level > 0 && level > prev_level + 1 {
                heading_order_issues += 1;
            }
            prev_level = level;
        }
    }

    // Видимый текст: не считаем код скриптов/стилей и скрытые блоки контентом.
    let mut raw_text = String::new();
    if let Some(selector) = select("body") {
        if let Some(body) = document.select(&selector).next() {
            for node in body.descendants() {
                let Some(text) = node.value().as_text() else {
                    continue;
                };
                let hidden = node.ancestors().any(|parent| {
                    parent.value().as_element().is_some_and(|element| {
                        matches!(
                            element.name(),
                            "script" | "style" | "noscript" | "template" | "svg"
                        ) || element.attr("hidden").is_some()
                    })
                });
                if hidden {
                    continue;
                }
                if !raw_text.is_empty() {
                    raw_text.push(' ');
                }
                raw_text.push_str(text);
            }
        }
    }
    let body_text = collapse_ws(&raw_text);
    let word_count = body_text.split_whitespace().count();
    let text_len = body_text.chars().count();
    let text_sample: String = body_text.chars().take(6000).collect();

    let mut internal_links = Vec::new();
    let mut external_links = Vec::new();
    let mut seen_internal = BTreeSet::new();
    let mut seen_external = BTreeSet::new();
    let mut internal_nofollow = 0usize;
    let mut empty_anchors = 0usize;
    let mut has_analytics = false;
    if let Some(selector) = select("a[href]") {
        for element in document.select(&selector) {
            let Some(href) = element.value().attr("href") else {
                continue;
            };
            let Some(url) = normalize_url(&doc_base, href) else {
                continue;
            };
            let rel = element.value().attr("rel").unwrap_or("").to_lowercase();
            let nofollow = rel.split_whitespace().any(|part| part == "nofollow");
            let anchor_text = collapse_ws(&element.text().collect::<Vec<_>>().join(" "));
            if same_site(base, &url) {
                if nofollow {
                    internal_nofollow += 1;
                }
                if anchor_text.is_empty()
                    && element
                        .value()
                        .attr("aria-label")
                        .is_none_or(|v| v.trim().is_empty())
                {
                    let has_img_alt = element
                        .select(&Selector::parse("img[alt]").expect("img selector"))
                        .next()
                        .and_then(|img| img.value().attr("alt"))
                        .is_some_and(|alt| !alt.trim().is_empty());
                    if !has_img_alt {
                        empty_anchors += 1;
                    }
                }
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
    let mut images_without_dimensions = 0usize;
    let mut images_legacy_format = 0usize;
    let mut resource_urls: Vec<String> = Vec::new();
    let mut seen_resources = BTreeSet::new();
    let mut mixed_content = 0usize;
    if let Some(selector) = select("img") {
        for element in document.select(&selector) {
            images_total += 1;
            // alt="" — осознанная декоративная картинка; проблема только без атрибута alt.
            if element.value().attr("alt").is_none() {
                images_no_alt += 1;
            }
            let has_width = element
                .value()
                .attr("width")
                .is_some_and(|value| !value.trim().is_empty() && value.trim() != "0");
            let has_height = element
                .value()
                .attr("height")
                .is_some_and(|value| !value.trim().is_empty() && value.trim() != "0");
            if !has_width || !has_height {
                images_without_dimensions += 1;
            }
            if let Some(src) = element.value().attr("src") {
                let lower = src.split(['?', '#']).next().unwrap_or(src).to_lowercase();
                if lower.ends_with(".jpg")
                    || lower.ends_with(".jpeg")
                    || lower.ends_with(".png")
                    || lower.ends_with(".gif")
                {
                    images_legacy_format += 1;
                }
                if let Ok(url) = doc_base.join(src) {
                    if doc_base.scheme() == "https" && url.scheme() == "http" {
                        mixed_content += 1;
                    }
                    let text = url.to_string();
                    if seen_resources.len() < 120 && seen_resources.insert(text.clone()) {
                        resource_urls.push(text);
                    }
                }
            }
        }
    }
    // Ресурсы страницы: скрипты, стили, iframe — для проверки битых ресурсов и mixed content.
    for (query, attr) in [
        ("script[src]", "src"),
        ("link[rel='stylesheet'][href]", "href"),
        ("iframe[src]", "src"),
    ] {
        if let Some(selector) = select(query) {
            for element in document.select(&selector) {
                let Some(raw) = element.value().attr(attr) else {
                    continue;
                };
                let Ok(url) = doc_base.join(raw) else {
                    continue;
                };
                if doc_base.scheme() == "https" && url.scheme() == "http" {
                    mixed_content += 1;
                }
                let text = url.to_string();
                if seen_resources.len() < 120 && seen_resources.insert(text.clone()) {
                    resource_urls.push(text);
                }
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
    let mut jsonld_issues = Vec::new();
    if let Some(selector) = select("script[type='application/ld+json']") {
        for element in document.select(&selector) {
            jsonld_count += 1;
            let raw = element.text().collect::<Vec<_>>().join("");
            match serde_json::from_str::<Value>(&raw) {
                Ok(value) => {
                    collect_jsonld_types(&value, &mut jsonld_types);
                    collect_jsonld_issues(&value, &mut jsonld_issues);
                }
                Err(_) => jsonld_invalid += 1,
            }
        }
    }

    // Microdata: itemscope/itemtype/itemprop.
    let mut microdata_count = 0;
    let mut microdata_types = Vec::new();
    let mut microdata_issues = Vec::new();
    if let Some(selector) = select("[itemscope]") {
        for element in document.select(&selector) {
            microdata_count += 1;
            let props: BTreeSet<String> = element
                .descendants()
                .filter_map(|node| node.value().as_element())
                .filter_map(|el| el.attr("itemprop"))
                .map(|prop| {
                    prop.rsplit(['/', '#', ':'])
                        .next()
                        .unwrap_or(prop)
                        .trim()
                        .to_string()
                })
                .collect();
            if let Some(itemtype) = element.value().attr("itemtype") {
                for token in itemtype.split_whitespace() {
                    if let Some(kind) = normalize_schema_type(token) {
                        push_unique_type(&mut microdata_types, &kind);
                        let missing = missing_fields_for_kind(&kind, &|fields| {
                            fields.iter().any(|field| props.contains(*field))
                        });
                        if !missing.is_empty() {
                            let issue =
                                format!("{} (microdata): нет полей {}", kind, missing.join(", "));
                            if microdata_issues.len() < 20 && !microdata_issues.contains(&issue) {
                                microdata_issues.push(issue);
                            }
                        }
                    }
                }
            }
        }
    }
    // Если itemtype указан без itemscope, это тоже разметка — не теряем тип.
    if let Some(selector) = select("[itemtype]") {
        for element in document.select(&selector) {
            if element.value().attr("itemscope").is_none() {
                if let Some(itemtype) = element.value().attr("itemtype") {
                    for token in itemtype.split_whitespace() {
                        push_schema_type(&mut microdata_types, token);
                    }
                }
            }
        }
    }

    // RDFa: typeof (обычно вместе с vocab="https://schema.org/").
    let mut rdfa_count = 0;
    let mut rdfa_types = Vec::new();
    let mut rdfa_issues = Vec::new();
    if let Some(selector) = select("[typeof]") {
        for element in document.select(&selector) {
            let Some(typeof_attr) = element.value().attr("typeof") else {
                continue;
            };
            let tokens: Vec<&str> = typeof_attr.split_whitespace().collect();
            if tokens.is_empty() {
                continue;
            }
            rdfa_count += 1;
            let props: BTreeSet<String> = element
                .descendants()
                .filter_map(|node| node.value().as_element())
                .filter_map(|el| el.attr("property"))
                .map(|prop| {
                    prop.rsplit(['/', '#', ':'])
                        .next()
                        .unwrap_or(prop)
                        .trim()
                        .to_string()
                })
                .collect();
            for token in tokens {
                if let Some(kind) = normalize_schema_type(token) {
                    push_unique_type(&mut rdfa_types, &kind);
                    let missing = missing_fields_for_kind(&kind, &|fields| {
                        fields.iter().any(|field| props.contains(*field))
                    });
                    if !missing.is_empty() {
                        let issue = format!("{} (RDFa): нет полей {}", kind, missing.join(", "));
                        if rdfa_issues.len() < 20 && !rdfa_issues.contains(&issue) {
                            rdfa_issues.push(issue);
                        }
                    }
                }
            }
        }
    }

    let mut structured_data_formats = Vec::new();
    if jsonld_count > 0 {
        structured_data_formats.push("json-ld".to_string());
    }
    if microdata_count > 0 || !microdata_types.is_empty() {
        structured_data_formats.push("microdata".to_string());
    }
    if rdfa_count > 0 {
        structured_data_formats.push("rdfa".to_string());
    }
    let mut structured_data_types = Vec::new();
    for kind in jsonld_types
        .iter()
        .chain(microdata_types.iter())
        .chain(rdfa_types.iter())
    {
        push_unique_type(&mut structured_data_types, kind);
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
        title_count,
        meta_description,
        description_count,
        meta_robots,
        x_robots_tag: None,
        canonical,
        canonical_count,
        lang,
        viewport,
        h1_count: h1.len(),
        h1,
        h2_count,
        heading_order_issues,
        empty_headings,
        word_count,
        text_len,
        text_sample,
        images_total,
        images_no_alt,
        images_without_dimensions,
        images_legacy_format,
        mixed_content,
        resource_urls,
        internal_links,
        external_links,
        internal_nofollow,
        empty_anchors,
        has_og,
        has_twitter,
        jsonld_count,
        jsonld_invalid,
        jsonld_types,
        jsonld_issues,
        microdata_count,
        microdata_types,
        microdata_issues,
        rdfa_count,
        rdfa_types,
        rdfa_issues,
        structured_data_types,
        structured_data_formats,
        initial_status: 0,
        redirects: Vec::new(),
        hreflang,
        has_analytics,
        js_heavy,
        rendered,
    }
}

fn object_types(map: &serde_json::Map<String, Value>) -> Vec<String> {
    match map.get("@type") {
        Some(Value::String(text)) => vec![text.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn has_any_field(map: &serde_json::Map<String, Value>, fields: &[&str]) -> bool {
    fields.iter().any(|field| {
        map.get(*field).is_some_and(|value| {
            !value.is_null()
                && !matches!(value, Value::String(text) if text.trim().is_empty())
                && !matches!(value, Value::Array(items) if items.is_empty())
        })
    })
}

/// Проверяет обязательные и рекомендованные поля популярных типов JSON-LD.
fn collect_jsonld_issues(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_jsonld_issues(item, out);
            }
        }
        Value::Object(map) => {
            for kind in object_types(map) {
                let missing = missing_fields_for_kind(&kind, &|fields| has_any_field(map, fields));
                if !missing.is_empty() {
                    let issue = format!("{}: нет полей {}", kind, missing.join(", "));
                    if out.len() < 20 && !out.contains(&issue) {
                        out.push(issue);
                    }
                }
            }
            if let Some(graph) = map.get("@graph") {
                collect_jsonld_issues(graph, out);
            }
            for (key, nested) in map {
                if key == "@graph" || key == "@context" {
                    continue;
                }
                if nested.is_object() || nested.is_array() {
                    collect_jsonld_issues(nested, out);
                }
            }
        }
        _ => {}
    }
}

/// Общий список обязательных/рекомендованных полей для JSON-LD, Microdata и RDFa.
fn missing_fields_for_kind(kind: &str, has: &dyn Fn(&[&str]) -> bool) -> Vec<&'static str> {
    match kind {
        "Product" => {
            let mut fields = Vec::new();
            if !has(&["name"]) {
                fields.push("name");
            }
            if !has(&["offers", "review", "aggregateRating"]) {
                fields.push("offers/review/aggregateRating");
            }
            fields
        }
        "Offer" => {
            let mut fields = Vec::new();
            if !has(&["price", "priceSpecification"]) {
                fields.push("price");
            }
            if !has(&["priceCurrency"]) {
                fields.push("priceCurrency");
            }
            fields
        }
        "AggregateOffer" => {
            let mut fields = Vec::new();
            if !has(&["lowPrice"]) {
                fields.push("lowPrice");
            }
            if !has(&["priceCurrency"]) {
                fields.push("priceCurrency");
            }
            fields
        }
        "Article" | "BlogPosting" | "NewsArticle" => {
            let mut fields = Vec::new();
            if !has(&["headline", "name"]) {
                fields.push("headline");
            }
            if !has(&["datePublished"]) {
                fields.push("datePublished");
            }
            if !has(&["author"]) {
                fields.push("author");
            }
            fields
        }
        "Organization" | "Person" | "Service" | "Course" => {
            if has(&["name"]) {
                Vec::new()
            } else {
                vec!["name"]
            }
        }
        "LocalBusiness" => {
            let mut fields = Vec::new();
            if !has(&["name"]) {
                fields.push("name");
            }
            if !has(&["address"]) {
                fields.push("address");
            }
            fields
        }
        "BreadcrumbList" | "ItemList" => {
            if has(&["itemListElement"]) {
                Vec::new()
            } else {
                vec!["itemListElement"]
            }
        }
        "FAQPage" => {
            if has(&["mainEntity"]) {
                Vec::new()
            } else {
                vec!["mainEntity"]
            }
        }
        "Event" => {
            let mut fields = Vec::new();
            if !has(&["name"]) {
                fields.push("name");
            }
            if !has(&["startDate"]) {
                fields.push("startDate");
            }
            if !has(&["location"]) {
                fields.push("location");
            }
            fields
        }
        "Recipe" => {
            let mut fields = Vec::new();
            for (label, names) in [
                ("name", &["name"][..]),
                ("image", &["image"][..]),
                ("recipeIngredient", &["recipeIngredient"][..]),
                ("recipeInstructions", &["recipeInstructions"][..]),
            ] {
                if !has(names) {
                    fields.push(label);
                }
            }
            fields
        }
        "WebSite" => {
            let mut fields = Vec::new();
            if !has(&["name"]) {
                fields.push("name");
            }
            if !has(&["url"]) {
                fields.push("url");
            }
            fields
        }
        "VideoObject" => {
            let mut fields = Vec::new();
            for (label, names) in [
                ("name", &["name"][..]),
                ("description", &["description"][..]),
                ("thumbnailUrl", &["thumbnailUrl"][..]),
                ("uploadDate", &["uploadDate"][..]),
            ] {
                if !has(names) {
                    fields.push(label);
                }
            }
            fields
        }
        "Review" => {
            let mut fields = Vec::new();
            if !has(&["itemReviewed"]) {
                fields.push("itemReviewed");
            }
            if !has(&["reviewRating", "author"]) {
                fields.push("reviewRating/author");
            }
            fields
        }
        "HowTo" => {
            let mut fields = Vec::new();
            if !has(&["name"]) {
                fields.push("name");
            }
            if !has(&["step"]) {
                fields.push("step");
            }
            fields
        }
        "JobPosting" => {
            let mut fields = Vec::new();
            for (label, names) in [
                ("title", &["title"][..]),
                ("description", &["description"][..]),
                ("datePosted", &["datePosted"][..]),
                ("hiringOrganization", &["hiringOrganization"][..]),
            ] {
                if !has(names) {
                    fields.push(label);
                }
            }
            fields
        }
        _ => Vec::new(),
    }
}

fn valid_hreflang_code(value: &str) -> bool {
    let value = value.trim();
    if value.eq_ignore_ascii_case("x-default") {
        return true;
    }
    let mut parts = value.split('-');
    let Some(language) = parts.next() else {
        return false;
    };
    if !(2..=3).contains(&language.len()) || !language.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return false;
    }
    parts.all(|part| {
        !part.is_empty() && part.len() <= 8 && part.chars().all(|ch| ch.is_ascii_alphanumeric())
    })
}

pub fn content_type_from_headers(headers: &[(String, String)]) -> String {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.split(';').next().unwrap_or("").trim().to_lowercase())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "text/html".into())
}

pub fn is_html_content_type(value: &str) -> bool {
    let lower = value.to_lowercase();
    lower.contains("text/html") || lower.contains("application/xhtml")
}

fn looks_like_not_found_page(page: &PageFacts) -> bool {
    if page.status != 200 || page.word_count >= 200 {
        return false;
    }
    let title = page.title.as_deref().unwrap_or("").to_lowercase();
    let h1 = page
        .h1
        .first()
        .map(|v| v.to_lowercase())
        .unwrap_or_default();
    let head = format!("{title} {h1}");
    head.contains("404")
        || head.contains("страница не найдена")
        || head.contains("страница не существует")
        || head.contains("page not found")
        || head.contains("not found")
}

fn push_unique_type(out: &mut Vec<String>, kind: &str) {
    if !kind.is_empty() && !out.iter().any(|existing| existing == kind) {
        out.push(kind.to_string());
    }
}

/// Приводит https://schema.org/Article, schema:Article и Article к одному виду.
fn normalize_schema_type(raw: &str) -> Option<String> {
    let token = raw.trim().trim_end_matches('/');
    if token.is_empty() {
        return None;
    }
    let short = token.rsplit(['/', '#', ':']).next().unwrap_or(token).trim();
    (!short.is_empty()).then(|| short.to_string())
}

fn push_schema_type(out: &mut Vec<String>, raw: &str) {
    if let Some(kind) = normalize_schema_type(raw) {
        push_unique_type(out, &kind);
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
pub struct RobotsRule {
    pub agents: Vec<String>,
    pub allow: bool,
    pub pattern: String,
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
    #[serde(default)]
    pub rules: Vec<RobotsRule>,
    #[serde(default)]
    pub crawl_delay: Option<f32>,
}

fn robots_pattern_matches(pattern: &str, target: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }
    let anchored = pattern.ends_with('$');
    let pattern = pattern.trim_end_matches('$');
    if !pattern.contains('*') {
        return if anchored {
            target == pattern
        } else {
            target.starts_with(pattern)
        };
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut rest = target;
    if let Some(first) = parts.first() {
        if !rest.starts_with(first) {
            return false;
        }
        rest = &rest[first.len()..];
    }
    for part in parts.iter().skip(1).take(parts.len().saturating_sub(2)) {
        if part.is_empty() {
            continue;
        }
        match rest.find(part) {
            Some(index) => rest = &rest[index + part.len()..],
            None => return false,
        }
    }
    if let Some(last) = parts.last() {
        if parts.len() > 1 && !last.is_empty() {
            if anchored {
                rest.ends_with(last) && rest.len() == last.len()
            } else {
                rest.contains(last)
            }
        } else if anchored {
            rest.is_empty() || last.is_empty()
        } else {
            true
        }
    } else {
        true
    }
}

impl RobotsReport {
    /// Разрешает ли robots.txt обход URL для указанного агента (учитывает * и длиннейшее правило).
    pub fn is_allowed(&self, url: &Url, agent: &str) -> bool {
        if !self.exists || self.rules.is_empty() {
            return true;
        }
        let agent = agent.to_lowercase();
        let mut target = url.path().to_string();
        if let Some(query) = url.query() {
            target.push('?');
            target.push_str(query);
        }
        let mut best_len = 0usize;
        let mut best_allow = true;
        for rule in &self.rules {
            let applies = rule
                .agents
                .iter()
                .any(|item| item == "*" || item.to_lowercase() == agent);
            if !applies || rule.pattern.is_empty() {
                continue;
            }
            if robots_pattern_matches(&rule.pattern, &target) {
                let len = rule.pattern.len();
                if len > best_len || (len == best_len && rule.allow) {
                    best_len = len;
                    best_allow = rule.allow;
                }
            }
        }
        best_allow
    }

    pub fn blocked_by_robots(&self, url: &Url) -> bool {
        !self.is_allowed(url, "SEO-S-Auditor")
    }
}

pub fn parse_robots(base: &Url, status: u16, body: &str) -> RobotsReport {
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
                if !value.is_empty() {
                    current_agents.push(value.to_string());
                }
                last_was_agent = true;
            }
            "disallow" | "allow" => {
                last_was_agent = false;
                let allow = key == "allow";
                if !value.is_empty() {
                    report.rules.push(RobotsRule {
                        agents: current_agents.clone(),
                        allow,
                        pattern: value.to_string(),
                    });
                }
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
                        let lower = agent.to_lowercase();
                        if matches!(lower.as_str(), "googlebot" | "yandexbot" | "bingbot") {
                            report.issues.push(format!(
                                "robots.txt запрещает обход всего сайта для {agent}"
                            ));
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
                if let Ok(delay) = value.parse::<f32>() {
                    report.crawl_delay = Some(delay.clamp(0.0, 5.0));
                }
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
    report.issues.sort();
    report.issues.dedup();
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
    #[serde(default)]
    pub truncated: bool,
}

async fn fetch_sitemap_doc(url: &str) -> Result<(u16, String), AppError> {
    let (result, _) = crate::net::fetch_html(url, 20, 16 * 1024 * 1024).await?;
    if result.body.len() >= 2 && result.body[0] == 0x1f && result.body[1] == 0x8b {
        let mut decoder = flate2::read::GzDecoder::new(result.body.as_slice());
        let mut decoded = String::new();
        use std::io::Read;
        decoder
            .by_ref()
            .take(16 * 1024 * 1024)
            .read_to_string(&mut decoded)
            .map_err(|e| AppError::Http(format!("sitemap gzip: {e}")))?;
        return Ok((result.status, decoded));
    }
    Ok((result.status, result.text_lossy()))
}

async fn collect_sitemap(
    url: &str,
    base: &Url,
    report: &mut SitemapReport,
    depth: usize,
    visited: &mut BTreeSet<String>,
) {
    if depth > 4 || report.sitemaps_checked >= 100 || !visited.insert(url.to_string()) {
        report.truncated = true;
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
        for path in ["/sitemap.xml", "/sitemap_index.xml"] {
            if let Ok(url) = base.join(path) {
                candidates.push(url.to_string());
            }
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
    if report.truncated {
        report
            .issues
            .push("sitemap обрезан: проверено не более 100 файлов и глубины 4".into());
    }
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

struct PageIssueItem {
    label: String,
    detail: String,
    example: Option<String>,
    count: usize,
}

struct PageIssueGroup {
    category: &'static str,
    title: &'static str,
    lead: &'static str,
    recommendation: &'static str,
    priority: &'static str,
    assignees: &'static [&'static str],
    items: Vec<PageIssueItem>,
    index: BTreeMap<String, usize>,
}

fn priority_value(priority: &str) -> u8 {
    match priority {
        "blocker" => 0,
        "important" => 1,
        _ => 2,
    }
}

#[allow(clippy::too_many_arguments)]
fn add_page_issue(
    groups: &mut BTreeMap<&'static str, PageIssueGroup>,
    check_id: &'static str,
    category: &'static str,
    title: &'static str,
    lead: &'static str,
    recommendation: &'static str,
    priority: &'static str,
    assignees: &'static [&'static str],
    key: &str,
    label: &str,
    detail: String,
    example: Option<&str>,
) {
    let group = groups.entry(check_id).or_insert_with(|| PageIssueGroup {
        category,
        title,
        lead,
        recommendation,
        priority,
        assignees,
        items: Vec::new(),
        index: BTreeMap::new(),
    });
    if priority_value(priority) < priority_value(group.priority) {
        group.priority = priority;
    }
    if let Some(index) = group.index.get(key) {
        group.items[*index].count += 1;
    } else {
        let index = group.items.len();
        group.index.insert(key.to_string(), index);
        group.items.push(PageIssueItem {
            label: label.to_string(),
            detail,
            example: example.map(str::to_string),
            count: 1,
        });
    }
}

fn flush_page_issues(
    groups: BTreeMap<&'static str, PageIssueGroup>,
    findings: &mut Vec<NewFinding>,
) {
    for (check_id, group) in groups {
        let total: usize = group.items.iter().map(|item| item.count).sum();
        let labels: BTreeSet<&str> = group.items.iter().map(|item| item.label.as_str()).collect();
        let target = if labels.len() <= 6 {
            labels.iter().copied().collect::<Vec<_>>().join(", ")
        } else {
            let first: Vec<&str> = labels.iter().copied().take(6).collect();
            format!("{} и ещё {} шаблонов", first.join(", "), labels.len() - 6)
        };
        findings.push(NewFinding {
            fingerprint: format!("{check_id}:site"),
            check_id: check_id.to_string(),
            category: group.category.to_string(),
            title: group.title.to_string(),
            description: format!(
                "{} Затронуто шаблонов: {}, страниц: {}.",
                group.lead,
                labels.len(),
                total
            ),
            target,
            evidence: json!({
                "affected_pages": total,
                "templates": labels.iter().collect::<Vec<_>>(),
                "examples": group.items.iter().map(|item| json!({
                    "template": item.label,
                    "detail": item.detail,
                    "example": item.example,
                    "count": item.count,
                })).collect::<Vec<_>>(),
            }),
            recommendation: group.recommendation.to_string(),
            priority: group.priority.to_string(),
            assignees: group
                .assignees
                .iter()
                .map(|role| (*role).to_string())
                .collect(),
            confidence: "confirmed".into(),
        });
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
        if !robots.issues.is_empty() {
            findings.push(finding(
                "robots:issue:site".into(),
                "robots_issue",
                "robots",
                "Проблемы в robots.txt",
                format!("В robots.txt найдены проблемы: {}.", robots.issues.join("; ")),
                "/robots.txt",
                json!({"issues": robots.issues, "excerpt": robots.excerpt.chars().take(300).collect::<String>()}),
                "Проверить директивы robots.txt: не закрывать важные разделы, добавить Sitemap, не ломать синтаксис.",
                "important",
                &["programmer"],
            ));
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
        if !sitemap.issues.is_empty() {
            findings.push(finding(
                "sitemap:issue:site".into(),
                "sitemap_issue",
                "sitemap",
                "Проблемы в sitemap",
                format!("В sitemap найдены проблемы: {}.", sitemap.issues.join("; ")),
                sitemap.url.clone(),
                json!({"issues": sitemap.issues, "checked": sitemap.sitemaps_checked}),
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

    // Общие проверки по страницам и шаблонам: одна находка на тип ошибки,
    // описание — по шаблонам и страницам.
    let mut groups: BTreeMap<&'static str, PageIssueGroup> = BTreeMap::new();
    let mut title_groups: BTreeMap<String, Vec<&PageFacts>> = BTreeMap::new();
    let mut desc_groups: BTreeMap<String, Vec<&PageFacts>> = BTreeMap::new();
    for page in pages {
        if page.status >= 400 {
            add_page_issue(
                &mut groups,
                "page_error_status",
                "status",
                "Страницы отвечают ошибкой HTTP",
                "Часть страниц отдаёт ошибочный статус — это мешает индексации и пользователям.",
                "Проверить маршрут/шаблон: страница должна отдавать 200 или 301 туда, где есть контент; 404/410 — только для реально удалённых.",
                if page.status >= 500 { "blocker" } else { "important" },
                &["programmer"],
                &page.template,
                &page.template,
                format!("HTTP {}", page.status),
                Some(&page.url),
            );
        }
        if !is_html_content_type(&page.content_type) {
            continue;
        }
        let meta_robots = format!(
            "{} {}",
            page.meta_robots.as_deref().unwrap_or(""),
            page.x_robots_tag.as_deref().unwrap_or("")
        )
        .to_lowercase();
        let noindex = meta_robots
            .split(|ch: char| ch == ',' || ch.is_whitespace())
            .any(|token| token == "noindex" || token == "none");
        if noindex {
            add_page_issue(
                &mut groups,
                "meta_noindex",
                "indexing",
                "Страницы закрыты от индексации (noindex)",
                "В meta robots или X-Robots-Tag указан noindex — такие страницы выпадают из поиска.",
                "Убрать noindex со страниц, которые должны попадать в поиск; оставить его только для служебных и дублирующих страниц осознанно.",
                "blocker",
                &["programmer"],
                &page.template,
                &page.template,
                format!("noindex ({})", meta_robots.trim()),
                Some(&page.url),
            );
        }
        if let Some(description) = page.meta_description.as_deref() {
            let len = description.trim().chars().count();
            if len > 0 && page.status < 400 && !(70..=200).contains(&len) {
                add_page_issue(
                    &mut groups,
                    "description_length",
                    "meta",
                    "Неудачная длина description",
                    "Description короче 70 или длиннее 200 символов: сниппет может быть неинформативным или обрезаться (рекомендуется 120–160).",
                    "Написать description на 120–160 символов: суть страницы, ключевой запрос и польза для пользователя.",
                    "important",
                    &["copywriter", "programmer"],
                    &page.template,
                    &page.template,
                    format!("{} символов", len),
                    Some(&page.url),
                );
            }
        }
        if page
            .meta_description
            .as_deref()
            .is_none_or(|v| v.trim().is_empty())
        {
            add_page_issue(
                &mut groups,
                "meta_missing_description",
                "meta",
                "Не заполнен meta description",
                "У части страниц нет meta description — поисковик формирует сниппет сам, кликабельность падает.",
                "Заполнить уникальный description (примерно 120–160 символов) с сутью страницы и призывом к действию.",
                "important",
                &["copywriter", "programmer"],
                &page.template,
                &page.template,
                "description отсутствует".into(),
                Some(&page.url),
            );
        }
        if page.description_count > 1 {
            add_page_issue(
                &mut groups,
                "meta_multiple_description",
                "meta",
                "Несколько meta description",
                "На странице несколько тегов description — поисковик может выбрать не тот или проигнорировать оба.",
                "Оставить один уникальный meta description.",
                "important",
                &["programmer", "copywriter"],
                &page.template,
                &page.template,
                format!("тегов description: {}", page.description_count),
                Some(&page.url),
            );
        }
        if !page.viewport {
            add_page_issue(
                &mut groups,
                "mobile_no_viewport",
                "mobile",
                "Не указан viewport",
                "Страницы без meta viewport неправильно масштабируются на мобильных устройствах.",
                "Добавить <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">.",
                "important",
                &["programmer"],
                &page.template,
                &page.template,
                "нет meta viewport".into(),
                Some(&page.url),
            );
        }
        if page.lang.as_deref().unwrap_or("").trim().is_empty() {
            add_page_issue(
                &mut groups,
                "html_no_lang",
                "technical",
                "Не указан lang у <html>",
                "Без атрибута lang поисковику сложнее определить язык страницы.",
                "Указать корректный lang (например, ru) в шаблоне.",
                "nice_to_have",
                &["programmer"],
                &page.template,
                &page.template,
                "нет атрибута lang".into(),
                Some(&page.url),
            );
        }
        if page.canonical.as_deref().unwrap_or("").trim().is_empty() {
            add_page_issue(
                &mut groups,
                "canonical_missing",
                "canonical",
                "Нет canonical",
                "На части страниц нет rel=canonical — при параметрах и дублях поисковик может выбрать не тот URL.",
                "Добавить абсолютный canonical на саму страницу (или на приоритетный URL для дублей).",
                "important",
                &["programmer"],
                &page.template,
                &page.template,
                "rel=canonical отсутствует".into(),
                Some(&page.url),
            );
        } else if let Some(raw_canonical) = page.canonical.as_deref() {
            let raw_canonical = raw_canonical.trim();
            let parsed = Url::parse(raw_canonical)
                .or_else(|_| Url::parse(&page.final_url).and_then(|base| base.join(raw_canonical)));
            if parsed.is_err() {
                add_page_issue(
                    &mut groups,
                    "canonical_invalid",
                    "canonical",
                    "Некорректный canonical",
                    "Canonical не разбирается как URL — поисковик не сможет корректно склеить дубли.",
                    "Указать абсолютный рабочий URL в rel=canonical.",
                    "important",
                    &["programmer"],
                    &page.template,
                    &page.template,
                    format!("canonical «{}»", raw_canonical),
                    Some(&page.url),
                );
            } else if let Ok(canonical_url) = parsed {
                if !same_site(base, &canonical_url) {
                    add_page_issue(
                        &mut groups,
                        "canonical_foreign",
                        "canonical",
                        "Canonical ведёт на другой сайт",
                        "Canonical указывает на чужой домен: если это не осознанная склейка с другим сайтом, страница не будет индексироваться на своём домене.",
                        "Проверить canonical: для обычных страниц он должен вести на URL этого же сайта.",
                        "important",
                        &["programmer"],
                        &page.template,
                        &page.template,
                        format!("canonical «{}»", raw_canonical),
                        Some(&page.url),
                    );
                } else if !raw_canonical.starts_with("http://")
                    && !raw_canonical.starts_with("https://")
                {
                    add_page_issue(
                        &mut groups,
                        "canonical_relative",
                        "canonical",
                        "Относительный canonical",
                        "Canonical указан относительно — абсолютный URL надёжнее для склейки дублей.",
                        "Указать абсолютный canonical (с протоколом и доменом).",
                        "nice_to_have",
                        &["programmer"],
                        &page.template,
                        &page.template,
                        format!("canonical «{}»", raw_canonical),
                        Some(&page.url),
                    );
                }
            }
        }
        if page.canonical_count > 1 {
            add_page_issue(
                &mut groups,
                "canonical_multiple",
                "canonical",
                "Несколько canonical на странице",
                "На странице несколько rel=canonical — поисковик может проигнорировать оба или выбрать непредсказуемый.",
                "Оставить один корректный canonical на каждую страницу.",
                "important",
                &["programmer"],
                &page.template,
                &page.template,
                format!("тегов canonical: {}", page.canonical_count),
                Some(&page.url),
            );
        }
        if let Some(raw_canonical) = page.canonical.as_deref() {
            let base_url = Url::parse(&page.final_url)
                .or_else(|_| Url::parse(&page.url))
                .unwrap_or_else(|_| base.clone());
            if let (Some(self_url), Some(canonical_url)) = (
                normalize_url(&base_url, base_url.as_str()),
                normalize_url(&base_url, raw_canonical.trim()),
            ) {
                if canonical_url.to_string() != self_url.to_string() {
                    add_page_issue(
                        &mut groups,
                        "canonical_not_self",
                        "canonical",
                        "Canonical ведёт на другой URL этого сайта",
                        "Canonical указывает не на саму страницу, а на другой URL сайта. Если это не осознанная склейка дублей, страница может выпасть из индекса.",
                        "Проверить, что canonical ведёт на саму страницу; для склейки дублей убедиться, что целевой URL открывается и индексируется.",
                        "important",
                        &["programmer"],
                        &page.template,
                        &page.template,
                        format!("canonical «{}» вместо «{}»", raw_canonical.trim(), self_url),
                        Some(&page.url),
                    );
                }
            }
            if noindex {
                add_page_issue(
                    &mut groups,
                    "noindex_canonical_conflict",
                    "indexing",
                    "Одновременно noindex и canonical",
                    "Страница закрыта от индексации через noindex и одновременно указывает canonical — сигналы противоречат друг другу.",
                    "Оставить один механизм: либо noindex для служебной страницы, либо canonical для склейки дублей.",
                    "nice_to_have",
                    &["programmer"],
                    &page.template,
                    &page.template,
                    "noindex + canonical".into(),
                    Some(&page.url),
                );
            }
        }
        if page.h1_count == 0 {
            add_page_issue(
                &mut groups,
                "h1_missing",
                "content",
                "Нет H1",
                "На части страниц отсутствует заголовок H1 — поисковику сложнее понять главную тему.",
                "Добавить один осмысленный H1, отражающий тему страницы.",
                "important",
                &["copywriter", "programmer"],
                &page.template,
                &page.template,
                "H1 отсутствует".into(),
                Some(&page.url),
            );
        } else if page.h1_count > 1 {
            add_page_issue(
                &mut groups,
                "h1_multiple",
                "content",
                "Несколько H1",
                "На части страниц больше одного H1 — поисковику сложнее понять главную тему.",
                "Оставить один H1, остальные заголовки перевести в H2/H3.",
                "nice_to_have",
                &["copywriter", "programmer"],
                &page.template,
                &page.template,
                format!("H1: {}", page.h1_count),
                Some(&page.url),
            );
        }
        if page.word_count > 0 && page.word_count < 150 && page.status < 400 {
            add_page_issue(
                &mut groups,
                "thin_content",
                "content",
                "Тонкий контент",
                "На части страниц мало полезного текста — поисковик может считать их малополезными.",
                "Дополнить страницу полезным текстом по интенту (или закрыть/объединить, если она не нужна).",
                "important",
                &["copywriter", "content_manager"],
                &page.template,
                &page.template,
                format!("~{} слов", page.word_count),
                Some(&page.url),
            );
        }
        if page.images_no_alt > 0 {
            add_page_issue(
                &mut groups,
                "image_no_alt",
                "images",
                "Картинки без атрибута alt",
                "У части изображений нет атрибута alt (декоративные с alt=\"\" ошибкой не считаются).",
                "Заполнить alt по смыслу для контентных картинок; декоративным явно указать alt=\"\".",
                "nice_to_have",
                &["copywriter", "content_manager"],
                &page.template,
                &page.template,
                format!("{} из {} без alt", page.images_no_alt, page.images_total),
                Some(&page.url),
            );
        }
        if page.heading_order_issues > 0 {
            add_page_issue(
                &mut groups,
                "heading_hierarchy",
                "content",
                "Нарушена иерархия заголовков",
                "В структуре заголовков пропущены уровни (например, H1 → H3) — это затрудняет понимание структуры страницы.",
                "Выстроить заголовки по порядку H1 → H2 → H3 без пропуска уровней.",
                "nice_to_have",
                &["copywriter"],
                &page.template,
                &page.template,
                format!("пропусков уровней: {}", page.heading_order_issues),
                Some(&page.url),
            );
        }
        if page.empty_headings > 0 {
            add_page_issue(
                &mut groups,
                "heading_empty",
                "content",
                "Пустые заголовки",
                "На странице есть заголовки без текста — это шум в структуре и доступности.",
                "Удалить пустые H1–H6 или заполнить их осмысленным текстом.",
                "nice_to_have",
                &["programmer", "copywriter"],
                &page.template,
                &page.template,
                format!("пустых заголовков: {}", page.empty_headings),
                Some(&page.url),
            );
        }
        if page.status < 400
            && page.word_count >= 50
            && page.size_bytes > 0
            && page.text_len * 100 / page.size_bytes < 3
        {
            add_page_issue(
                &mut groups,
                "low_text_ratio",
                "content",
                "Мало текста относительно HTML",
                "Видимого текста очень мало по сравнению с размером HTML-кода — странице может не хватать содержательного контента.",
                "Проверить, что основной текст есть в серверном HTML, и дополнить страницу полезным контентом.",
                "nice_to_have",
                &["copywriter", "programmer"],
                &page.template,
                &page.template,
                format!("текст {} из {} байт HTML", page.text_len, page.size_bytes),
                Some(&page.url),
            );
        }
        if page.images_without_dimensions > 0 {
            add_page_issue(
                &mut groups,
                "image_dimensions",
                "images",
                "Картинки без width/height",
                "У части изображений не указаны размеры — при загрузке возможны сдвиги вёрстки и рост CLS.",
                "Указывать width и height (или aspect-ratio) для контентных изображений.",
                "nice_to_have",
                &["programmer"],
                &page.template,
                &page.template,
                format!("{} из {} без размеров", page.images_without_dimensions, page.images_total),
                Some(&page.url),
            );
        }
        if page.mixed_content > 0 {
            add_page_issue(
                &mut groups,
                "mixed_content",
                "security",
                "Mixed content: ресурсы по HTTP на HTTPS-странице",
                "На HTTPS-странице есть ресурсы, загружаемые по HTTP — браузер может их блокировать, а поисковик терять контент.",
                "Перевести все ресурсы страницы (скрипты, стили, картинки, iframe) на HTTPS.",
                "important",
                &["programmer"],
                &page.template,
                &page.template,
                format!("HTTP-ресурсов: {}", page.mixed_content),
                Some(&page.url),
            );
        }
        if page.internal_nofollow > 0 {
            add_page_issue(
                &mut groups,
                "internal_nofollow",
                "links",
                "Внутренние ссылки с nofollow",
                "Часть внутренних ссылок закрыта rel=nofollow — закрывается передача веса и обход по важным разделам.",
                "Убрать nofollow с внутренних ссылок, если по ним должны ходить поисковики.",
                "nice_to_have",
                &["programmer", "content_manager"],
                &page.template,
                &page.template,
                format!("nofollow-ссылок: {}", page.internal_nofollow),
                Some(&page.url),
            );
        }
        if page.empty_anchors > 0 {
            add_page_issue(
                &mut groups,
                "empty_anchors",
                "links",
                "Пустые анкоры ссылок",
                "У части ссылок нет текста, alt или aria-label — непонятно, куда ведёт ссылка.",
                "Добавить осмысленный текст или aria-label ссылкам (для иконочных ссылок — alt).",
                "nice_to_have",
                &["copywriter", "programmer"],
                &page.template,
                &page.template,
                format!("пустых ссылок: {}", page.empty_anchors),
                Some(&page.url),
            );
        }
        if !page.redirects.is_empty() {
            let base_url = Url::parse(&page.final_url)
                .or_else(|_| Url::parse(&page.url))
                .unwrap_or_else(|_| base.clone());
            let requested = Url::parse(&page.url).ok();
            let changed = match (&requested, normalize_url(&base_url, &page.url)) {
                (Some(raw), Some(norm)) => {
                    let final_norm = normalize_url(&base_url, &page.final_url);
                    final_norm
                        .map(|target| target.to_string() != norm.to_string())
                        .unwrap_or(false)
                        || raw.host_str()
                            != Url::parse(&page.final_url)
                                .ok()
                                .and_then(|u| u.host_str().map(str::to_string))
                                .as_deref()
                }
                _ => true,
            };
            if changed {
                let chain: Vec<String> = page
                    .redirects
                    .iter()
                    .map(|hop| {
                        let temp = matches!(hop.status, 302 | 303 | 307);
                        format!(
                            "{} {}{}",
                            hop.status,
                            hop.location,
                            if temp { " (временный)" } else { "" }
                        )
                    })
                    .collect();
                add_page_issue(
                    &mut groups,
                    "page_redirects",
                    "redirect",
                    "URL отдают редиректы",
                    "Часть проверенных URL редиректят на другой адрес — тратится краулинговый бюджет, а временные редиректы могут не склеить URL.",
                    "Заменить внутренние ссылки и адреса в sitemap на конечные URL; постоянные перемещения делать через 301/308.",
                    "important",
                    &["programmer"],
                    &page.template,
                    &page.template,
                    format!("{} → {} ({})", page.url, page.final_url, chain.join(" → ")),
                    Some(&page.url),
                );
            }
        }
        if page.redirects.len() > 1 {
            add_page_issue(
                &mut groups,
                "redirect_chain",
                "redirect",
                "Длинные цепочки редиректов",
                "Страница проходит несколько редиректов подряд — это замедляет загрузку и ухудшает обход.",
                "Сократить цепочку до одного 301-редиректа на конечный URL.",
                "important",
                &["programmer"],
                &page.template,
                &page.template,
                format!("редиректов: {}", page.redirects.len()),
                Some(&page.url),
            );
        }
        if page.jsonld_invalid > 0 {
            add_page_issue(
                &mut groups,
                "schema_invalid",
                "schema",
                "Битая JSON-LD разметка",
                "JSON-LD не парсится — поисковик не сможет прочитать разметку.",
                "Проверить JSON-LD валидатором и исправить синтаксис.",
                "important",
                &["programmer"],
                &page.template,
                &page.template,
                format!("битых блоков: {}", page.jsonld_invalid),
                Some(&page.url),
            );
        }
        let schema_issues: Vec<String> = page
            .jsonld_issues
            .iter()
            .chain(page.microdata_issues.iter())
            .chain(page.rdfa_issues.iter())
            .cloned()
            .collect();
        if !schema_issues.is_empty() {
            add_page_issue(
                &mut groups,
                "schema_incomplete",
                "schema",
                "Неполная структурированная разметка",
                "В структурированной разметке (JSON-LD, Microdata или RDFa) не хватает обязательных или рекомендованных полей — разметка может не дать расширенный сниппет.",
                "Дополнить существующую разметку недостающими полями типа; проверять в Rich Results Test / валидаторе Яндекса.",
                "important",
                &["programmer"],
                &page.template,
                &page.template,
                schema_issues.join("; "),
                Some(&page.url),
            );
        }
        if looks_like_not_found_page(page) {
            add_page_issue(
                &mut groups,
                "soft_404",
                "status",
                "Страница-заглушка отдаёт 200",
                "Страницы отвечают HTTP 200, но по заголовку и объёму текста похожи на «страница не найдена».",
                "Отдавать 404/410 для несуществующих страниц, а не 200 с текстом «не найдена»; проверить шаблон и маршрутизацию.",
                "important",
                &["programmer"],
                &page.template,
                &page.template,
                "200, похоже на «не найдена»".into(),
                Some(&page.url),
            );
        }
        if !page.hreflang.is_empty() {
            let base_url = Url::parse(&page.final_url)
                .or_else(|_| Url::parse(&page.url))
                .unwrap_or_else(|_| base.clone());
            let self_norm = normalize_url(&base_url, base_url.as_str()).map(|u| u.to_string());
            let mut codes = BTreeSet::new();
            let mut issues = Vec::new();
            let mut has_self = false;
            for (code, href) in &page.hreflang {
                if !valid_hreflang_code(code) {
                    issues.push(format!("некорректный код языка {code}"));
                }
                if !codes.insert(code.to_lowercase()) {
                    issues.push(format!("дубль кода {code}"));
                }
                match normalize_url(&base_url, href) {
                    Some(url) => {
                        if self_norm.as_deref() == Some(url.as_str()) {
                            has_self = true;
                        }
                    }
                    None => issues.push(format!("некорректная ссылка {href}")),
                }
            }
            if !has_self {
                issues.push("нет ссылки на саму страницу".into());
            }
            if !issues.is_empty() {
                add_page_issue(
                    &mut groups,
                    "hreflang_invalid",
                    "hreflang",
                    "Ошибки hreflang",
                    "В hreflang есть некорректные коды языков, дубли, битые ссылки или нет ссылки на саму страницу.",
                    "Проверить коды языков и абсолютные ссылки hreflang, добавить ссылку на саму страницу и взаимные ссылки на все версии.",
                    "important",
                    &["programmer"],
                    &page.template,
                    &page.template,
                    issues.join("; "),
                    Some(&page.url),
                );
            }
        }
        if page.elapsed_ms > 2000 {
            add_page_issue(
                &mut groups,
                "speed_slow_response",
                "speed",
                "Медленный ответ сервера",
                "Часть страниц отвечает дольше 2 секунд — страдает TTFB и Core Web Vitals.",
                "Ускорить ответ сервера: кеширование, CDN, оптимизация запросов и TTFB.",
                "important",
                &["programmer"],
                &page.template,
                &page.template,
                format!("{} мс", page.elapsed_ms),
                Some(&page.url),
            );
        }
        if page.js_heavy && !page.rendered {
            add_page_issue(
                &mut groups,
                "js_content_not_rendered",
                "technical",
                "Страницы почти пустые без JS",
                "В HTML мало текста и много скриптов — контент может быть не виден поисковику без рендера.",
                "Сделать контент доступным в серверном HTML (SSR/предрендер) или проверить рендер в Google/Яндекс Вебмастере.",
                "blocker",
                &["programmer"],
                &page.template,
                &page.template,
                format!("~{} слов в HTML", page.word_count),
                Some(&page.url),
            );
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
            if page.title_count > 1 {
                add_page_issue(
                    &mut groups,
                    "meta_multiple_title",
                    "meta",
                    "Несколько тегов title",
                    "На странице несколько <title> — поисковик возьмёт первый попавшийся, а сниппет может оказаться не тем.",
                    "Оставить один <title> на страницу.",
                    "important",
                    &["programmer"],
                    &page.template,
                    &page.template,
                    format!("тегов title: {}", page.title_count),
                    Some(&page.url),
                );
            }
            let title_len = page.title.as_deref().unwrap_or("").chars().count();
            if title_len > 0 && !(15..=70).contains(&title_len) {
                add_page_issue(
                    &mut groups,
                    "title_length",
                    "meta",
                    "Неудачная длина title",
                    "Title короче 15 или длиннее 70 символов (рекомендуется 30–60): в выдаче он может обрезаться или быть слишком коротким.",
                    "Сделать title информативным и в пределах ~30–60 символов.",
                    "important",
                    &["copywriter", "programmer"],
                    &page.template,
                    &page.template,
                    format!("{} символов", title_len),
                    Some(&page.url),
                );
            }
            if title_len == 0 {
                add_page_issue(
                    &mut groups,
                    "title_missing",
                    "meta",
                    "Нет title",
                    "Страницы не содержат <title> — поисковик не получает главный заголовок сниппета.",
                    "Добавить уникальный title в шаблон.",
                    "blocker",
                    &["copywriter", "programmer"],
                    &page.template,
                    &page.template,
                    "title отсутствует".into(),
                    Some(&page.url),
                );
            }
        }
    }
    for (title, group) in title_groups {
        if group.len() > 1 {
            let templates: BTreeSet<String> = group.iter().map(|p| p.template.clone()).collect();
            let examples: Vec<String> = group.iter().take(5).map(|p| p.url.clone()).collect();
            let label = templates.iter().cloned().collect::<Vec<_>>().join(", ");
            add_page_issue(
                &mut groups,
                "meta_duplicate_title",
                "meta",
                "Дублирующиеся title",
                "На нескольких страницах одинаковый title — поисковик не различает их и выбирает одну.",
                "Сделать title уникальным для каждой страницы по шаблону с подстановкой названия/категории.",
                "important",
                &["copywriter", "programmer"],
                &format!("dup-title:{}", hash_short(&title)),
                &label,
                format!(
                    "title «{}» — {} страниц (примеры: {})",
                    group[0].title.clone().unwrap_or_default(),
                    group.len(),
                    examples.join(", ")
                ),
                None,
            );
        }
    }
    for (desc, group) in desc_groups {
        if group.len() > 1 {
            let templates: BTreeSet<String> = group.iter().map(|p| p.template.clone()).collect();
            let examples: Vec<String> = group.iter().take(5).map(|p| p.url.clone()).collect();
            let label = templates.iter().cloned().collect::<Vec<_>>().join(", ");
            add_page_issue(
                &mut groups,
                "meta_duplicate_description",
                "meta",
                "Дублирующиеся description",
                "На нескольких страницах одинаковый description — сниппеты будут одинаковыми, поисковик может заменить их сам.",
                "Сделать description уникальным для каждой страницы.",
                "important",
                &["copywriter", "programmer"],
                &format!("dup-desc:{}", hash_short(&desc)),
                &label,
                format!(
                    "description «{}» — {} страниц (примеры: {})",
                    group[0]
                        .meta_description
                        .clone()
                        .unwrap_or_default()
                        .chars()
                        .take(120)
                        .collect::<String>(),
                    group.len(),
                    examples.join(", ")
                ),
                None,
            );
        }
    }
    flush_page_issues(groups, findings);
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
    "description_length",
    "meta_noindex",
    "mobile_no_viewport",
    "html_no_lang",
    "canonical_missing",
    "canonical_invalid",
    "canonical_foreign",
    "canonical_relative",
    "canonical_multiple",
    "canonical_not_self",
    "noindex_canonical_conflict",
    "h1_missing",
    "heading_hierarchy",
    "heading_empty",
    "low_text_ratio",
    "image_dimensions",
    "mixed_content",
    "internal_nofollow",
    "empty_anchors",
    "page_redirects",
    "redirect_chain",
    "meta_multiple_title",
    "meta_multiple_description",
    "h1_multiple",
    "thin_content",
    "image_no_alt",
    "schema_invalid",
    "schema_incomplete",
    "soft_404",
    "hreflang_invalid",
    "speed_slow_response",
    "js_content_not_rendered",
    "title_length",
    "title_missing",
    "meta_duplicate_title",
    "meta_duplicate_description",
    "no_https",
    "broken_internal_links",
    "internal_links_server_error",
    "soft_404_response",
    "hreflang_no_return",
    "hreflang_broken",
    "lighthouse_performance",
    "lighthouse_seo",
    "lighthouse_console_errors",
    "lighthouse_accessibility",
    "lighthouse_best_practices",
    "canonical_broken",
    "canonical_redirect",
    "canonical_noindex",
    "sitemap_url_error",
    "sitemap_url_redirect",
    "sitemap_url_noindex",
    "broken_resources",
    "broken_external_links",
    "links_redirect",
    "orphan_pages",
    "security_headers",
    "robots_blocked_urls",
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
    fn visible_text_skips_scripts_and_decorative_alt() {
        let html = r#"<html lang="ru"><head><title>Тест</title></head><body>
            <script>const many = "слова слова слова слова слова слова слова слова слова слова";</script>
            <style>.a { color: red; }</style>
            <p>Полезный текст страницы.</p>
            <img src="decor.svg" alt="">
            <img src="photo.jpg">
        </body></html>"#;
        let facts = analyze_html(
            &base(),
            "https://example.com/",
            "https://example.com/",
            200,
            html,
            100,
            false,
        );
        assert_eq!(facts.word_count, 3);
        assert!(!facts.text_sample.contains("const many"));
        assert_eq!(facts.images_total, 2);
        assert_eq!(facts.images_no_alt, 1);
    }

    #[test]
    fn findings_catch_noindex_bad_description_and_foreign_canonical() {
        let html = r#"<html lang="ru"><head>
            <title>Нормальный заголовок страницы для теста</title>
            <meta name="description" content="Слишком коротко">
            <meta name="robots" content="noindex, follow">
            <meta name="viewport" content="width=device-width">
            <link rel="canonical" href="https://other.example/page">
        </head><body>
            <h1>Заголовок</h1>
            <p>Полезный текст страницы с несколькими словами для проверки объёма и длины.</p>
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
        let findings = build_findings(
            &base(),
            &RobotsReport {
                exists: true,
                ..Default::default()
            },
            &SitemapReport {
                urls: vec!["https://example.com/".into()],
                lastmod_count: 1,
                ..Default::default()
            },
            &[facts],
        );
        let ids: BTreeSet<&str> = findings.iter().map(|item| item.check_id.as_str()).collect();
        assert!(ids.contains("meta_noindex"));
        assert!(ids.contains("description_length"));
        assert!(ids.contains("canonical_foreign"));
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
        assert_eq!(facts.structured_data_types, vec!["Product".to_string()]);
        assert_eq!(facts.structured_data_formats, vec!["json-ld".to_string()]);
    }

    #[test]
    fn detects_microdata_and_rdfa_structured_data() {
        let html = r#"<html lang="ru"><head>
            <title>Статья с микроразметкой</title>
            <meta name="description" content="Описание статьи с микроданными для проверки распознавания структурированных данных.">
            <meta name="viewport" content="width=device-width">
        </head><body>
            <article itemscope itemtype="https://schema.org/Article">
                <h1 itemprop="headline">Заголовок статьи</h1>
                <time itemprop="datePublished" datetime="2026-01-01">1 января</time>
                <div itemprop="author" itemscope itemtype="http://schema.org/Person">
                    <span itemprop="name">Автор</span>
                </div>
            </article>
            <div vocab="https://schema.org/" typeof="schema:BreadcrumbList">
                <span property="name">Главная</span>
            </div>
            <p>Полезный текст страницы с несколькими словами для проверки объёма.</p>
        </body></html>"#;
        let facts = analyze_html(
            &base(),
            "https://example.com/blog/post",
            "https://example.com/blog/post",
            200,
            html,
            100,
            false,
        );
        assert_eq!(facts.jsonld_count, 0);
        assert!(facts.jsonld_types.is_empty());
        assert_eq!(facts.microdata_count, 2);
        assert_eq!(
            facts.microdata_types,
            vec!["Article".to_string(), "Person".to_string()]
        );
        assert_eq!(facts.rdfa_count, 1);
        assert_eq!(facts.rdfa_types, vec!["BreadcrumbList".to_string()]);
        assert_eq!(
            facts.structured_data_formats,
            vec!["microdata".to_string(), "rdfa".to_string()]
        );
        assert_eq!(
            facts.structured_data_types,
            vec![
                "Article".to_string(),
                "Person".to_string(),
                "BreadcrumbList".to_string()
            ]
        );
    }

    #[test]
    fn robots_respects_allow_disallow_and_names_bots() {
        let body = "User-agent: *\nAllow: /catalog/\nDisallow: /catalog/private\nDisallow: /admin\n\nUser-agent: YandexBot\nDisallow: /\n";
        let report = parse_robots(&base(), 200, body);
        let admin = Url::parse("https://example.com/admin").unwrap();
        let private = Url::parse("https://example.com/catalog/private/x").unwrap();
        let item = Url::parse("https://example.com/catalog/item").unwrap();
        assert!(report.blocked_by_robots(&admin));
        assert!(report.blocked_by_robots(&private));
        assert!(!report.blocked_by_robots(&item));
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.contains("YandexBot")));
    }

    #[test]
    fn findings_cover_redirects_canonical_mixed_content_and_multiple_meta() {
        let html = r#"<html lang="ru"><head>
            <title>Первый заголовок страницы</title><title>Второй заголовок</title>
            <meta name="description" content="Описание страницы достаточной длины для проверки нескольких тегов description на странице.">
            <meta name="description" content="Второе описание">
            <meta name="viewport" content="width=device-width">
            <link rel="canonical" href="https://example.com/other">
            <link rel="canonical" href="https://example.com/page">
        </head><body>
            <h1>Заголовок</h1><h3>Пропущен H2</h3>
            <img src="https://example.com/a.jpg">
            <img src="http://example.com/b.jpg" alt="b" width="1" height="1">
            <p>Полезный текст страницы с несколькими словами для проверки объёма и длины.</p>
        </body></html>"#;
        let facts = analyze_html(
            &base(),
            "https://example.com/page",
            "https://example.com/page",
            200,
            html,
            100,
            false,
        );
        assert_eq!(facts.title_count, 2);
        assert_eq!(facts.description_count, 2);
        assert_eq!(facts.canonical_count, 2);
        assert_eq!(facts.mixed_content, 1);
        assert!(facts.heading_order_issues >= 1);
        let robots = RobotsReport::default();
        let sitemap = SitemapReport::default();
        let findings = build_findings(&base(), &robots, &sitemap, &[facts]);
        let ids: BTreeSet<&str> = findings.iter().map(|item| item.check_id.as_str()).collect();
        assert!(ids.contains("canonical_multiple"));
        assert!(ids.contains("canonical_not_self"));
        assert!(ids.contains("mixed_content"));
        assert!(ids.contains("meta_multiple_title"));
        assert!(ids.contains("meta_multiple_description"));
        assert!(ids.contains("heading_hierarchy"));
        assert!(ids.contains("image_dimensions"));
    }

    #[test]
    fn reports_incomplete_microdata_fields() {
        let html = r#"<html lang="ru"><head><title>Статья</title><meta name="viewport" content="width=device-width"></head>
        <body><article itemscope itemtype="https://schema.org/Article"><h1 itemprop="headline">Статья</h1>
        <p>Текст статьи для проверки структурированной разметки и полей.</p></article></body></html>"#;
        let facts = analyze_html(
            &base(),
            "https://example.com/article",
            "https://example.com/article",
            200,
            html,
            100,
            false,
        );
        assert!(facts
            .microdata_issues
            .iter()
            .any(|issue| issue.contains("datePublished")));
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
    fn groups_same_issue_across_templates_into_one_finding() {
        let html = r#"<html lang="ru"><head>
            <title>Нормальный заголовок страницы для теста</title>
            <meta name="description" content="Достаточно длинное описание страницы для проверки длины сниппета и отсутствия ложных срабатываний в тесте.">
            <meta name="viewport" content="width=device-width">
        </head><body>
            <h1>Заголовок</h1>
            <p>Полезный текст страницы с несколькими словами для проверки объёма и длины.</p>
        </body></html>"#;
        let p1 = analyze_html(
            &base(),
            "https://example.com/catalog/1",
            "https://example.com/catalog/1",
            200,
            html,
            100,
            false,
        );
        let p2 = analyze_html(
            &base(),
            "https://example.com/blog/post",
            "https://example.com/blog/post",
            200,
            html,
            100,
            false,
        );
        let findings = build_findings(
            &base(),
            &RobotsReport {
                exists: true,
                issues: vec!["нет Sitemap".into(), "пустой robots".into()],
                ..Default::default()
            },
            &SitemapReport {
                url: "https://example.com/sitemap.xml".into(),
                urls: vec!["https://example.com/".into()],
                lastmod_count: 1,
                ..Default::default()
            },
            &[p1, p2],
        );
        let canonical: Vec<&NewFinding> = findings
            .iter()
            .filter(|item| item.check_id == "canonical_missing")
            .collect();
        assert_eq!(canonical.len(), 1);
        assert_eq!(canonical[0].title, "Нет canonical");
        assert!(canonical[0].fingerprint.ends_with(":site"));
        assert!(canonical[0].description.contains("Затронуто шаблонов: 2"));
        let examples = canonical[0].evidence["examples"].as_array().unwrap();
        assert_eq!(examples.len(), 2);
        assert_eq!(examples[0]["template"], "/catalog/:id");
        assert_eq!(examples[1]["template"], "/blog/:id");
        assert_eq!(examples[0]["example"], "https://example.com/catalog/1");
        let robots: Vec<&NewFinding> = findings
            .iter()
            .filter(|item| item.check_id == "robots_issue")
            .collect();
        assert_eq!(robots.len(), 1);
        assert!(robots[0].description.contains("нет Sitemap"));
        assert!(robots[0].description.contains("пустой robots"));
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
