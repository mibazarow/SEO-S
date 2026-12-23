use std::fs;
use std::path::PathBuf;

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

fn priority_label(priority: &str) -> &'static str {
    match priority {
        "blocker" => "Блокер",
        "important" => "Важно",
        _ => "Желательно",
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
        "ignored" => "исключено",
        _ => "",
    }
}

fn compact_json(value: &Value) -> String {
    let text = serde_json::to_string_pretty(value).unwrap_or_default();
    let limited: String = text.chars().take(1600).collect();
    if text.chars().count() > 1600 {
        format!("{limited}\n…")
    } else {
        limited
    }
}

pub fn render_report_html(
    session: &Session,
    audit: &AuditRow,
    coverage: &Value,
    findings: &[Finding],
) -> String {
    let html_escape = escape_html;
    let blocker = findings.iter().filter(|f| f.priority == "blocker" && f.status != "ignored").count();
    let important = findings.iter().filter(|f| f.priority == "important" && f.status != "ignored").count();
    let nice = findings.iter().filter(|f| f.priority == "nice_to_have" && f.status != "ignored").count();
    let reaudit = audit.id > 1
        || findings
            .iter()
            .any(|f| matches!(f.run_status.as_deref(), Some("fixed" | "regressed" | "new" | "still_open")));
    let started = audit.started_at.chars().take(19).collect::<String>().replace('T', " ");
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
        ("Найдено URL", coverage.get("found_urls").and_then(Value::as_u64).unwrap_or(0).to_string()),
        ("Проверено глубоко", coverage.get("checked_deep").and_then(Value::as_u64).unwrap_or(0).to_string()),
        ("Шаблонов", coverage.get("templates_count").and_then(Value::as_u64).unwrap_or(0).to_string()),
        ("robots.txt", if coverage.get("robots_exists").and_then(Value::as_bool).unwrap_or(false) { "найден".into() } else { "не найден".into() }),
        ("Sitemap URL", coverage.get("sitemap_urls").and_then(Value::as_u64).unwrap_or(0).to_string()),
        ("JS-рендер", if coverage.get("rendered").and_then(Value::as_u64).unwrap_or(0) > 0 { format!("страниц: {}", coverage.get("rendered").and_then(Value::as_u64).unwrap_or(0)) } else { "не требовался".into() }),
    ];
    let mut html = String::new();
    html.push_str("<!doctype html><html lang=\"ru\"><head><meta charset=\"utf-8\"><title>");
    html.push_str(&html_escape(&format!("SEO-аудит {}", session.domain)));
    html.push_str("</title><style>
      @page { size: A4; margin: 16mm 14mm; }
      * { box-sizing: border-box; }
      body { font-family: -apple-system, BlinkMacSystemFont, \"Segoe UI\", Roboto, Arial, sans-serif; color: #1f2937; font-size: 11pt; line-height: 1.45; margin: 0; }
      h1 { font-size: 22pt; margin: 0 0 4mm; color: #0f172a; }
      h2 { font-size: 15pt; margin: 8mm 0 3mm; padding-bottom: 2mm; border-bottom: 1px solid #cbd5e1; color: #0f172a; }
      h3 { font-size: 12pt; margin: 0 0 2mm; }
      .meta { color: #475569; font-size: 10pt; margin-bottom: 6mm; }
      .meta span { margin-right: 6mm; }
      .coverage { display: grid; grid-template-columns: 1fr 1fr; gap: 1mm 8mm; background: #f8fafc; border: 1px solid #e2e8f0; border-radius: 4px; padding: 4mm; margin-bottom: 6mm; }
      .coverage div { font-size: 10pt; }
      .coverage b { color: #0f172a; }
      .summary-box { border: 1px solid #cbd5e1; border-radius: 4px; padding: 4mm; margin-bottom: 6mm; }
      .finding { border: 1px solid #cbd5e1; border-radius: 4px; padding: 4mm; margin-bottom: 4mm; page-break-inside: avoid; break-inside: avoid; }
      .finding .top { display: flex; justify-content: space-between; align-items: baseline; gap: 3mm; margin-bottom: 2mm; }
      .badges { white-space: nowrap; font-size: 8.5pt; }
      .badge { display: inline-block; padding: 0.5mm 2mm; border-radius: 3px; border: 1px solid #94a3b8; margin-left: 1mm; color: #334155; }
      .badge.blocker { background: #fee2e2; border-color: #fca5a5; color: #991b1b; }
      .badge.important { background: #fef3c7; border-color: #fcd34d; color: #92400e; }
      .badge.nice { background: #e0f2fe; border-color: #7dd3fc; color: #075985; }
      .field { margin-top: 2mm; }
      .field .label { font-size: 8.5pt; text-transform: uppercase; letter-spacing: 0.02em; color: #64748b; }
      .field .value { font-size: 10.5pt; }
      pre { background: #f8fafc; border: 1px solid #e2e8f0; border-radius: 3px; padding: 2.5mm; font-size: 8.5pt; white-space: pre-wrap; word-break: break-word; margin: 1.5mm 0 0; font-family: \"SF Mono\", Menlo, Consolas, monospace; }
      ul { margin: 2mm 0 0 5mm; padding: 0; }
      li { margin-bottom: 1mm; }
      .muted { color: #64748b; font-size: 9.5pt; }
    </style></head><body>");
    html.push_str(&format!("<h1>SEO-аудит: {}</h1>", html_escape(&session.domain)));
    html.push_str(&format!(
        "<div class=\"meta\"><span>Тип: {}</span><span>Дата: {}</span><span>Аудит #{}</span><span>Стартовый URL: {}</span></div>",
        if reaudit { "повторный" } else { "первичный" },
        html_escape(&started),
        audit.id,
        html_escape(&session.start_url)
    ));
    html.push_str("<div class=\"coverage\">");
    for (label, value) in coverage_items {
        html.push_str(&format!("<div><b>{}</b>: {}</div>", html_escape(label), html_escape(&value)));
    }
    html.push_str("</div>");
    if !templates.is_empty() {
        html.push_str("<div class=\"field\"><div class=\"label\">Шаблоны</div><div class=\"value\">");
        let parts: Vec<String> = templates
            .iter()
            .take(30)
            .map(|(template, count)| format!("{} ({})", html_escape(template), count))
            .collect();
        html.push_str(&parts.join(", "));
        html.push_str("</div></div>");
    }
    html.push_str(&format!(
        "<div class=\"summary-box\"><h3>Краткая выжимка</h3><ul><li>Блокеры: {blocker}</li><li>Важные: {important}</li><li>Желательные: {nice}</li></ul>"
    ));
    let top: Vec<&Finding> = findings
        .iter()
        .filter(|f| f.status != "ignored")
        .take(7)
        .collect();
    if !top.is_empty() {
        html.push_str("<div class=\"field\"><div class=\"label\">Что делать в первую очередь</div><ul>");
        for item in top {
            html.push_str(&format!("<li>{} — {}</li>", html_escape(&item.title), html_escape(priority_label(&item.priority))));
        }
        html.push_str("</ul></div>");
    }
    html.push_str("</div>");

    let mut groups: [(&str, Vec<&Finding>); 3] = [
        ("Блокеры", Vec::new()),
        ("Важно", Vec::new()),
        ("Желательно", Vec::new()),
    ];
    for item in findings {
        if item.status == "ignored" {
            continue;
        }
        match item.priority.as_str() {
            "blocker" => groups[0].1.push(item),
            "important" => groups[1].1.push(item),
            _ => groups[2].1.push(item),
        }
    }
    for (title, items) in groups {
        if items.is_empty() {
            continue;
        }
        html.push_str(&format!("<h2>{} ({})</h2>", html_escape(title), items.len()));
        for item in items {
            let badge_class = match item.priority.as_str() {
                "blocker" => "blocker",
                "important" => "important",
                _ => "nice",
            };
            let run_status = item
                .run_status
                .as_deref()
                .map(status_label)
                .filter(|label| !label.is_empty());
            let status_badge = run_status
                .map(|label| format!("<span class=\"badge\">{}</span>", html_escape(label)))
                .unwrap_or_default();
            let roles: Vec<String> = item.assignees.iter().map(|role| assignee_label(role)).collect();
            html.push_str("<div class=\"finding\">");
            html.push_str(&format!(
                "<div class=\"top\"><h3>{}</h3><div class=\"badges\"><span class=\"badge {badge_class}\">{}</span>{status_badge}</div></div>",
                html_escape(&item.title),
                html_escape(priority_label(&item.priority))
            ));
            html.push_str(&format!(
                "<div class=\"muted\">Кому: {}</div>",
                html_escape(&if roles.is_empty() { "—".to_string() } else { roles.join(", ") })
            ));
            html.push_str(&format!("<div class=\"field\"><div class=\"label\">Цель</div><div class=\"value\">{}</div></div>", html_escape(&item.target)));
            html.push_str(&format!("<div class=\"field\"><div class=\"label\">Что не так</div><div class=\"value\">{}</div></div>", html_escape(&item.description)));
            html.push_str(&format!(
                "<div class=\"field\"><div class=\"label\">Доказательство</div><pre>{}</pre></div>",
                html_escape(&compact_json(&item.evidence))
            ));
            html.push_str(&format!("<div class=\"field\"><div class=\"label\">Рекомендация</div><div class=\"value\">{}</div></div>", html_escape(&item.recommendation)));
            if item.confidence == "hypothesis" {
                html.push_str("<div class=\"muted\">Гипотеза: требует подтверждения владельцем.</div>");
            }
            html.push_str("</div>");
        }
    }
    let changes: Vec<&Finding> = findings
        .iter()
        .filter(|f| f.run_status.is_some())
        .collect();
    if !changes.is_empty() {
        html.push_str("<h2>Статусы находок</h2><ul>");
        for item in changes {
            html.push_str(&format!(
                "<li>{} — {}</li>",
                html_escape(&item.title),
                html_escape(status_label(item.run_status.as_deref().unwrap_or("")))
            ));
        }
        html.push_str("</ul>");
    }
    html.push_str("<h2>Методика</h2><p class=\"muted\">Аудит проведён снаружи сайта по публичным страницам: обнаружение URL по sitemap и внутренним ссылкам, проверка robots.txt и sitemap, технические и on-page проверки, замеры скорости, анализ контента и бизнес-смысла моделью. Использованы только бесплатные источники и инструменты приложения. Внешние входящие ссылки и данные закрытых разделов не проверялись. Если охват ограничен — это указано в разделе «Шапка/Охват».</p>");
    html.push_str("<p class=\"muted\">Сформировано SEO-S. PDF простой и читаемый; факты проверены инструментами, спорные выводы помечены как гипотезы.</p>");
    html.push_str("</body></html>");
    html
}

fn sanitize_filename(input: &str) -> String {
    input
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ch == '-' || ch == '.' { ch } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

pub fn generate_report(
    workarea: &Workarea,
    store: &Store,
    session_id: i64,
    audit_id: i64,
) -> Result<DocumentRow, AppError> {
    let session = store.get_session(session_id)?;
    let audit = store.get_audit(audit_id)?;
    let findings = store.list_findings(session_id, Some(audit_id), None)?;
    let coverage = audit.coverage.clone().unwrap_or(Value::Null);
    let html = render_report_html(&session, &audit, &coverage, &findings);
    let reports_dir = workarea.audit_dir(session_id, audit_id).join("reports");
    fs::create_dir_all(&reports_dir)?;
    let format_desc = time::format_description::parse("[year][month][day]-[hour][minute]")
        .unwrap_or_default();
    let stamp = time::OffsetDateTime::now_utc()
        .format(&format_desc)
        .unwrap_or_else(|_| "report".into());
    let domain = sanitize_filename(&session.domain);
    let pdf_path = reports_dir.join(format!("{domain}-seo-audit-{stamp}.pdf"));
    let pdf = browser::html_to_pdf(&html)?;
    fs::write(&pdf_path, &pdf)?;
    let title = format!("SEO-аудит {} от {}", session.domain, stamp);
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
    let session = store.get_session(session_id)?;
    let docs_dir = workarea.session_dir(session_id).join("documents");
    fs::create_dir_all(&docs_dir)?;
    let format_desc = time::format_description::parse("[year][month][day]-[hour][minute][second]")
        .unwrap_or_default();
    let stamp = time::OffsetDateTime::now_utc()
        .format(&format_desc)
        .unwrap_or_else(|_| "doc".into());
    let safe_title = sanitize_filename(title);
    let format = if format.eq_ignore_ascii_case("md") || format.eq_ignore_ascii_case("markdown") {
        "md"
    } else if format.eq_ignore_ascii_case("csv") {
        "csv"
    } else {
        "pdf"
    };
    let path = docs_dir.join(format!("{}-{}.{format}", if safe_title.is_empty() { "document" } else { &safe_title }, stamp));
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
        let html = render_report_html(&session, &audit, &audit.coverage.clone().unwrap(), &[finding]);
        assert!(html.contains("SEO-аудит: example.com"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(html.contains("Копирайтер, Программист"));
        assert!(html.contains("Краткая выжимка"));
    }

    #[test]
    fn filename_sanitizer_keeps_ascii() {
        assert_eq!(sanitize_filename("example.com"), "example.com");
        assert_eq!(sanitize_filename("example-сайт"), "example");
    }
}
