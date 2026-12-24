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
        .map(|label| format!(r#"<span class="status">{}</span>"#, escape_html(label)))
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
        r#"<p class="finding-roles">Кому: {}</p>"#,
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

pub fn render_report_html(
    session: &Session,
    audit: &AuditRow,
    coverage: &Value,
    findings: &[Finding],
    is_final: bool,
) -> String {
    let html_escape = escape_html;
    let blocker = findings
        .iter()
        .filter(|f| finding_is_active(f) && f.priority == "blocker")
        .count();
    let important = findings
        .iter()
        .filter(|f| finding_is_active(f) && f.priority == "important")
        .count();
    let nice = findings
        .iter()
        .filter(|f| finding_is_active(f) && f.priority == "nice_to_have")
        .count();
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
        (
            "Найдено URL",
            coverage
                .get("found_urls")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .to_string(),
        ),
        (
            "Проверено глубоко",
            coverage
                .get("checked_deep")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .to_string(),
        ),
        (
            "Шаблонов",
            coverage
                .get("templates_count")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .to_string(),
        ),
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
        (
            "Sitemap URL",
            coverage
                .get("sitemap_urls")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .to_string(),
        ),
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
    let mut html = String::new();
    html.push_str(
        r#"<!doctype html>
<html lang="ru"><head><meta charset="utf-8"><title>"#,
    );
    html.push_str(&html_escape(&format!("SEO-аудит {}", session.domain)));
    html.push_str(
        r#"</title><style>
      @page { size: A4; margin: 16mm 15mm; }
      * { box-sizing: border-box; }
      html { -webkit-print-color-adjust: exact; print-color-adjust: exact; }
      body { margin: 0; background: #fff; color: #22272e; font-family: Georgia, 'Times New Roman', serif; font-size: 10.4pt; line-height: 1.48; }
      h1, h2, h3, p { margin-top: 0; }
      p { margin-bottom: 2.6mm; }
      .sans { font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; }
      .cover { page-break-after: always; break-after: page; }
      .doc-header { padding-bottom: 5mm; border-bottom: 1.4pt solid #22272e; margin-bottom: 6mm; }
      .doc-brand { margin-bottom: 8mm; color: #22272e; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 9pt; font-weight: 700; letter-spacing: .02em; }
      .doc-header h1 { margin: 0 0 2mm; color: #171b21; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 23pt; line-height: 1.15; letter-spacing: -.015em; }
      .doc-url { margin-bottom: 5mm; color: #5b6470; font-size: 9.5pt; overflow-wrap: anywhere; }
      .doc-meta { display: flex; flex-wrap: wrap; gap: 2mm 7mm; margin: 0; color: #4c5561; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.7pt; }
      .doc-meta div { display: flex; gap: 1.5mm; }
      .doc-meta dt { color: #7a828c; }
      .doc-meta dd { margin: 0; color: #29303a; font-weight: 500; }
      .report-note { max-width: 82ch; margin: 4mm 0 0; padding: 2.5mm 0; border-top: .5pt solid #d6d8dc; border-bottom: .5pt solid #d6d8dc; color: #4c5561; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.8pt; line-height: 1.45; }
      .report-note b { color: #22272e; font-weight: 600; }
      .block { margin-bottom: 6mm; }
      .block > h2 { margin: 0 0 2.5mm; color: #171b21; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 11.5pt; font-weight: 650; letter-spacing: -.005em; }
      .summary { display: grid; grid-template-columns: 34mm 1fr; gap: 7mm; align-items: start; padding-bottom: 5mm; border-bottom: .5pt solid #d6d8dc; }
      .summary-number { margin-bottom: 1.5mm; color: #171b21; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 34pt; font-weight: 700; line-height: .95; font-variant-numeric: tabular-nums; }
      .summary-caption { color: #68707b; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.7pt; line-height: 1.3; }
      .summary-breakdown { display: flex; flex-wrap: wrap; gap: 2mm 7mm; margin-top: 3mm; color: #4c5561; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.5pt; }
      .summary-breakdown b { color: #171b21; font-weight: 600; }
      .top-label { margin-bottom: 1.5mm; color: #68707b; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.5pt; font-weight: 600; }
      .top-list { list-style: none; margin: 0; padding: 0; }
      .top-item { display: grid; grid-template-columns: 5.5mm 1fr auto; gap: 0 3mm; align-items: baseline; padding: 1.7mm 0; border-bottom: .5pt solid #e2e4e8; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 9.2pt; }
      .top-item:last-child { border-bottom: none; }
      .top-item .idx { color: #7a828c; font-variant-numeric: tabular-nums; }
      .top-item .title { color: #22272e; line-height: 1.35; }
      .coverage-list { display: grid; grid-template-columns: 1fr 1fr; gap: 0 9mm; margin: 0; }
      .coverage-item { display: flex; justify-content: space-between; gap: 3mm; padding: 1.4mm 0; border-bottom: .5pt solid #e4e6ea; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.6pt; }
      .coverage-item dt { color: #68707b; }
      .coverage-item dd { margin: 0; color: #22272e; font-weight: 500; text-align: right; }
      .templates { margin-top: 2.5mm; color: #68707b; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.2pt; line-height: 1.45; overflow-wrap: anywhere; }
      .empty-good { padding: 3mm 0; border-top: .5pt solid #d6d8dc; border-bottom: .5pt solid #d6d8dc; color: #2f5d45; font-size: 9.5pt; }
      .priority { font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.1pt; font-weight: 600; white-space: nowrap; }
      .priority.blocker { color: #991b1b; }
      .priority.important { color: #8a4b0f; }
      .priority.nice { color: #46627a; }
      .section { margin-top: 7mm; }
      .section-intro { page-break-inside: avoid; break-inside: avoid; page-break-after: avoid; break-after: avoid; }
      .section-intro + .finding { page-break-before: avoid; break-before: avoid; }
      .section-head { display: flex; align-items: baseline; gap: 3mm; padding-bottom: 1.8mm; border-bottom: 1pt solid #22272e; margin-bottom: 2.5mm; }
      .section-head h2 { margin: 0; color: #171b21; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 15pt; line-height: 1.2; letter-spacing: -.01em; }
      .section-count { color: #68707b; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.5pt; font-weight: 500; white-space: nowrap; }
      .section-lead { max-width: 74ch; margin-bottom: 4.5mm; color: #68707b; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.9pt; line-height: 1.45; page-break-after: avoid; break-after: avoid; }
      .finding { margin-bottom: 4.5mm; padding-bottom: 4.5mm; border-bottom: .5pt solid #d6d8dc; page-break-inside: avoid; break-inside: avoid; }
      .finding:last-child { margin-bottom: 0; border-bottom: none; }
      .finding-head { display: flex; align-items: baseline; justify-content: space-between; gap: 5mm; margin-bottom: 1.4mm; }
      .finding-head h3 { margin: 0; color: #171b21; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 11.3pt; font-weight: 650; line-height: 1.32; }
      .finding-labels { flex: none; white-space: nowrap; }
      .status { margin-left: 3mm; color: #68707b; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.1pt; }
      .finding-roles { margin-bottom: 2mm; color: #68707b; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.3pt; }
      .finding-block { margin-top: 2.2mm; }
      .finding-block .label { margin-bottom: .7mm; color: #68707b; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8pt; font-weight: 600; }
      .finding-block p { margin-bottom: 0; }
      .target { color: #2f3640; font-family: 'SF Mono', Menlo, Consolas, monospace; font-size: 8.4pt; overflow-wrap: anywhere; }
      .finding-block a { color: #2f4f6f; text-decoration: underline; text-decoration-thickness: .4pt; text-underline-offset: 1pt; overflow-wrap: anywhere; }
      .finding-pages { list-style: none; margin: 0; padding: 0; }
      .finding-pages li { margin: 0 0 1.2mm; line-height: 1.4; overflow-wrap: anywhere; }
      .finding-pages li:last-child { margin-bottom: 0; }
      .page-template { color: #2f3640; font-family: 'SF Mono', Menlo, Consolas, monospace; font-size: 8.5pt; }
      .page-count { color: #68707b; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.2pt; white-space: nowrap; }
      .hypothesis { margin: 1.8mm 0 0; color: #7a4b12; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.3pt; }
      .status-list { list-style: none; margin: 0; padding: 0; }
      .status-list li { display: flex; justify-content: space-between; gap: 5mm; padding: 1.8mm 0; border-bottom: .5pt solid #e2e4e8; font-size: 9.5pt; page-break-inside: avoid; break-inside: avoid; }
      .status-list li:last-child { border-bottom: none; }
      .status-list .name { color: #22272e; }
      .status-list .badge { color: #68707b; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.2pt; white-space: nowrap; }
      .method { max-width: 74ch; margin-bottom: 5mm; color: #5b6470; font-size: 9.2pt; }
      .footer-note { margin: 0; padding-top: 2.5mm; border-top: .5pt solid #d6d8dc; color: #7a828c; font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Arial, sans-serif; font-size: 8.1pt; }
    </style></head><body>
"#,
    );
    let total = blocker + important + nice;
    let mut top: Vec<&Finding> = findings
        .iter()
        .filter(|finding| finding_is_active(finding))
        .collect();
    top.sort_by_key(|finding| priority_rank(&finding.priority));
    top.truncate(5);

    html.push_str(r#"<section class="cover">"#);
    html.push_str(r#"<header class="doc-header"><div class="doc-brand">SEO-S</div>"#);
    html.push_str(&format!(
        "<h1>SEO-аудит: {}</h1>",
        html_escape(&session.domain)
    ));
    html.push_str(&format!(
        r#"<p class="doc-url">{}</p>"#,
        html_escape(&session.start_url)
    ));
    html.push_str(r#"<dl class="doc-meta">"#);
    html.push_str(&format!(
        r#"<div><dt>Тип</dt><dd>{}</dd></div>"#,
        if reaudit {
            "повторный"
        } else {
            "первичный"
        }
    ));
    html.push_str(&format!(
        r#"<div><dt>Дата</dt><dd>{}</dd></div>"#,
        html_escape(&started)
    ));
    html.push_str(&format!(
        r#"<div><dt>Аудит</dt><dd>#{}</dd></div>"#,
        audit.id
    ));
    html.push_str(&format!(
        r#"<div><dt>Отчёт</dt><dd>{}</dd></div>"#,
        if is_final {
            "итоговый"
        } else {
            "промежуточный"
        }
    ));
    html.push_str("</dl>");
    if is_final {
        html.push_str(r#"<p class="report-note"><b>Итоговый отчёт.</b> Учитывает все находки, включая добавленные после анализа ИИ.</p>"#);
    } else {
        html.push_str(r#"<p class="report-note"><b>Промежуточный отчёт.</b> Сформирован сразу после обхода, до анализа ИИ. Полный отчёт с выводами анализа появится отдельным документом.</p>"#);
    }
    html.push_str("</header>");

    html.push_str(r#"<section class="block"><h2>Краткая выжимка</h2><div class="summary">"#);
    html.push_str(&format!(
        r#"<div><div class="summary-number">{total}</div><div class="summary-caption">проблем требуют внимания</div><div class="summary-breakdown"><span>Блокеры <b>{blocker}</b></span><span>Важно <b>{important}</b></span><span>Желательно <b>{nice}</b></span></div></div>"#
    ));
    html.push_str("<div>");
    if top.is_empty() {
        html.push_str(r#"<p class="empty-good">Критичных проблем не найдено: сайт прошёл основные проверки. Детали и ограничения охвата смотрите ниже.</p>"#);
    } else {
        html.push_str(
            r#"<div class="top-label">Что делать в первую очередь</div><ol class="top-list">"#,
        );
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
    html.push_str("</div></div></section>");

    html.push_str(r#"<section class="block"><h2>Охват аудита</h2><dl class="coverage-list">"#);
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
    html.push_str("</section></section>");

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
            r#"<section class="section"><div class="section-head"><h2>Статусы находок</h2><span class="section-count">Находок: {}</span></div><ul class="status-list">"#,
            changes.len()
        ));
        for item in changes {
            html.push_str(&format!(
                r#"<li><span class="name">{}</span><span class="badge">{}</span></li>"#,
                html_escape(&item.title),
                html_escape(status_label(item.run_status.as_deref().unwrap_or("")))
            ));
        }
        html.push_str("</ul></section>");
    }

    html.push_str(r#"<section class="section"><div class="section-head"><h2>Методика</h2></div><p class="method">Аудит проведён снаружи сайта по публичным страницам: обнаружение URL по sitemap и внутренним ссылкам, проверка robots.txt и sitemap, технические и on-page проверки, замеры скорости, анализ контента и бизнес-смысла моделью. Использованы только бесплатные источники и инструменты приложения. Внешние входящие ссылки и данные закрытых разделов не проверялись. Если охват ограничен — это указано в блоке «Охват аудита».</p><p class="footer-note">Сформировано SEO-S. Факты проверены инструментами, спорные выводы помечены как гипотезы.</p></section>"#);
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
    let pdf = browser::html_to_pdf(&html)?;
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
            "<!doctype html><html lang=\"ru\"><head><meta charset=\"utf-8\"><title>{}</title><style>body{{font-family:-apple-system,BlinkMacSystemFont,\"Segoe UI\",Arial,sans-serif;font-size:11pt;line-height:1.45;margin:14mm;color:#1f2937}}h1{{font-size:18pt}}pre{{white-space:pre-wrap;font-family:inherit;font-size:11pt}}</style></head><body><h1>{}</h1><pre>{}</pre></body></html>",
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
