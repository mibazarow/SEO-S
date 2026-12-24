use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

use serde_json::Value;

use crate::browser;
use crate::error::AppError;
use crate::store::{AuditRow, DocumentRow, Finding, Session, Store};
use crate::workspace::Workarea;

pub fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn linkify_text(text: &str) -> String {
    static URL_RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = URL_RE.get_or_init(|| {
        regex::Regex::new(r#"https?://[^\s<>"']+"#).expect("корректное регулярное выражение URL")
    });
    let mut out = String::new();
    let mut last = 0;
    for found in re.find_iter(text) {
        out.push_str(&escape_html(&text[last..found.start()]));
        let raw = found.as_str();
        let trimmed = raw.trim_end_matches(['.', ',', ';', ':', ')', '»', '…']);
        let suffix = &raw[trimmed.len()..];
        out.push_str(&format!(
            r#"<a href="{}">{}</a>"#,
            escape_html(trimmed),
            escape_html(trimmed)
        ));
        out.push_str(&escape_html(suffix));
        last = found.end();
    }
    out.push_str(&escape_html(&text[last..]));
    out
}

fn structured_examples(item: &Finding) -> Vec<(String, String, Option<String>, usize)> {
    let Some(evidence) = item.evidence.as_object() else {
        return Vec::new();
    };
    if !evidence.contains_key("templates") {
        return Vec::new();
    }
    let Some(items) = evidence.get("examples").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|example| {
            let object = example.as_object()?;
            let template = object.get("template")?.as_str()?.to_string();
            let detail = object
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let link = object
                .get("example")
                .and_then(Value::as_str)
                .map(str::to_string);
            let count = object.get("count").and_then(Value::as_u64).unwrap_or(1) as usize;
            Some((template, detail, link, count))
        })
        .collect()
}

fn priority_label(priority: &str) -> &'static str {
    match priority {
        "blocker" => "Блокер",
        "important" => "Важно",
        _ => "Желательно",
    }
}

fn priority_rank(priority: &str) -> u8 {
    match priority {
        "blocker" => 0,
        "important" => 1,
        _ => 2,
    }
}

fn assignee_label(role: &str) -> String {
    match role {
        "programmer" => "Программист".to_string(),
        "copywriter" => "Копирайтер".to_string(),
        "content_manager" => "Контент-менеджер".to_string(),
        "marketer" => "Маркетолог".to_string(),
        "owner" => "Владелец".to_string(),
        other => other.to_string(),
    }
}

fn status_label(status: &str) -> &'static str {
    match status {
        "fixed" => "исправлено",
        "regressed" => "регресс",
        "still_open" => "осталось",
        "new" => "новое",
        "not_checked" => "не проверялось",
        "ignored" => "исключено",
        _ => "",
    }
}

fn finding_is_active(finding: &Finding) -> bool {
    finding.status != "ignored"
        && !matches!(
            finding.run_status.as_deref(),
            Some("fixed" | "not_checked" | "ignored")
        )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReportSection {
    Technical,
    SeoProgrammer,
    Content,
    General,
}

fn finding_section(finding: &Finding) -> ReportSection {
    let category = finding.category.trim().to_lowercase();
    if matches!(
        category.as_str(),
        "technical"
            | "tech"
            | "infrastructure"
            | "indexing"
            | "crawl"
            | "robots"
            | "sitemap"
            | "speed"
            | "performance"
            | "mobile"
            | "canonical"
            | "redirect"
            | "redirects"
            | "http"
            | "https"
            | "server"
            | "security"
            | "availability"
            | "architecture"
            | "code"
            | "javascript"
            | "js"
            | "rendering"
    ) {
        return ReportSection::Technical;
    }
    if matches!(
        category.as_str(),
        "meta"
            | "images"
            | "image"
            | "alt"
            | "title"
            | "description"
            | "schema"
            | "structured_data"
            | "structured-data"
            | "markup"
            | "microdata"
            | "jsonld"
            | "seo_programmer"
            | "seo-programmer"
            | "onpage"
            | "on_page"
    ) {
        return ReportSection::SeoProgrammer;
    }
    if matches!(
        category.as_str(),
        "content" | "text" | "copywriting" | "copy" | "headings" | "h1" | "alt_text"
    ) {
        return ReportSection::Content;
    }
    if matches!(
        category.as_str(),
        "design"
            | "ux"
            | "ui"
            | "usability"
            | "conversion"
            | "general"
            | "recommendation"
            | "recommendations"
            | "subjective"
            | "marketing"
            | "analytics"
            | "aeo"
            | "geo"
    ) {
        return ReportSection::General;
    }
    let has_role = |role: &str| finding.assignees.iter().any(|item| item == role);
    if has_role("marketer") || has_role("owner") {
        ReportSection::General
    } else if has_role("programmer") {
        ReportSection::Technical
    } else if has_role("copywriter") || has_role("content_manager") {
        ReportSection::Content
    } else {
        ReportSection::General
    }
}

fn render_finding_card(html: &mut String, item: &Finding, badge_class: &str) {
    let run_status = item
        .run_status
        .as_deref()
        .map(status_label)
        .filter(|label| !label.is_empty());
    let status_badge = run_status
        .map(|label| format!(r#"<span class="status-pill">{}</span>"#, escape_html(label)))
        .unwrap_or_default();
    let roles: Vec<String> = item
        .assignees
        .iter()
        .map(|role| assignee_label(role))
        .collect();
    let roles_text = if roles.is_empty() {
        "—".to_string()
    } else {
        roles.join(", ")
    };
    html.push_str(r#"<article class="finding">"#);
    html.push_str(&format!(
        r#"<div class="finding-head"><h3>{}</h3><div class="finding-labels"><span class="priority {badge_class}">{}</span>{status_badge}</div></div>"#,
        escape_html(&item.title),
        escape_html(priority_label(&item.priority))
    ));
    html.push_str(&format!(
        r#"<p class="finding-roles"><span>Кому</span> {}</p>"#,
        escape_html(&roles_text)
    ));
    let structured = structured_examples(item);
    if structured.is_empty() {
        html.push_str(&format!(
            r#"<div class="finding-block"><div class="label">Цель</div><p><span class="target">{}</span></p></div>"#,
            escape_html(&item.target)
        ));
    }
    html.push_str(&format!(
        r#"<div class="finding-block"><div class="label">Что не так</div><p>{}</p></div>"#,
        linkify_text(&item.description)
    ));
    if !structured.is_empty() {
        let uniform_detail = structured.len() > 1
            && structured
                .iter()
                .all(|(_, detail, _, _)| detail == &structured[0].1);
        html.push_str(
            r#"<div class="finding-block"><div class="label">Где смотреть</div><ul class="finding-pages">"#,
        );
        for (template, detail, link, count) in &structured {
            let mut line = format!(
                r#"<span class="page-template">{}</span>"#,
                escape_html(template)
            );
            if !uniform_detail && !detail.is_empty() {
                line.push_str(&format!(
                    r#" — <span class="page-detail">{}</span>"#,
                    linkify_text(detail)
                ));
            }
            if *count > 1 {
                line.push_str(&format!(
                    r#" <span class="page-count">· страниц: {count}</span>"#
                ));
            }
            if let Some(url) = link {
                line.push_str(&format!(
                    r#" · <a href="{}">{}</a>"#,
                    escape_html(url),
                    escape_html(url)
                ));
            }
            html.push_str(&format!("<li>{line}</li>"));
        }
        html.push_str("</ul></div>");
    }
    html.push_str(&format!(
        r#"<div class="finding-block recommendation"><div class="label">Рекомендация</div><p>{}</p></div>"#,
        linkify_text(&item.recommendation)
    ));
    if item.confidence == "hypothesis" {
        html.push_str(r#"<p class="hypothesis">Гипотеза: требует подтверждения владельцем.</p>"#);
    }
    html.push_str("</article>");
}

fn bar_row(label: &str, value: usize, total: usize, class_name: &str) -> String {
    let percent = if total > 0 {
        ((value as f64 / total as f64) * 100.0).round() as usize
    } else {
        0
    };
    let width = if value > 0 { percent.clamp(3, 100) } else { 0 };
    format!(
        r#"<div class="bar-row"><div class="bar-label"><span>{}</span><b>{}</b></div><div class="bar-track"><div class="bar-fill {class_name}" style="width:{width}%"></div></div></div>"#,
        escape_html(label),
        value
    )
}

pub fn render_report_html(
    session: &Session,
    audit: &AuditRow,
    coverage: &Value,
    findings: &[Finding],
    is_final: bool,
) -> String {
    let html_escape = escape_html;
    let active: Vec<&Finding> = findings
        .iter()
        .filter(|finding| finding_is_active(finding))
        .collect();
    let blocker = active.iter().filter(|f| f.priority == "blocker").count();
    let important = active.iter().filter(|f| f.priority == "important").count();
    let nice = active
        .iter()
        .filter(|f| f.priority == "nice_to_have")
        .count();
    let total = blocker + important + nice;
    let reaudit = coverage
        .get("audit_run_number")
        .and_then(Value::as_u64)
        .map(|number| number > 1)
        .unwrap_or(false);
    let started = audit
        .started_at
        .chars()
        .take(19)
        .collect::<String>()
        .replace('T', " ");
    let report_label = if is_final {
        "итоговый"
    } else {
        "промежуточный"
    };
    let audit_type = if reaudit {
        "повторный"
    } else {
        "первичный"
    };
    let checked_deep = coverage
        .get("checked_deep")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let found_urls = coverage
        .get("found_urls")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let templates_count = coverage
        .get("templates_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let sitemap_urls = coverage
        .get("sitemap_urls")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let lh = coverage
        .get("homepage_lighthouse")
        .filter(|value| value.is_object());
    let lh_performance = lh.and_then(|value| value["scores"]["performance"].as_u64());
    let lh_seo = lh.and_then(|value| value["scores"]["seo"].as_u64());
    let templates: Vec<(String, u64)> = coverage
        .get("templates")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    Some((
                        item.get("template")?.as_str()?.to_string(),
                        item.get("count")?.as_u64()?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let coverage_items = [
        ("Найдено URL", found_urls.to_string()),
        ("Проверено глубоко", checked_deep.to_string()),
        ("Шаблонов", templates_count.to_string()),
        (
            "robots.txt",
            if coverage
                .get("robots_exists")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                "найден".into()
            } else {
                "не найден".into()
            },
        ),
        ("Sitemap URL", sitemap_urls.to_string()),
        (
            "JS-рендер",
            if coverage
                .get("rendered")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                > 0
            {
                format!(
                    "страниц: {}",
                    coverage
                        .get("rendered")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                )
            } else {
                "не требовался".into()
            },
        ),
    ];
    let mut top: Vec<&Finding> = active.clone();
    top.sort_by_key(|finding| priority_rank(&finding.priority));
    top.truncate(5);

    let mut conclusion = if total == 0 {
        "Критичных проблем не найдено: сайт прошёл основные проверки. Детали и ограничения охвата смотрите ниже.".to_string()
    } else {
        let mut text = format!(
            "Проверено {} страниц из {} найденных URL по {} шаблонам. Найдено {} проблем: {} блокеров, {} важных, {} желательных.",
            checked_deep, found_urls, templates_count, total, blocker, important, nice
        );
        if let (Some(perf), Some(seo)) = (lh_performance, lh_seo) {
            text.push_str(&format!(
                " Lighthouse главной: Performance {perf}/100, SEO {seo}/100."
            ));
        }
        if !top.is_empty() {
            let titles: Vec<String> = top
                .iter()
                .take(3)
                .map(|item| format!("«{}»", item.title))
                .collect();
            text.push_str(&format!(" В первую очередь: {}.", titles.join(", ")));
        }
        text
    };
    if conclusion.is_empty() {
        conclusion = "Главный вывод не сформирован.".into();
    }

    let mut section_counts = [0usize; 4];
    let mut assignee_counts: Vec<(&str, usize)> = vec![
        ("programmer", 0),
        ("copywriter", 0),
        ("content_manager", 0),
        ("marketer", 0),
        ("owner", 0),
    ];
    for item in &active {
        let index = match finding_section(item) {
            ReportSection::Technical => 0,
            ReportSection::SeoProgrammer => 1,
            ReportSection::Content => 2,
            ReportSection::General => 3,
        };
        section_counts[index] += 1;
        for (role, count) in &mut assignee_counts {
            if item.assignees.iter().any(|item| item == role) {
                *count += 1;
            }
        }
    }
    let section_labels = [
        ("Техническая часть", "technical"),
        ("SEO у программиста", "seo"),
        ("Контент", "content"),
        ("Общие рекомендации", "general"),
    ];
    let mut section_bars = String::new();
    for (index, (label, class_name)) in section_labels.iter().enumerate() {
        section_bars.push_str(&bar_row(label, section_counts[index], total, class_name));
    }
    let mut role_bars = String::new();
    for (role, count) in &assignee_counts {
        role_bars.push_str(&bar_row(&assignee_label(role), *count, total, "role"));
    }
    if assignee_counts.iter().all(|(_, count)| *count == 0) {
        role_bars = r#"<p class="empty-note">Исполнители в находках не указаны.</p>"#.into();
    }

    let lighthouse_card = if let (Some(perf), Some(seo)) = (lh_performance, lh_seo) {
        format!(
            r#"<div class="kpi accent"><div class="label">Lighthouse</div><div class="num">{perf} / {seo}</div><div class="sub">Performance · SEO, mobile</div></div>"#
        )
    } else {
        format!(
            r#"<div class="kpi"><div class="label">Sitemap URL</div><div class="num">{sitemap_urls}</div><div class="sub">адресов в карте сайта</div></div>"#
        )
    };

    let mut html = String::new();
    html.push_str(
        r#"<!doctype html>
<html lang="ru"><head><meta charset="utf-8"><title>"#,
    );
    html.push_str(&html_escape(&format!("SEO-аудит {}", session.domain)));
    html.push_str(r#"</title><style>
      @page { size: A4; }
      * { box-sizing: border-box; }
      html { -webkit-print-color-adjust: exact; print-color-adjust: exact; }
      body { margin: 0; background: #fff; color: #1c252a; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 9.8pt; line-height: 1.48; }
      h1, h2, h3, p { margin-top: 0; }
      p { margin-bottom: 2.4mm; }
      .cover { padding-bottom: 4mm; }
      .doc-header { position: relative; overflow: hidden; margin-bottom: 3.5mm; padding: 5.5mm 7mm 5mm; border-radius: 12px; background: #102a33; color: #f4f8f7; }
      .doc-header::after { content: ''; position: absolute; right: -16mm; top: -22mm; width: 78mm; height: 78mm; border-radius: 50%; background: #1b4c55; opacity: .55; }
      .doc-brand { position: relative; z-index: 1; display: flex; justify-content: space-between; align-items: baseline; gap: 4mm; margin-bottom: 3mm; color: #9ec9c8; font-size: 7.5pt; font-weight: 700; letter-spacing: .12em; text-transform: uppercase; }
      .doc-author { color: #cfe6e4; font-size: 8pt; font-weight: 600; letter-spacing: 0; text-transform: none; text-decoration: underline; text-decoration-thickness: .4pt; text-underline-offset: 2pt; }
      .doc-author:hover { color: #fff; }
      .doc-header h1 { position: relative; z-index: 1; max-width: 140mm; margin: 0 0 1.8mm; color: #fff; font-size: 23pt; line-height: 1.1; letter-spacing: -.02em; }
      .doc-url { position: relative; z-index: 1; margin-bottom: 3.2mm; color: #b9d1d3; font-size: 8.7pt; overflow-wrap: anywhere; }
      .doc-meta { position: relative; z-index: 1; display: flex; flex-wrap: wrap; gap: 1.8mm 6mm; margin: 0; color: #b9d1d3; font-size: 8.3pt; }
      .doc-meta div { display: flex; gap: 1.4mm; }
      .doc-meta dt { color: #8fb2b4; }
      .doc-meta dd { margin: 0; color: #f4f8f7; font-weight: 600; }
      .report-note { margin: 0 0 3.2mm; padding: 2.4mm 3.5mm; border: .5pt solid #cfe0de; border-radius: 8px; background: #f5faf9; color: #52666b; font-size: 8.1pt; line-height: 1.4; }
      .report-note b { color: #1c252a; font-weight: 650; }
      .block { margin-bottom: 3.2mm; }
      .block > h2 { margin: 0 0 2mm; color: #172026; font-size: 12.8pt; font-weight: 700; letter-spacing: -.01em; }
      .summary { display: grid; grid-template-columns: repeat(3, 1fr); gap: 2.2mm; margin-bottom: 2.8mm; }
      .kpi { padding: 2.3mm 3mm 2.2mm; border: .5pt solid #dbe2df; border-radius: 8px; background: #fff; }
      .kpi .label { margin-bottom: 1mm; color: #68747b; font-size: 6.8pt; font-weight: 700; letter-spacing: .07em; text-transform: uppercase; }
      .kpi .num { margin-bottom: .6mm; color: #172026; font-size: 17.5pt; font-weight: 750; line-height: 1; font-variant-numeric: tabular-nums; }
      .kpi .sub { color: #68747b; font-size: 7.2pt; line-height: 1.25; }
      .kpi.blocker { background: #fbeeed; border-color: #ecc9c5; }
      .kpi.blocker .num { color: #9b2c23; }
      .kpi.important { background: #fbf4e8; border-color: #ead8b7; }
      .kpi.important .num { color: #875015; }
      .kpi.nice { background: #eef4f8; border-color: #d3e0e9; }
      .kpi.nice .num { color: #3f5f77; }
      .kpi.accent { background: #e9f3f2; border-color: #c8dfdc; }
      .kpi.accent .num { color: #1f5f66; }
      .conclusion { margin-bottom: 3.2mm; padding: 2.8mm 3.8mm 2.6mm 4mm; border-left: 1.4mm solid #1f5f66; border-radius: 0 8px 8px 0; background: #edf5f4; }
      .conclusion .label { margin-bottom: 1mm; color: #1f5f66; font-size: 7.1pt; font-weight: 750; letter-spacing: .1em; text-transform: uppercase; }
      .conclusion p { margin: 0; color: #1c252a; font-size: 9.2pt; line-height: 1.44; }
      .top-label { margin-bottom: 1.5mm; color: #68747b; font-size: 7.8pt; font-weight: 700; letter-spacing: .07em; text-transform: uppercase; }
      .top-list { list-style: none; margin: 0 0 3.2mm; padding: 0; }
      .top-item { display: grid; grid-template-columns: 6mm 1fr auto; gap: 0 3mm; align-items: baseline; padding: 1.15mm 0; border-bottom: .5pt solid #e1e6e4; font-size: 8.9pt; }
      .top-item:last-child { border-bottom: none; }
      .top-item .idx { display: inline-flex; align-items: center; justify-content: center; width: 4.6mm; height: 4.6mm; border-radius: 50%; background: #e6f0ef; color: #1f5f66; font-size: 7.6pt; font-weight: 700; }
      .top-item .title { color: #1c252a; line-height: 1.35; }
      .priority { font-size: 7.8pt; font-weight: 650; white-space: nowrap; }
      .priority.blocker { color: #9b2c23; }
      .priority.important { color: #875015; }
      .priority.nice { color: #46627a; }
      .insight-grid { display: grid; grid-template-columns: 1fr 1fr; gap: 2.6mm; margin-bottom: 0; }
      .panel { padding: 2.7mm 3.4mm; border: .5pt solid #dbe2df; border-radius: 8px; background: #fff; }
      .panel h3 { margin: 0 0 1.8mm; color: #68747b; font-size: 6.9pt; font-weight: 750; letter-spacing: .08em; text-transform: uppercase; }
      .bar-row { margin-bottom: 1.45mm; }
      .bar-row:last-child { margin-bottom: 0; }
      .bar-label { display: flex; justify-content: space-between; gap: 3mm; margin-bottom: .6mm; color: #34444a; font-size: 7.7pt; }
      .bar-label b { color: #1c252a; font-weight: 650; font-variant-numeric: tabular-nums; }
      .bar-track { height: 2mm; overflow: hidden; border-radius: 999px; background: #edf1ef; }
      .bar-fill { height: 100%; border-radius: 999px; background: #1f5f66; }
      .bar-fill.blocker { background: #a8443c; }
      .bar-fill.important { background: #c08b45; }
      .bar-fill.nice { background: #7e9bb0; }
      .bar-fill.seo { background: #3e7f86; }
      .bar-fill.content { background: #5b8f72; }
      .bar-fill.general { background: #8c7c9d; }
      .bar-fill.role { background: #6f8f99; }
      .empty-note { margin: 0; color: #68747b; font-size: 8.2pt; }
      .boundaries { margin-top: 1mm; padding: 3mm 4mm; border-radius: 8px; background: #f5f7f6; color: #5d6b70; font-size: 8pt; line-height: 1.45; }
      .boundaries b { color: #1c252a; font-weight: 650; }
      .details-page { break-before: page; page-break-before: always; padding-top: 1mm; }
      .coverage-list { display: grid; grid-template-columns: 1fr 1fr; gap: 0 8mm; margin: 0 0 2mm; }
      .coverage-item { display: flex; justify-content: space-between; gap: 3mm; padding: 1.5mm 0; border-bottom: .5pt solid #e1e6e4; font-size: 8.6pt; }
      .coverage-item dt { color: #68747b; }
      .coverage-item dd { margin: 0; color: #1c252a; font-weight: 600; text-align: right; }
      .templates { margin: 2.2mm 0 0; color: #68747b; font-size: 8.1pt; line-height: 1.45; overflow-wrap: anywhere; }
      .templates b { color: #34444a; font-weight: 650; }
      .section { margin-top: 5.5mm; }
      .section-intro { break-inside: avoid; page-break-inside: avoid; }
      .section-head { display: flex; align-items: baseline; gap: 3mm; padding-bottom: 1.7mm; margin-bottom: 2.2mm; border-bottom: 1.2pt solid #1c252a; }
      .section-head h2 { margin: 0; color: #172026; font-size: 15pt; line-height: 1.2; letter-spacing: -.01em; }
      .section-count { color: #68747b; font-size: 8.3pt; font-weight: 600; white-space: nowrap; }
      .section-lead { max-width: 78ch; margin-bottom: 4mm; color: #68747b; font-size: 8.7pt; line-height: 1.45; break-after: avoid; page-break-after: avoid; }
      .finding { margin-bottom: 3.2mm; padding: 3.5mm 4mm 3.4mm; border: .5pt solid #dbe2df; border-radius: 8px; background: #fff; break-inside: avoid; page-break-inside: avoid; }
      .finding-head { display: flex; align-items: baseline; justify-content: space-between; gap: 5mm; margin-bottom: 1.2mm; }
      .finding-head h3 { margin: 0; color: #172026; font-size: 11pt; font-weight: 700; line-height: 1.3; }
      .finding-labels { flex: none; white-space: nowrap; }
      .status-pill { margin-left: 2.5mm; padding: 1.2mm 2.2mm; border-radius: 999px; background: #eef2f1; color: #5d6b70; font-size: 7.3pt; font-weight: 600; }
      .finding-roles { margin-bottom: 1.8mm; color: #68747b; font-size: 8pt; }
      .finding-roles span { margin-right: 1.5mm; color: #8a969a; font-size: 7pt; font-weight: 700; letter-spacing: .06em; text-transform: uppercase; }
      .finding-block { margin-top: 2mm; }
      .finding-block .label { margin-bottom: .6mm; color: #7a878c; font-size: 7.2pt; font-weight: 700; letter-spacing: .06em; text-transform: uppercase; }
      .finding-block p { margin-bottom: 0; }
      .target { color: #34444a; font-family: 'SF Mono', Menlo, Consolas, monospace; font-size: 8pt; overflow-wrap: anywhere; }
      .finding-block a { color: #2f5f66; text-decoration: underline; text-decoration-thickness: .4pt; text-underline-offset: 1pt; overflow-wrap: anywhere; }
      .finding-pages { list-style: none; margin: 0; padding: 0; }
      .finding-pages li { margin: 0 0 1.2mm; line-height: 1.4; overflow-wrap: anywhere; }
      .finding-pages li:last-child { margin-bottom: 0; }
      .page-template { color: #34444a; font-family: 'SF Mono', Menlo, Consolas, monospace; font-size: 8.2pt; }
      .page-count { color: #68747b; font-size: 7.8pt; white-space: nowrap; }
      .finding-block.recommendation { padding: 2.4mm 3mm; border-radius: 6px; background: #f3f8f7; }
      .finding-block.recommendation .label { color: #1f5f66; }
      .hypothesis { margin: 1.8mm 0 0; color: #875015; font-size: 8pt; }
      .empty-good { padding: 3mm 4mm; border-radius: 8px; background: #edf5f4; color: #215a4b; font-size: 9.5pt; }
      .status-table { width: 100%; border-collapse: collapse; margin-top: 2mm; }
      .status-table th { padding: 1.6mm 1.5mm; border-bottom: .9pt solid #1c252a; color: #68747b; font-size: 7.3pt; font-weight: 700; letter-spacing: .06em; text-transform: uppercase; text-align: left; }
      .status-table td { padding: 1.8mm 1.5mm; border-bottom: .4pt solid #e1e6e4; font-size: 8.5pt; vertical-align: top; break-inside: avoid; }
      .status-table .name { color: #1c252a; }
      .status-table .badge { color: #68747b; white-space: nowrap; }
      .method { max-width: 80ch; margin-bottom: 4mm; color: #5d6b70; font-size: 8.9pt; line-height: 1.5; }
      .footer-note { margin: 0; padding-top: 2.5mm; border-top: .5pt solid #dbe2df; color: #8a969a; font-size: 7.8pt; }
      .footer-note a { color: #2f5f66; text-decoration: underline; text-decoration-thickness: .4pt; text-underline-offset: 1pt; }
    </style></head><body>
"#,
    );

    html.push_str(r#"<section class="cover">"#);
    html.push_str(r#"<header class="doc-header"><div class="doc-brand"><span>SEO-S · SEO-АУДИТ</span><a class="doc-author" href="https://bazarow.ru/">Разработано Михаилом Базаровым · bazarow.ru</a></div>"#);
    html.push_str(&format!(
        "<h1>SEO-аудит: {}</h1>",
        html_escape(&session.domain)
    ));
    html.push_str(&format!(
        r#"<p class="doc-url">{}</p>"#,
        html_escape(&session.start_url)
    ));
    html.push_str(r#"<dl class="doc-meta">"#);
    html.push_str(&format!(r#"<div><dt>Тип</dt><dd>{audit_type}</dd></div>"#));
    html.push_str(&format!(
        r#"<div><dt>Дата</dt><dd>{}</dd></div>"#,
        html_escape(&started)
    ));
    html.push_str(&format!(
        r#"<div><dt>Аудит</dt><dd>#{}</dd></div>"#,
        audit.id
    ));
    html.push_str(&format!(
        r#"<div><dt>Отчёт</dt><dd>{report_label}</dd></div>"#
    ));
    html.push_str("</dl></header>");
    if is_final {
        html.push_str(r#"<p class="report-note"><b>Итоговый отчёт.</b> Учитывает все находки, включая добавленные после анализа ИИ.</p>"#);
    } else {
        html.push_str(r#"<p class="report-note"><b>Промежуточный отчёт.</b> Сформирован сразу после обхода, до анализа ИИ. Полный отчёт с выводами анализа появится отдельным документом.</p>"#);
    }

    html.push_str(r#"<section class="block"><h2>Краткая выжимка</h2><div class="summary">"#);
    html.push_str(&format!(
        r#"<div class="kpi"><div class="label">Всего находок</div><div class="num">{total}</div><div class="sub">активных проблем</div></div>"#
    ));
    html.push_str(&format!(
        r#"<div class="kpi blocker"><div class="label">Блокеры</div><div class="num">{blocker}</div><div class="sub">мешают индексации и доступности</div></div>"#
    ));
    html.push_str(&format!(
        r#"<div class="kpi important"><div class="label">Важно</div><div class="num">{important}</div><div class="sub">влияют на трафик, клики и качество</div></div>"#
    ));
    html.push_str(&format!(
        r#"<div class="kpi nice"><div class="label">Желательно</div><div class="num">{nice}</div><div class="sub">гигиена и улучшения</div></div>"#
    ));
    html.push_str(&format!(
        r#"<div class="kpi"><div class="label">Проверено страниц</div><div class="num">{checked_deep}</div><div class="sub">найдено URL: {found_urls} · шаблонов: {templates_count}</div></div>"#
    ));
    html.push_str(&lighthouse_card);
    html.push_str("</div>");
    html.push_str(&format!(
        r#"<div class="conclusion"><div class="label">Главный вывод</div><p>{}</p></div>"#,
        html_escape(&conclusion)
    ));
    html.push_str("</section>");

    html.push_str(r#"<section class="block"><h2>Что делать в первую очередь</h2>"#);
    if top.is_empty() {
        html.push_str(r#"<p class="empty-good">Критичных проблем не найдено: сайт прошёл основные проверки. Детали и ограничения охвата смотрите ниже.</p>"#);
    } else {
        html.push_str(r#"<ol class="top-list">"#);
        for (index, item) in top.iter().enumerate() {
            let badge_class = match item.priority.as_str() {
                "blocker" => "blocker",
                "important" => "important",
                _ => "nice",
            };
            html.push_str(&format!(
                r#"<li class="top-item"><span class="idx">{}</span><span class="title">{}</span><span class="priority {badge_class}">{}</span></li>"#,
                index + 1,
                html_escape(&item.title),
                html_escape(priority_label(&item.priority))
            ));
        }
        html.push_str("</ol>");
    }
    html.push_str("</section>");

    html.push_str(r#"<section class="block"><div class="insight-grid">"#);
    html.push_str(&format!(
        r#"<div class="panel"><h3>Находки по разделам</h3>{section_bars}</div><div class="panel"><h3>По исполнителям</h3>{role_bars}</div>"#
    ));
    html.push_str("</div>");
    html.push_str(&format!(
        r#"<div class="boundaries"><b>В работе:</b> найдено URL — {found_urls}, проверено глубоко — {checked_deep}, шаблонов — {templates_count}. Подробный охват, Lighthouse и ограничения проверки — на следующей странице.</div>"#
    ));
    html.push_str("</section></section>");

    html.push_str(r#"<section class="block details-page"><h2>Охват и ограничения</h2><dl class="coverage-list">"#);
    for (label, value) in coverage_items {
        html.push_str(&format!(
            r#"<div class="coverage-item"><dt>{}</dt><dd>{}</dd></div>"#,
            html_escape(label),
            html_escape(&value)
        ));
    }
    html.push_str("</dl>");
    if !templates.is_empty() {
        let parts: Vec<String> = templates
            .iter()
            .take(30)
            .map(|(template, count)| format!("{} ({})", html_escape(template), count))
            .collect();
        html.push_str(&format!(
            r#"<p class="templates"><b>Шаблоны:</b> {}</p>"#,
            parts.join(", ")
        ));
    }
    let excluded: Vec<String> = coverage
        .get("excluded_sections")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(html_escape))
                .collect()
        })
        .unwrap_or_default();
    if !excluded.is_empty() {
        html.push_str(&format!(
            r#"<p class="templates"><b>Исключённые разделы:</b> {}</p>"#,
            excluded.join(", ")
        ));
    }
    if let Some(lh) = coverage
        .get("homepage_lighthouse")
        .filter(|value| value.is_object())
    {
        let score = |key: &str| {
            lh["scores"]
                .get(key)
                .and_then(Value::as_u64)
                .map(|value| value.to_string())
                .unwrap_or_else(|| "—".into())
        };
        let metric = |key: &str| {
            lh["metrics"]
                .get(key)
                .and_then(Value::as_f64)
                .map(|value| format!("{value:.0}"))
                .unwrap_or_else(|| "—".into())
        };
        let cls = lh["metrics"]["cls"]
            .as_f64()
            .map(|value| format!("{value:.3}"))
            .unwrap_or_else(|| "—".into());
        html.push_str(&format!(
            r#"<p class="templates"><b>Lighthouse (главная, mobile, локально):</b> Performance {}, Accessibility {}, Best Practices {}, SEO {}; LCP {} мс, CLS {}, TBT {} мс.</p>"#,
            score("performance"),
            score("accessibility"),
            score("best_practices"),
            score("seo"),
            metric("lcp_ms"),
            cls,
            metric("tbt_ms")
        ));
    }
    if let Some(lh) = coverage
        .get("homepage_lighthouse_desktop")
        .filter(|value| value.is_object())
    {
        let score = |key: &str| {
            lh["scores"]
                .get(key)
                .and_then(Value::as_u64)
                .map(|value| value.to_string())
                .unwrap_or_else(|| "—".into())
        };
        html.push_str(&format!(
            r#"<p class="templates"><b>Lighthouse (главная, desktop, локально):</b> Performance {}, Accessibility {}, Best Practices {}, SEO {}.</p>"#,
            score("performance"),
            score("accessibility"),
            score("best_practices"),
            score("seo")
        ));
    }
    if let Some(items) = coverage
        .get("template_lighthouse")
        .and_then(Value::as_array)
    {
        for item in items.iter().take(5) {
            let url = item["url"].as_str().unwrap_or("");
            let score = |key: &str| {
                item["scores"]
                    .get(key)
                    .and_then(Value::as_u64)
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "—".into())
            };
            html.push_str(&format!(
                r#"<p class="templates"><b>Lighthouse (шаблон, mobile, локально):</b> {} — Performance {}, SEO {}.</p>"#,
                html_escape(url),
                score("performance"),
                score("seo")
            ));
        }
    }
    if let Some(checks) = coverage.get("checks").and_then(Value::as_array) {
        let incomplete: Vec<String> = checks
            .iter()
            .filter(|item| matches!(item["status"].as_str(), Some("partial" | "not_checked")))
            .map(|item| {
                let label = item["label"].as_str().unwrap_or("");
                let status = item["status"].as_str().unwrap_or("");
                let note = item["note"].as_str().unwrap_or("");
                if note.is_empty() {
                    format!(
                        "{}: {}",
                        label,
                        if status == "partial" {
                            "частично"
                        } else {
                            "не проверялось"
                        }
                    )
                } else {
                    format!(
                        "{}: {} ({})",
                        label,
                        if status == "partial" {
                            "частично"
                        } else {
                            "не проверялось"
                        },
                        note
                    )
                }
            })
            .collect();
        if !incomplete.is_empty() {
            html.push_str(&format!(
                r#"<p class="templates"><b>Ограничения проверки:</b> {}</p>"#,
                html_escape(&incomplete.join("; "))
            ));
        }
    }
    if let Some(warnings) = coverage.get("warnings").and_then(Value::as_array) {
        let list: Vec<String> = warnings
            .iter()
            .filter_map(|item| item.as_str().map(html_escape))
            .take(12)
            .collect();
        if !list.is_empty() {
            html.push_str(&format!(
                r#"<p class="templates"><b>Предупреждения:</b> {}</p>"#,
                list.join("; ")
            ));
        }
    }
    if coverage
        .get("full_scan")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let scope_text = coverage
            .get("full_scan_scope")
            .and_then(Value::as_str)
            .unwrap_or("весь сайт");
        let requested = coverage
            .get("full_scan_requested")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let truncated = coverage
            .get("full_scan_truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let suffix = if truncated {
            " (лимит достигнут, часть URL не проверена)"
        } else {
            ""
        };
        html.push_str(&format!(
            r#"<p class="templates"><b>Режим:</b> полный обход {scope_text}, URL в области: {requested}{suffix}</p>"#,
            scope_text = html_escape(scope_text),
            requested = requested,
            suffix = suffix
        ));
    }
    html.push_str("</section>");

    let mut sections: [(&str, &str, ReportSection, Vec<&Finding>); 4] = [
        (
            "1. Техническая часть",
            "Для программиста: доступность сайта, индексация, robots.txt, sitemap, редиректы, canonical, скорость, мобильность и другие технические ошибки.",
            ReportSection::Technical,
            Vec::new(),
        ),
        (
            "2. SEO-исправления на стороне программиста",
            "То, что программист может исправить с точки зрения SEO: alt, генерация title и description, метатеги, разметка и структурированные данные.",
            ReportSection::SeoProgrammer,
            Vec::new(),
        ),
        (
            "3. Контентная часть",
            "Тексты, заголовки, описания, структура контента и смысловые доработки для копирайтера и контент-менеджера.",
            ReportSection::Content,
            Vec::new(),
        ),
        (
            "4. Общие, дизайновые и субъективные рекомендации",
            "Рекомендации общего характера: дизайн, удобство, конверсия, всплывающие окна, чаты и другие субъективные улучшения.",
            ReportSection::General,
            Vec::new(),
        ),
    ];
    for item in findings {
        if !finding_is_active(item) {
            continue;
        }
        let section = finding_section(item);
        if let Some((_, _, _, items)) = sections.iter_mut().find(|(_, _, key, _)| *key == section) {
            items.push(item);
        }
    }
    for (title, lead, _, items) in sections {
        if items.is_empty() {
            continue;
        }
        let mut items = items;
        items.sort_by_key(|item| priority_rank(&item.priority));
        html.push_str(r#"<section class="section"><div class="section-intro">"#);
        html.push_str(&format!(
            r#"<div class="section-head"><h2>{}</h2><span class="section-count">Находок: {}</span></div><p class="section-lead">{}</p>"#,
            html_escape(title),
            items.len(),
            html_escape(lead)
        ));
        html.push_str("</div>");
        for item in items {
            let badge_class = match item.priority.as_str() {
                "blocker" => "blocker",
                "important" => "important",
                _ => "nice",
            };
            render_finding_card(&mut html, item, badge_class);
        }
        html.push_str("</section>");
    }

    let changes: Vec<&Finding> = findings
        .iter()
        .filter(|f| f.run_status.is_some() && f.status != "ignored")
        .collect();
    if !changes.is_empty() {
        html.push_str(&format!(
            r#"<section class="section"><div class="section-head"><h2>Статусы находок</h2><span class="section-count">Находок: {}</span></div><table class="status-table"><thead><tr><th>Находка</th><th>Статус</th></tr></thead><tbody>"#,
            changes.len()
        ));
        for item in changes {
            html.push_str(&format!(
                r#"<tr><td class="name">{}</td><td class="badge">{}</td></tr>"#,
                html_escape(&item.title),
                html_escape(status_label(item.run_status.as_deref().unwrap_or("")))
            ));
        }
        html.push_str("</tbody></table></section>");
    }

    html.push_str(r#"<section class="section"><div class="section-head"><h2>Методика</h2></div><p class="method">Аудит проведён снаружи сайта по публичным страницам: обнаружение URL по sitemap и внутренним ссылкам, проверка robots.txt и sitemap, технические и on-page проверки, замеры скорости, анализ контента и бизнес-смысла моделью. Использованы только бесплатные источники и инструменты приложения. Внешние входящие ссылки и данные закрытых разделов не проверялись. Если охват ограничен — это указано в блоке «Охват и ограничения».</p><p class="footer-note">Сформировано в SEO-S. Автор приложения — Михаил Базаров, <a href="https://bazarow.ru/">bazarow.ru</a>. Факты проверены инструментами, спорные выводы помечены как гипотезы.</p></section>"#);
    html.push_str("</body></html>");
    html
}

fn timestamp(format: &str, fallback: &str) -> String {
    let format_desc = time::format_description::parse_borrowed::<2>(format).unwrap_or_default();
    time::OffsetDateTime::now_utc()
        .format(&format_desc)
        .unwrap_or_else(|_| fallback.to_string())
}

fn sanitize_filename(input: &str) -> String {
    input
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '.' {
                ch
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

pub fn generate_report(
    workarea: &Workarea,
    store: &Store,
    session_id: i64,
    audit_id: i64,
    is_final: bool,
) -> Result<DocumentRow, AppError> {
    let session = store.get_session(session_id)?;
    let audit = store.get_audit(audit_id)?;
    if audit.session_id != session_id {
        return Err(AppError::State("аудит не относится к сессии".into()));
    }
    let findings = store.findings_for_run(audit_id)?;
    let coverage = audit.coverage.clone().unwrap_or(Value::Null);
    let html = render_report_html(&session, &audit, &coverage, &findings, is_final);
    let reports_dir = workarea.audit_dir(session_id, audit_id).join("reports");
    fs::create_dir_all(&reports_dir)?;
    let stamp = timestamp("[year][month][day]-[hour][minute]", "report");
    let domain = sanitize_filename(&session.domain);
    let stage_slug = if is_final { "final" } else { "intermediate" };
    let pdf_path = reports_dir.join(format!("{domain}-seo-audit-{stage_slug}-{stamp}.pdf"));
    let date = audit.started_at.chars().take(10).collect::<String>();
    let header = format!(
        r#"<div style="width:100%;padding:0 14mm 3px;border-bottom:0.5px solid #dbe2df;color:#68747b;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Arial,sans-serif;font-size:8px;display:flex;justify-content:space-between;"><span style="font-weight:600;letter-spacing:.08em;">SEO-S · SEO-АУДИТ</span><span>{} · {}</span></div>"#,
        escape_html(&session.domain),
        escape_html(&date)
    );
    let footer = format!(
        r#"<div style="width:100%;padding:3px 14mm 0;border-top:0.5px solid #dbe2df;color:#68747b;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Arial,sans-serif;font-size:8px;display:flex;justify-content:space-between;gap:8px;"><span>{} · SEO-S</span><span>Разработано Михаилом Базаровым · bazarow.ru</span><span>стр. <span class="pageNumber"></span> из <span class="totalPages"></span></span></div>"#,
        escape_html(&session.domain)
    );
    let pdf = browser::html_to_pdf_with_header_footer(&html, &header, &footer)?;
    fs::write(&pdf_path, &pdf)?;
    let title = format!(
        "SEO-аудит {} — {} отчёт от {}",
        session.domain,
        if is_final {
            "итоговый"
        } else {
            "промежуточный"
        },
        stamp
    );
    store.add_document(
        session_id,
        Some(audit_id),
        "audit",
        "pdf",
        &title,
        &pdf_path.to_string_lossy(),
    )
}

/// Дополнительный документ по запросу из чата (PDF или Markdown).
pub fn generate_extra_document(
    workarea: &Workarea,
    store: &Store,
    session_id: i64,
    audit_id: Option<i64>,
    title: &str,
    content: &str,
    format: &str,
) -> Result<DocumentRow, AppError> {
    let _ = store.get_session(session_id)?;
    let docs_dir = workarea.session_dir(session_id).join("documents");
    fs::create_dir_all(&docs_dir)?;
    let stamp = timestamp("[year][month][day]-[hour][minute][second]", "doc");
    let safe_title = sanitize_filename(title);
    let format = if format.eq_ignore_ascii_case("md") || format.eq_ignore_ascii_case("markdown") {
        "md"
    } else if format.eq_ignore_ascii_case("csv") {
        "csv"
    } else {
        "pdf"
    };
    let path = docs_dir.join(format!(
        "{}-{}.{format}",
        if safe_title.is_empty() {
            "document"
        } else {
            &safe_title
        },
        stamp
    ));
    if format == "pdf" {
        let html = format!(
            "<!doctype html><html lang=\"ru\"><head><meta charset=\"utf-8\"><title>{}</title><style>body{{font-family:-apple-system,BlinkMacSystemFont,\"Segoe UI\",Arial,sans-serif;font-size:11pt;line-height:1.45;margin:14mm;color:#1f2937}}h1{{font-size:18pt}}pre{{white-space:pre-wrap;font-family:inherit;font-size:11pt}}.author{{margin-top:8mm;padding-top:3mm;border-top:.5pt solid #dbe2df;color:#68747b;font-size:8.5pt}}.author a{{color:#1f5f66}}</style></head><body><h1>{}</h1><pre>{}</pre><p class=\"author\">Подготовлено в SEO-S. Автор приложения — Михаил Базаров, <a href=\"https://bazarow.ru/\">bazarow.ru</a>.</p></body></html>",
            escape_html(title),
            escape_html(title),
            escape_html(content)
        );
        let pdf = browser::html_to_pdf(&html)?;
        fs::write(&path, pdf)?;
    } else {
        fs::write(&path, content)?;
    }
    store.add_document(
        session_id,
        audit_id,
        "extra",
        format,
        title,
        &path.to_string_lossy(),
    )
}

pub fn default_save_dir(workarea: &Workarea) -> PathBuf {
    if let Ok(settings) = workarea.load_settings() {
        if let Some(dir) = settings.default_pdf_dir {
            if !dir.trim().is_empty() {
                return PathBuf::from(dir);
            }
        }
    }
    dirs::desktop_dir().unwrap_or_else(|| workarea.root().to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn report_html_escapes_untrusted_content_and_has_cyrillic() {
        let session = Session {
            id: 1,
            title: "example.com".into(),
            domain: "example.com".into(),
            start_url: "https://example.com".into(),
            created_at: "2026-12-23T10:00:00Z".into(),
            updated_at: "2026-12-23T10:00:00Z".into(),
            last_audit_status: Some("complete".into()),
            last_audit_at: None,
            open_findings: 1,
            excluded_sections: vec![],
        };
        let audit = AuditRow {
            id: 1,
            session_id: 1,
            status: "complete".into(),
            started_at: "2026-12-23T10:00:00Z".into(),
            finished_at: Some("2026-12-23T10:05:00Z".into()),
            coverage: Some(json!({"found_urls": 10, "checked_deep": 3, "templates_count": 2})),
            summary: None,
            error: None,
        };
        let finding = Finding {
            id: 1,
            session_id: 1,
            fingerprint: "fp".into(),
            check_id: "meta_duplicate_title".into(),
            category: "meta".into(),
            title: "Дубли <script>alert(1)</script>".into(),
            description: "Описание с <b>тегом</b> и кириллицей".into(),
            target: "/product/*".into(),
            evidence: json!({"examples": ["/product/1"]}),
            recommendation: "Сделать уникальным".into(),
            priority: "important".into(),
            assignees: vec!["copywriter".into(), "programmer".into()],
            confidence: "confirmed".into(),
            status: "open".into(),
            first_audit_id: Some(1),
            last_audit_id: Some(1),
            created_at: String::new(),
            updated_at: String::new(),
            run_status: Some("new".into()),
        };
        let html = render_report_html(
            &session,
            &audit,
            &audit.coverage.clone().unwrap(),
            &[finding],
            false,
        );
        assert!(html.contains("SEO-аудит: example.com"));
        assert!(html.contains("Промежуточный отчёт"));
        assert!(html.contains("<dd>промежуточный</dd>"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(html.contains("Копирайтер, Программист"));
        assert!(html.contains("Краткая выжимка"));
        assert!(html.contains(r#"class="doc-header""#));
        assert!(html.contains(r#"class="summary""#));
        assert!(html.contains(r#"class="top-item""#));
        assert!(html.contains(r#"class="finding-block recommendation""#));
        assert!(!html.contains("Доказательство"));
        assert!(!html.contains("/product/1"));
    }

    #[test]
    fn report_groups_by_work_type_in_requested_order() {
        let session = Session {
            id: 1,
            title: "example.com".into(),
            domain: "example.com".into(),
            start_url: "https://example.com".into(),
            created_at: "2026-12-23T10:00:00Z".into(),
            updated_at: "2026-12-23T10:00:00Z".into(),
            last_audit_status: None,
            last_audit_at: None,
            open_findings: 4,
            excluded_sections: vec![],
        };
        let audit = AuditRow {
            id: 1,
            session_id: 1,
            status: "complete".into(),
            started_at: "2026-12-23T10:00:00Z".into(),
            finished_at: None,
            coverage: None,
            summary: None,
            error: None,
        };
        let make = |id: i64, category: &str, assignee: &str, title: &str| Finding {
            id,
            session_id: 1,
            fingerprint: format!("fp-{id}"),
            check_id: category.into(),
            category: category.into(),
            title: title.into(),
            description: "Описание".into(),
            target: "/".into(),
            evidence: json!({}),
            recommendation: "Сделать".into(),
            priority: "important".into(),
            assignees: vec![assignee.into()],
            confidence: "confirmed".into(),
            status: "open".into(),
            first_audit_id: Some(1),
            last_audit_id: Some(1),
            created_at: String::new(),
            updated_at: String::new(),
            run_status: None,
        };
        let findings = vec![
            make(1, "design", "owner", "Бесячие всплывающие окна"),
            make(2, "content", "copywriter", "Слабый текст на главной"),
            make(3, "meta", "programmer", "Не хватает alt и title"),
            make(4, "technical", "programmer", "Ошибка 500 в sitemap"),
        ];
        let html = render_report_html(&session, &audit, &json!({}), &findings, true);
        assert!(html.contains("Итоговый отчёт"));
        assert!(html.contains("<dd>итоговый</dd>"));
        let tech = html.find("Техническая часть").unwrap();
        let seo = html
            .find("SEO-исправления на стороне программиста")
            .unwrap();
        let content = html.find("Контентная часть").unwrap();
        let general = html
            .find("Общие, дизайновые и субъективные рекомендации")
            .unwrap();
        assert!(tech < seo && seo < content && content < general);
        assert!(html[tech..seo].contains("Ошибка 500 в sitemap"));
        assert!(html[seo..content].contains("Не хватает alt и title"));
        assert!(html[content..general].contains("Слабый текст на главной"));
        assert!(html[general..].contains("Бесячие всплывающие окна"));
    }

    #[test]
    fn links_become_clickable_and_grouped_pages_render_as_list() {
        let linked = linkify_text("Пример: https://example.com/a; и ещё https://example.com/b.");
        assert!(linked.contains(r#"<a href="https://example.com/a">https://example.com/a</a>;"#));
        assert!(linked.contains(r#"<a href="https://example.com/b">https://example.com/b</a>."#));

        let session = Session {
            id: 1,
            title: "example.com".into(),
            domain: "example.com".into(),
            start_url: "https://example.com/".into(),
            created_at: "2026-12-24T10:00:00Z".into(),
            updated_at: "2026-12-24T10:00:00Z".into(),
            last_audit_status: None,
            last_audit_at: None,
            open_findings: 1,
            excluded_sections: vec![],
        };
        let audit = AuditRow {
            id: 1,
            session_id: 1,
            status: "complete".into(),
            started_at: "2026-12-24T10:00:00Z".into(),
            finished_at: None,
            coverage: None,
            summary: None,
            error: None,
        };
        let finding = Finding {
            id: 1,
            session_id: 1,
            fingerprint: "canonical_missing:site".into(),
            check_id: "canonical_missing".into(),
            category: "canonical".into(),
            title: "Нет canonical".into(),
            description: "На части страниц нет rel=canonical. Затронуто шаблонов: 2, страниц: 2."
                .into(),
            target: "/about, /contacts".into(),
            evidence: json!({
                "affected_pages": 2,
                "templates": ["/about", "/contacts"],
                "examples": [
                    {"template": "/about", "detail": "rel=canonical отсутствует", "example": "https://example.com/about", "count": 1},
                    {"template": "/contacts", "detail": "rel=canonical отсутствует", "example": "https://example.com/contacts", "count": 1}
                ]
            }),
            recommendation: "Добавить абсолютный canonical.".into(),
            priority: "important".into(),
            assignees: vec!["programmer".into()],
            confidence: "confirmed".into(),
            status: "open".into(),
            first_audit_id: Some(1),
            last_audit_id: Some(1),
            created_at: String::new(),
            updated_at: String::new(),
            run_status: None,
        };
        let html = render_report_html(&session, &audit, &json!({}), &[finding], true);
        assert!(html.contains("Где смотреть"));
        assert!(
            html.contains(r#"<a href="https://example.com/about">https://example.com/about</a>"#)
        );
        assert!(html.contains(
            r#"<a href="https://example.com/contacts">https://example.com/contacts</a>"#
        ));
        assert!(!html.contains("rel=canonical отсутствует"));
        assert!(!html.contains("В проверенной выборке"));
    }

    #[test]
    fn filename_sanitizer_keeps_ascii() {
        assert_eq!(sanitize_filename("example.com"), "example.com");
        assert_eq!(sanitize_filename("example-сайт"), "example");
    }
}
