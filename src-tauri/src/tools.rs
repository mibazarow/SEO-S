use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use reqwest::Url;
use serde_json::{json, Value};
use tauri::AppHandle;

use crate::analyzer::{analyze_html, check_sitemaps, fetch_robots, hash_short};
use crate::audit::{compare_audits, run_audit_scoped, AuditSummary, FullScanOptions};
use crate::browser;
use crate::error::AppError;
use crate::lighthouse;
use crate::mcp::{self, McpManager};
use crate::net::{fetch_html, fetch_url, UaProfile};
use crate::report;
use crate::skills;
use crate::store::{NewFinding, Store};
use crate::urls::{count_templates, normalize_site_input, normalize_url, same_site, sample_urls};
use crate::workspace::Workarea;

#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
}

#[derive(Debug, Clone)]
pub struct ToolOutcome {
    pub data: Value,
    pub text: String,
    pub open_tools: Vec<String>,
    pub stop_turn: bool,
    pub attachments: Vec<i64>,
}

impl ToolOutcome {
    pub fn ok(data: Value) -> Self {
        let text = serde_json::to_string_pretty(&data).unwrap_or_else(|_| "{}".into());
        Self {
            data,
            text: text.chars().take(20_000).collect(),
            open_tools: Vec::new(),
            stop_turn: false,
            attachments: Vec::new(),
        }
    }

    pub fn text(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            data: json!({ "text": text.chars().take(4000).collect::<String>() }),
            text: text.chars().take(20_000).collect(),
            open_tools: Vec::new(),
            stop_turn: false,
            attachments: Vec::new(),
        }
    }
}

pub struct ToolCallContext {
    pub workarea: Workarea,
    pub store: Arc<Store>,
    pub mcp: Arc<McpManager>,
    pub audits: Arc<Mutex<HashMap<i64, Arc<AtomicBool>>>>,
    pub app: Option<AppHandle>,
    pub session_id: i64,
    pub cancel: Arc<AtomicBool>,
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

fn string_prop(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn tool_specs() -> &'static [ToolSpec] {
    static TOOL_SPECS: OnceLock<Vec<ToolSpec>> = OnceLock::new();
    TOOL_SPECS.get_or_init(build_tool_specs)
}

fn build_tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "tool_search",
            description: "Найти инструменты по каталогу (имя/описание) и открыть их схемы для следующих шагов.",
            schema: schema(json!({
                "query": string_prop("Что нужно сделать или имя инструмента"),
                "limit": { "type": "integer", "minimum": 1, "maximum": 30 }
            }), &["query"]),
        },
        ToolSpec {
            name: "tool_describe",
            description: "Получить JSON-схему и описание инструмента по имени и открыть его.",
            schema: schema(json!({ "name": string_prop("Имя инструмента") }), &["name"]),
        },
        ToolSpec {
            name: "web_fetch",
            description: "Загрузить URL обычным HTTP-запросом (с лестницей User-Agent) и вернуть статус, заголовки и текст.",
            schema: schema(json!({
                "url": string_prop("Адрес страницы"),
                "profile": { "type": "string", "enum": ["auto", "self", "browser"], "description": "Профиль User-Agent" },
                "max_chars": { "type": "integer", "minimum": 500, "maximum": 40000 }
            }), &["url"]),
        },
        ToolSpec {
            name: "web_fetch_many",
            description: "Загрузить несколько URL (не более 20) и вернуть краткую сводку по каждому.",
            schema: schema(json!({
                "urls": { "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": 20 }
            }), &["urls"]),
        },
        ToolSpec {
            name: "page_inspect",
            description: "Разобрать HTML страницы: title, description, H1, canonical, структурированная разметка (JSON-LD, Microdata, RDFa), ссылки, картинки, контент.",
            schema: schema(json!({
                "url": string_prop("Адрес страницы"),
                "render": { "type": "boolean", "description": "Рендерить JS через Chromium" }
            }), &["url"]),
        },
        ToolSpec {
            name: "extern_check",
            description: "Внешняя проверка URL: доступность, HTTPS, заголовки, редиректы, время ответа.",
            schema: schema(json!({ "url": string_prop("Адрес сайта или страницы") }), &["url"]),
        },
        ToolSpec {
            name: "robots_check",
            description: "Проверить robots.txt сайта: доступность, директивы, sitemap, блокировку AI-краулеров.",
            schema: schema(json!({ "url": string_prop("Ссылка на сайт") }), &["url"]),
        },
        ToolSpec {
            name: "sitemap_check",
            description: "Проверить sitemap.xml (включая вложенные индексы): валидность XML, URL, проблемы.",
            schema: schema(json!({ "url": string_prop("Ссылка на сайт") }), &["url"]),
        },
        ToolSpec {
            name: "site_discover",
            description: "Обнаружить URL сайта по sitemap и ссылкам, сгруппировать по шаблонам и выбрать выборку.",
            schema: schema(json!({
                "url": string_prop("Ссылка на сайт"),
                "per_template": { "type": "integer", "minimum": 1, "maximum": 10 }
            }), &["url"]),
        },
        ToolSpec {
            name: "site_crawl",
            description: "Небольшой обход сайта (до N страниц) с разбором фактов и ссылок.",
            schema: schema(json!({
                "url": string_prop("Ссылка на сайт"),
                "max_pages": { "type": "integer", "minimum": 1, "maximum": 100 }
            }), &["url"]),
        },
        ToolSpec {
            name: "audit_start",
            description: "Запустить полный SEO-аудит текущей сессии (или по указанному URL): обход, проверки, находки, PDF.",
            schema: schema(json!({
                "url": string_prop("Необязательно: ссылка на сайт, если сессия ещё без URL")
            }), &[]),
        },
        ToolSpec {
            name: "audit_status",
            description: "Статус и сводка последнего аудита сессии.",
            schema: schema(json!({}), &[]),
        },
        ToolSpec {
            name: "audit_cancel",
            description: "Отменить текущий запущенный аудит.",
            schema: schema(json!({ "audit_id": { "type": "integer" } }), &[]),
        },
        ToolSpec {
            name: "audit_runs",
            description: "Список прогонов аудита сессии.",
            schema: schema(json!({}), &[]),
        },
        ToolSpec {
            name: "audit_compare",
            description: "Сравнить два прогона аудита: новые, исправленные, оставшиеся, регресс.",
            schema: schema(json!({
                "from_audit": { "type": "integer" },
                "to_audit": { "type": "integer" }
            }), &["from_audit", "to_audit"]),
        },
        ToolSpec {
            name: "audit_analyze_template",
            description: "Получить собранные факты и видимый текст страниц выбранного шаблона для анализа моделью.",
            schema: schema(json!({
                "template": string_prop("Шаблон URL, например /product/:id"),
                "limit": { "type": "integer", "minimum": 1, "maximum": 20 }
            }), &["template"]),
        },
        ToolSpec {
            name: "audit_recheck_issues",
            description: "Показать открытые находки для проверки и список URL/шаблонов, которые нужно переобойти.",
            schema: schema(json!({}), &[]),
        },
        ToolSpec {
            name: "audit_full_scan",
            description: "Запустить полный обход сайта или раздела: проверяет все найденные URL в области (до max_pages), а не выборку по шаблонам.",
            schema: schema(json!({
                "url": string_prop("Необязательно: ссылка на сайт"),
                "scope": string_prop("Необязательно: раздел или URL, например /catalog; пусто — весь сайт"),
                "max_pages": { "type": "integer", "minimum": 1, "maximum": 2000 }
            }), &[]),
        },
        ToolSpec {
            name: "speed_measure",
            description: "Замерить скорость страницы через Chromium: TTFB, first paint, FCP, LCP, CLS, TBT, DOMContentLoaded, load, ресурсы, DOM (лабораторные метрики).",
            schema: schema(json!({ "url": string_prop("Адрес страницы") }), &["url"]),
        },
        ToolSpec {
            name: "lighthouse_audit",
            description: "Запустить Lighthouse локально через встроенный Chromium, без серверов Google: оценки Performance/Accessibility/Best Practices/SEO, LCP/CLS/TBT, возможности ускорения и провалы SEO.",
            schema: schema(json!({
                "url": string_prop("Адрес страницы"),
                "strategy": { "type": "string", "enum": ["mobile", "desktop"], "description": "Режим: mobile (по умолчанию) или desktop" }
            }), &["url"]),
        },
        ToolSpec {
            name: "issue_create",
            description: "Создать находку в трекере сессии с доказательством, приоритетом и метками кому.",
            schema: schema(json!({
                "title": string_prop("Краткая суть"),
                "description": string_prop("Что не так и почему важно"),
                "target": string_prop("URL, шаблон или сайт"),
                "recommendation": string_prop("Что конкретно сделать"),
                "priority": { "type": "string", "enum": ["blocker", "important", "nice_to_have"] },
                "assignees": { "type": "array", "items": { "type": "string", "enum": ["programmer", "copywriter", "content_manager", "marketer", "owner"] } },
                "category": { "type": "string", "description": "Тип работы для структуры отчёта: technical, seo_programmer, content, design/ux" },
                "check_id": { "type": "string" },
                "evidence": { "type": ["object", "string"] },
                "confidence": { "type": "string", "enum": ["confirmed", "hypothesis"] }
            }), &["title", "description", "target", "recommendation", "priority", "assignees", "category", "evidence"]),
        },
        ToolSpec {
            name: "issue_update",
            description: "Обновить поля находки.",
            schema: schema(json!({
                "id": { "type": "integer" },
                "title": { "type": "string" },
                "description": { "type": "string" },
                "target": { "type": "string" },
                "recommendation": { "type": "string" },
                "priority": { "type": "string", "enum": ["blocker", "important", "nice_to_have"] },
                "assignees": { "type": "array", "items": { "type": "string" } },
                "category": { "type": "string", "description": "Тип работы для структуры отчёта: technical, seo_programmer, content, design/ux" },
                "evidence": { "type": ["object", "string"] },
                "confidence": { "type": "string", "enum": ["confirmed", "hypothesis"] },
                "status": { "type": "string", "enum": ["open", "fixed", "ignored"] }
            }), &["id"]),
        },
        ToolSpec {
            name: "issue_list",
            description: "Список находок сессии (по умолчанию за последний аудит).",
            schema: schema(json!({
                "status": { "type": "string", "enum": ["open", "fixed", "ignored"] },
                "audit_id": { "type": "integer" }
            }), &[]),
        },
        ToolSpec {
            name: "issue_mark",
            description: "Отметить находку: open / fixed / ignored.",
            schema: schema(json!({
                "id": { "type": "integer" },
                "status": { "type": "string", "enum": ["open", "fixed", "ignored"] }
            }), &["id", "status"]),
        },
        ToolSpec {
            name: "issue_ignore",
            description: "Исключить находку как ложное срабатывание.",
            schema: schema(json!({ "id": { "type": "integer" } }), &["id"]),
        },
        ToolSpec {
            name: "report_generate",
            description: "Сформировать общий PDF-отчёт по последнему (или указанному) аудиту.",
            schema: schema(json!({ "audit_id": { "type": "integer" } }), &[]),
        },
        ToolSpec {
            name: "report_save_as",
            description: "Сохранить копию документа в папку (по умолчанию — Рабочий стол).",
            schema: schema(json!({
                "document_id": { "type": "integer" },
                "target_dir": { "type": "string", "description": "Папка назначения или полный путь файла" }
            }), &["document_id"]),
        },
        ToolSpec {
            name: "document_create",
            description: "Создать дополнительный документ (PDF, Markdown или CSV) по запросу. Документ автоматически прикрепляется к финальному ответу в чате.",
            schema: schema(json!({
                "title": string_prop("Название документа"),
                "content": string_prop("Содержимое"),
                "format": { "type": "string", "enum": ["pdf", "md", "csv"] }
            }), &["title", "content"]),
        },
        ToolSpec {
            name: "document_list",
            description: "Список документов сессии (отчёты, дополнительные документы и загруженные пользователем файлы) с их ID и названиями.",
            schema: schema(json!({}), &[]),
        },
        ToolSpec {
            name: "document_read",
            description: "Прочитать извлечённый текст документа или вложения по его ID (с постраничным смещением).",
            schema: schema(json!({
                "document_id": { "type": "integer" },
                "offset": { "type": "integer", "minimum": 0 },
                "limit": { "type": "integer", "minimum": 500, "maximum": 40000 }
            }), &["document_id"]),
        },
        ToolSpec {
            name: "document_send",
            description: "Отправить документ в чат или прислать его повторно. Документ появится вложением к финальному ответу.",
            schema: schema(json!({
                "document_id": { "type": "integer" }
            }), &["document_id"]),
        },
        ToolSpec {
            name: "memory_save",
            description: "Сохранить факт/гипотезу/профиль сайта в память сессии.",
            schema: schema(json!({
                "kind": { "type": "string", "enum": ["fact", "hypothesis", "profile"] },
                "title": { "type": "string" },
                "content": { "type": "string" },
                "source": { "type": "string" }
            }), &["content"]),
        },
        ToolSpec {
            name: "memory_search",
            description: "Поиск по памяти сессии.",
            schema: schema(json!({
                "query": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 30 }
            }), &["query"]),
        },
        ToolSpec {
            name: "skill_search",
            description: "Поиск по каталогу встроенных и пользовательских SEO-скиллов.",
            schema: schema(json!({
                "query": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 20 }
            }), &["query"]),
        },
        ToolSpec {
            name: "use_skill",
            description: "Подключить скилл и получить его полный текст SKILL.md и список справочников.",
            schema: schema(json!({ "name": { "type": "string" } }), &["name"]),
        },
        ToolSpec {
            name: "skill_read",
            description: "Прочитать файл-справочник внутри папки скилла.",
            schema: schema(json!({
                "name": { "type": "string" },
                "file": { "type": "string" }
            }), &["name", "file"]),
        },
        ToolSpec {
            name: "skill_save",
            description: "Сохранить пользовательский скилл SKILL.md в рабочую область.",
            schema: schema(json!({
                "name": { "type": "string" },
                "content": { "type": "string" }
            }), &["name", "content"]),
        },
        ToolSpec {
            name: "browser_open",
            description: "Открыть страницу в Chromium и получить DOM/текст (в том числе после JS-рендера).",
            schema: schema(json!({
                "url": string_prop("Адрес страницы"),
                "selector": string_prop("Необязательный CSS-селектор"),
                "html": { "type": "boolean" }
            }), &["url"]),
        },
        ToolSpec {
            name: "browser_screenshot",
            description: "Сделать скриншот страницы через Chromium.",
            schema: schema(json!({
                "url": string_prop("Адрес страницы"),
                "full_page": { "type": "boolean" }
            }), &["url"]),
        },
        ToolSpec {
            name: "browser_metrics",
            description: "Замеры производительности страницы через Chromium.",
            schema: schema(json!({ "url": string_prop("Адрес страницы") }), &["url"]),
        },
        ToolSpec {
            name: "mcp_list",
            description: "Список MCP-серверов и инструментов встроенного Scrapling и пользовательских MCP.",
            schema: schema(json!({}), &[]),
        },
        ToolSpec {
            name: "mcp_describe",
            description: "Описание и схема инструмента MCP.",
            schema: schema(json!({
                "server": { "type": "string", "enum": ["scrapling"] },
                "tool": { "type": "string" }
            }), &["tool"]),
        },
        ToolSpec {
            name: "mcp_call",
            description: "Вызвать инструмент встроенного Scrapling MCP (make_request, browser_fetch_once, browser_open, browser_fetch и т.д.) или пользовательского MCP по HTTP.",
            schema: schema(json!({
                "server": { "type": "string" },
                "tool": { "type": "string" },
                "arguments": { "type": "object" }
            }), &["tool"]),
        },
        ToolSpec {
            name: "artifact_read",
            description: "Прочитать сохранённый артефакт (HTML, JSON, скриншот-описание) по ID.",
            schema: schema(json!({
                "id": { "type": "integer" },
                "offset": { "type": "integer", "minimum": 0 },
                "limit": { "type": "integer", "minimum": 100, "maximum": 40000 }
            }), &["id"]),
        },
        ToolSpec {
            name: "artifact_search",
            description: "Найти артефакты сессии по типу/пути.",
            schema: schema(json!({
                "query": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 30 }
            }), &["query"]),
        },
        ToolSpec {
            name: "question",
            description: "Задать пользователю один короткий уточняющий вопрос, не останавливая обход.",
            schema: schema(json!({
                "question": string_prop("Текст вопроса"),
                "options": { "type": "array", "items": { "type": "string" } }
            }), &["question"]),
        },
        ToolSpec {
            name: "todo_write",
            description: "Сохранить/обновить мысленный чек-лист задачи (для себя и пользователя).",
            schema: schema(json!({
                "items": { "type": "array", "items": { "type": "string" } }
            }), &["items"]),
        },
    ]
}

pub const CORE_TOOLS: &[&str] = &[
    "tool_search",
    "tool_describe",
    "web_fetch",
    "page_inspect",
    "robots_check",
    "sitemap_check",
    "audit_start",
    "audit_status",
    "audit_cancel",
    "audit_runs",
    "audit_compare",
    "audit_analyze_template",
    "audit_recheck_issues",
    "speed_measure",
    "lighthouse_audit",
    "issue_create",
    "issue_update",
    "issue_list",
    "issue_mark",
    "issue_ignore",
    "report_generate",
    "document_create",
    "document_list",
    "document_read",
    "document_send",
    "memory_save",
    "memory_search",
    "skill_search",
    "use_skill",
    "skill_read",
    "skill_save",
    "browser_open",
    "browser_screenshot",
    "browser_metrics",
    "mcp_list",
    "mcp_describe",
    "mcp_call",
    "artifact_read",
    "artifact_search",
    "question",
    "todo_write",
];

pub fn find_spec(name: &str) -> Option<ToolSpec> {
    tool_specs().iter().find(|spec| spec.name == name).cloned()
}

pub fn tool_schemas_for(open: &BTreeSet<String>) -> Vec<(String, String, Value)> {
    tool_specs()
        .iter()
        .filter(|spec| open.contains(spec.name))
        .map(|spec| {
            (
                spec.name.to_string(),
                spec.description.to_string(),
                spec.schema.clone(),
            )
        })
        .collect()
}

pub fn search_catalog(query: &str, limit: usize) -> Vec<ToolSpec> {
    let query = query.trim().to_lowercase();
    let mut items: Vec<ToolSpec> = tool_specs()
        .iter()
        .filter(|spec| {
            spec.name.to_lowercase().contains(&query)
                || spec.description.to_lowercase().contains(&query)
        })
        .cloned()
        .collect();
    items.truncate(limit);
    items
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn require_str(args: &Value, key: &str) -> Result<String, AppError> {
    str_arg(args, key)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| AppError::Tool(format!("не указан обязательный аргумент {key}")))
}

fn int_arg(args: &Value, key: &str) -> Option<i64> {
    args.get(key).and_then(Value::as_i64)
}

fn parse_base(url: &str) -> Result<(Url, String), AppError> {
    normalize_site_input(url)
}

async fn blocking<F, T>(f: F) -> Result<T, AppError>
where
    F: FnOnce() -> Result<T, AppError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| AppError::Tool(format!("фоновая операция прервана: {e}")))?
}

async fn ensure_audit_running(
    ctx: &ToolCallContext,
    url_override: Option<String>,
    full_scan: Option<FullScanOptions>,
) -> Result<AuditSummary, AppError> {
    let mut session = ctx.store.get_session(ctx.session_id)?;
    if let Some(url) = url_override {
        let (normalized, domain) = parse_base(&url)?;
        let clean = normalized.to_string();
        if session.start_url.trim().is_empty() || session.start_url != clean {
            ctx.store.update_session_start_url(ctx.session_id, &clean)?;
            if session.title == session.domain {
                let _ = ctx.store.rename_session(ctx.session_id, &domain);
            }
            session.start_url = clean;
        }
    }
    if session.start_url.trim().is_empty() {
        return Err(AppError::Tool("в сессии не указан URL сайта".into()));
    }
    let audit = ctx.store.create_audit(ctx.session_id)?;
    let token = Arc::new(AtomicBool::new(false));
    ctx.audits.lock().unwrap().insert(audit.id, token.clone());
    let result = run_audit_scoped(
        ctx.workarea.clone(),
        ctx.store.clone(),
        ctx.mcp.clone(),
        ctx.app.clone(),
        ctx.session_id,
        audit.id,
        token,
        full_scan,
    )
    .await;
    ctx.audits.lock().unwrap().remove(&audit.id);
    result
}

async fn execute_inner(
    ctx: &ToolCallContext,
    name: &str,
    args: Value,
) -> Result<ToolOutcome, AppError> {
    if ctx.cancel.load(Ordering::SeqCst) {
        return Err(AppError::Cancelled);
    }
    match name {
        "tool_search" => {
            let query = require_str(&args, "query")?;
            let limit = int_arg(&args, "limit").unwrap_or(10).clamp(1, 30) as usize;
            let found = search_catalog(&query, limit);
            let opened: Vec<String> = found.iter().map(|spec| spec.name.to_string()).collect();
            let data = json!({
                "tools": found.iter().map(|spec| json!({"name": spec.name, "description": spec.description})).collect::<Vec<_>>(),
                "opened": opened
            });
            let mut outcome = ToolOutcome::ok(data);
            outcome.open_tools = opened;
            Ok(outcome)
        }
        "tool_describe" => {
            let name = require_str(&args, "name")?;
            let spec = find_spec(&name)
                .ok_or_else(|| AppError::Tool(format!("инструмент {name} не найден")))?;
            let data =
                json!({"name": spec.name, "description": spec.description, "schema": spec.schema});
            let mut outcome = ToolOutcome::ok(data);
            outcome.open_tools = vec![spec.name.to_string()];
            Ok(outcome)
        }
        "web_fetch" => {
            let url = require_str(&args, "url")?;
            let profile = str_arg(&args, "profile").unwrap_or("auto");
            let max_chars = int_arg(&args, "max_chars")
                .unwrap_or(8000)
                .clamp(500, 40_000) as usize;
            let result = match profile {
                "self" => fetch_url(&url, UaProfile::SelfUa, 25, 5 * 1024 * 1024).await?,
                "browser" => fetch_url(&url, UaProfile::Browser, 25, 5 * 1024 * 1024).await?,
                _ => fetch_html(&url, 25, 5 * 1024 * 1024).await?.0,
            };
            let text = result.text_lossy();
            let data = json!({
                "url": url,
                "status": result.status,
                "initial_status": result.initial_status,
                "final_url": result.final_url,
                "redirects": result.redirects,
                "elapsed_ms": result.elapsed_ms,
                "headers": result.headers.iter().take(25).collect::<Vec<_>>(),
                "truncated": result.truncated,
                "text": text.chars().take(max_chars).collect::<String>()
            });
            Ok(ToolOutcome::ok(data))
        }
        "web_fetch_many" => {
            let urls: Vec<String> = args
                .get("urls")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if urls.is_empty() {
                return Err(AppError::Tool("список urls пуст".into()));
            }
            let mut results = Vec::new();
            for url in urls.into_iter().take(20) {
                match fetch_html(&url, 20, 2 * 1024 * 1024).await {
                    Ok((result, _)) => results.push(json!({
                        "url": url,
                        "status": result.status,
                        "final_url": result.final_url,
                        "elapsed_ms": result.elapsed_ms,
                        "text": result.text_lossy().chars().take(1200).collect::<String>()
                    })),
                    Err(error) => results.push(json!({"url": url, "error": error.to_string()})),
                }
            }
            Ok(ToolOutcome::ok(json!({"results": results})))
        }
        "page_inspect" => {
            let url = require_str(&args, "url")?;
            let render = args.get("render").and_then(Value::as_bool).unwrap_or(false);
            let (base, _) = parse_base(&url)?;
            let mut facts = if render && browser::browser_available() {
                let u = url.clone();
                let page = blocking(move || browser::fetch_page(&u, None, true)).await?;
                analyze_html(
                    &base,
                    &url,
                    &page.url,
                    page.status.max(200),
                    page.html.as_deref().unwrap_or(""),
                    0,
                    true,
                )
            } else {
                let (result, _) = fetch_html(&url, 25, 5 * 1024 * 1024).await?;
                let mut facts = crate::audit::analyze_fetch_result(&base, &url, &result, false);
                let x_robots: Vec<String> = result
                    .headers
                    .iter()
                    .filter(|(key, _)| key.eq_ignore_ascii_case("x-robots-tag"))
                    .map(|(_, value)| value.to_lowercase())
                    .collect();
                if !x_robots.is_empty() {
                    facts.x_robots_tag = Some(x_robots.join(" "));
                }
                facts
            };
            facts.internal_links.truncate(40);
            facts.external_links.truncate(20);
            facts.text_sample = facts.text_sample.chars().take(800).collect();
            Ok(ToolOutcome::ok(serde_json::to_value(&facts)?))
        }
        "extern_check" => {
            let url = require_str(&args, "url")?;
            let parsed = crate::net::validate_url(&url)?;
            let host = parsed.host_str().unwrap_or("").to_string();
            let result = fetch_html(&url, 20, 2 * 1024 * 1024).await;
            match result {
                Ok((result, _profile)) => {
                    let mut headers = Vec::new();
                    for (key, value) in &result.headers {
                        let lower = key.to_lowercase();
                        if matches!(
                            lower.as_str(),
                            "server"
                                | "content-type"
                                | "cache-control"
                                | "content-encoding"
                                | "strict-transport-security"
                                | "x-robots-tag"
                                | "location"
                                | "vary"
                                | "content-security-policy"
                        ) {
                            headers.push(json!({"name": key, "value": value}));
                        }
                    }
                    Ok(ToolOutcome::ok(json!({
                        "url": url,
                        "host": host,
                        "status": result.status,
                        "initial_status": result.initial_status,
                        "final_url": result.final_url,
                        "redirects": result.redirects,
                        "elapsed_ms": result.elapsed_ms,
                        "https": result.final_url.starts_with("https://"),
                        "headers": headers
                    })))
                }
                Err(error) => Ok(ToolOutcome::ok(
                    json!({"url": url, "host": host, "error": error.to_string()}),
                )),
            }
        }
        "robots_check" => {
            let url = require_str(&args, "url")?;
            let (base, _) = parse_base(&url)?;
            let report = fetch_robots(&base).await;
            Ok(ToolOutcome::ok(serde_json::to_value(&report)?))
        }
        "sitemap_check" => {
            let url = require_str(&args, "url")?;
            let (base, _) = parse_base(&url)?;
            let robots = fetch_robots(&base).await;
            let report = check_sitemaps(&base, &robots).await;
            let mut value = serde_json::to_value(&report)?;
            if let Some(object) = value.as_object_mut() {
                object.insert("urls_count".into(), json!(report.urls.len()));
                object.insert(
                    "urls_sample".into(),
                    json!(report.urls.iter().take(50).collect::<Vec<_>>()),
                );
                object.insert("urls".into(), json!([]));
            }
            Ok(ToolOutcome::ok(value))
        }
        "site_discover" => {
            let url = require_str(&args, "url")?;
            let (base, domain) = parse_base(&url)?;
            let site_root = base.join("/").unwrap_or_else(|_| base.clone());
            let robots = fetch_robots(&site_root).await;
            let sitemap = check_sitemaps(&site_root, &robots).await;
            let mut urls: BTreeMap<String, Url> = BTreeMap::new();
            for raw in &sitemap.urls {
                if let Ok(parsed) = Url::parse(raw) {
                    if same_site(&site_root, &parsed) {
                        if let Some(norm) = normalize_url(&site_root, parsed.as_str()) {
                            urls.insert(norm.to_string(), norm);
                        }
                    }
                }
            }
            if let Ok((result, _)) = fetch_html(site_root.as_str(), 20, 3 * 1024 * 1024).await {
                let facts = analyze_html(
                    &site_root,
                    site_root.as_str(),
                    &result.final_url,
                    result.status,
                    &result.text_lossy(),
                    result.elapsed_ms,
                    false,
                );
                for link in facts.internal_links {
                    if let Ok(parsed) = Url::parse(&link) {
                        if same_site(&site_root, &parsed) {
                            urls.entry(parsed.to_string()).or_insert(parsed);
                        }
                    }
                }
            }
            if urls.len() < 60 {
                let mut queue: Vec<Url> = urls.values().cloned().collect();
                let mut fetched = 0usize;
                let mut index = 0usize;
                while index < queue.len() && fetched < 8 && urls.len() < 300 {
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
                    let facts = crate::audit::analyze_fetch_result(
                        &site_root,
                        url.as_str(),
                        &result,
                        false,
                    );
                    for link in facts.internal_links {
                        if let Ok(parsed) = Url::parse(&link) {
                            if same_site(&site_root, &parsed) {
                                let key = parsed.to_string();
                                if let std::collections::btree_map::Entry::Vacant(entry) =
                                    urls.entry(key)
                                {
                                    if queue.len() < 300 {
                                        queue.push(parsed.clone());
                                    }
                                    entry.insert(parsed);
                                }
                            }
                        }
                    }
                }
            }
            let list: Vec<Url> = urls.values().cloned().collect();
            let templates = count_templates(&list);
            let per_template = int_arg(&args, "per_template").unwrap_or(3).clamp(1, 10) as usize;
            let sample = sample_urls(&list, per_template, 60);
            Ok(ToolOutcome::ok(json!({
                "domain": domain,
                "found_urls": list.len(),
                "templates": templates,
                "sample": sample.iter().map(|u| u.to_string()).collect::<Vec<_>>(),
                "robots_sitemaps": robots.sitemaps,
                "sitemap_issues": sitemap.issues
            })))
        }
        "site_crawl" => {
            let url = require_str(&args, "url")?;
            let (base, _) = parse_base(&url)?;
            let site_root = base.join("/").unwrap_or_else(|_| base.clone());
            let max_pages = int_arg(&args, "max_pages").unwrap_or(12).clamp(1, 100) as usize;
            let mut queue = vec![site_root.clone()];
            let mut seen = BTreeSet::new();
            let mut pages = Vec::new();
            while let Some(next) = queue.first().cloned() {
                queue.remove(0);
                if pages.len() >= max_pages || !seen.insert(next.to_string()) {
                    continue;
                }
                let Ok((result, _)) = fetch_html(next.as_str(), 20, 2 * 1024 * 1024).await else {
                    continue;
                };
                let facts = analyze_html(
                    &site_root,
                    next.as_str(),
                    &result.final_url,
                    result.status,
                    &result.text_lossy(),
                    result.elapsed_ms,
                    false,
                );
                for link in &facts.internal_links {
                    if let Ok(parsed) = Url::parse(link) {
                        if same_site(&site_root, &parsed)
                            && !seen.contains(parsed.as_str())
                            && queue.len() < max_pages * 3
                        {
                            queue.push(parsed);
                        }
                    }
                }
                pages.push(json!({
                    "url": facts.url,
                    "template": facts.template,
                    "status": facts.status,
                    "title": facts.title,
                    "word_count": facts.word_count,
                    "h1_count": facts.h1_count
                }));
            }
            Ok(ToolOutcome::ok(
                json!({"pages_checked": pages.len(), "pages": pages}),
            ))
        }
        "audit_start" | "audit_full_scan" => {
            let url = str_arg(&args, "url").map(str::to_string);
            let full_scan = if name == "audit_full_scan" {
                Some(FullScanOptions {
                    scope: str_arg(&args, "scope").map(str::to_string),
                    max_pages: int_arg(&args, "max_pages").unwrap_or(500).clamp(1, 2000) as usize,
                })
            } else {
                None
            };
            let summary = ensure_audit_running(ctx, url, full_scan).await?;
            let mut data = serde_json::to_value(&summary)?;
            let mut findings = ctx.store.findings_for_run(summary.audit_id)?;
            findings.sort_by_key(|finding| match finding.priority.as_str() {
                "blocker" => 0,
                "important" => 1,
                _ => 2,
            });
            if let Some(object) = data.as_object_mut() {
                object.insert(
                    "top_findings".into(),
                    json!(findings
                        .iter()
                        .take(10)
                        .map(|finding| json!({
                            "id": finding.id,
                            "title": finding.title,
                            "priority": finding.priority,
                            "assignees": finding.assignees,
                            "target": finding.target
                        }))
                        .collect::<Vec<_>>()),
                );
            }
            let mut outcome = ToolOutcome::ok(data);
            if let Some(document_id) = summary.document_id {
                outcome.attachments.push(document_id);
            }
            Ok(outcome)
        }
        "audit_status" => {
            let Some(audit) = ctx.store.latest_audit(ctx.session_id)? else {
                return Ok(ToolOutcome::ok(
                    json!({"audit": null, "message": "В сессии ещё не было аудита"}),
                ));
            };
            Ok(ToolOutcome::ok(serde_json::to_value(&audit)?))
        }
        "audit_cancel" => {
            let guard = ctx.audits.lock().unwrap();
            let target_id = int_arg(&args, "audit_id");
            let mut cancelled_any = false;
            for (id, token) in guard.iter() {
                if target_id.map(|target| target == *id).unwrap_or(true) {
                    token.store(true, Ordering::SeqCst);
                    cancelled_any = true;
                }
            }
            drop(guard);
            if !cancelled_any {
                ctx.cancel.store(true, Ordering::SeqCst);
            }
            Ok(ToolOutcome::ok(json!({"cancelled": true})))
        }
        "audit_runs" => {
            let audits = ctx.store.list_audits(ctx.session_id)?;
            Ok(ToolOutcome::ok(serde_json::to_value(&audits)?))
        }
        "audit_compare" => {
            let from = int_arg(&args, "from_audit")
                .ok_or_else(|| AppError::Tool("нужен from_audit".into()))?;
            let to = int_arg(&args, "to_audit")
                .ok_or_else(|| AppError::Tool("нужен to_audit".into()))?;
            let diff = compare_audits(&ctx.store, ctx.session_id, from, to)?;
            Ok(ToolOutcome::ok(diff))
        }
        "audit_analyze_template" => {
            let template = require_str(&args, "template")?;
            let limit = int_arg(&args, "limit").unwrap_or(5).clamp(1, 20) as usize;
            let audit_id = match ctx.store.latest_audit(ctx.session_id)? {
                Some(audit) => audit.id,
                None => return Err(AppError::Tool("аудита ещё нет".into())),
            };
            let pages = ctx.store.list_audit_pages(audit_id)?;
            let selected: Vec<_> = pages
                .into_iter()
                .filter(|page| page.template == template)
                .take(limit)
                .collect();
            let text_limit = (12_000 / selected.len().max(1)).clamp(1500, 4000);
            let pages_json: Vec<Value> = selected
                .iter()
                .map(|page| {
                    let facts = &page.facts;
                    let text = facts
                        .get("text_sample")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    json!({
                        "url": page.url,
                        "status": page.status_code,
                        "rendered": page.rendered,
                        "title": facts.get("title"),
                        "meta_description": facts.get("meta_description"),
                        "meta_robots": facts.get("meta_robots"),
                        "x_robots_tag": facts.get("x_robots_tag"),
                        "canonical": facts.get("canonical"),
                        "lang": facts.get("lang"),
                        "viewport": facts.get("viewport"),
                        "h1": facts.get("h1"),
                        "h2_count": facts.get("h2_count"),
                        "word_count": facts.get("word_count"),
                        "images_total": facts.get("images_total"),
                        "images_no_alt": facts.get("images_no_alt"),
                        "has_og": facts.get("has_og"),
                        "has_twitter": facts.get("has_twitter"),
                        "title_count": facts.get("title_count"),
                        "description_count": facts.get("description_count"),
                        "canonical_count": facts.get("canonical_count"),
                        "heading_order_issues": facts.get("heading_order_issues"),
                        "empty_headings": facts.get("empty_headings"),
                        "images_without_dimensions": facts.get("images_without_dimensions"),
                        "images_legacy_format": facts.get("images_legacy_format"),
                        "mixed_content": facts.get("mixed_content"),
                        "internal_nofollow": facts.get("internal_nofollow"),
                        "empty_anchors": facts.get("empty_anchors"),
                        "redirects": facts.get("redirects"),
                        "initial_status": facts.get("initial_status"),
                        "jsonld_count": facts.get("jsonld_count"),
                        "jsonld_invalid": facts.get("jsonld_invalid"),
                        "jsonld_types": facts.get("jsonld_types"),
                        "jsonld_issues": facts.get("jsonld_issues"),
                        "microdata_count": facts.get("microdata_count"),
                        "microdata_types": facts.get("microdata_types"),
                        "microdata_issues": facts.get("microdata_issues"),
                        "rdfa_count": facts.get("rdfa_count"),
                        "rdfa_types": facts.get("rdfa_types"),
                        "rdfa_issues": facts.get("rdfa_issues"),
                        "structured_data_types": facts.get("structured_data_types"),
                        "structured_data_formats": facts.get("structured_data_formats"),
                        "hreflang": facts.get("hreflang"),
                        "elapsed_ms": facts.get("elapsed_ms"),
                        "js_heavy": facts.get("js_heavy"),
                        "text": text.chars().take(text_limit).collect::<String>(),
                        "text_truncated": text.chars().count() > text_limit,
                        "internal_links_count": facts
                            .get("internal_links")
                            .and_then(Value::as_array)
                            .map(Vec::len)
                            .unwrap_or(0),
                        "internal_links_sample": facts
                            .get("internal_links")
                            .and_then(Value::as_array)
                            .map(|items| items.iter().take(15).cloned().collect::<Vec<_>>()),
                        "external_links_sample": facts
                            .get("external_links")
                            .and_then(Value::as_array)
                            .map(|items| items.iter().take(10).cloned().collect::<Vec<_>>())
                    })
                })
                .collect();
            Ok(ToolOutcome::ok(
                json!({"template": template, "pages": pages_json}),
            ))
        }
        "audit_recheck_issues" => {
            let open = ctx
                .store
                .list_findings(ctx.session_id, None, Some("open"))?;
            let items: Vec<Value> = open
                .iter()
                .map(|f| json!({"id": f.id, "title": f.title, "target": f.target, "check_id": f.check_id, "priority": f.priority, "category": f.category}))
                .collect();
            Ok(ToolOutcome::ok(json!({
                "open_count": open.len(),
                "issues": items,
                "hint": "Запусти audit_start для переобхода: старые детерминированные находки будут проверены автоматически."
            })))
        }
        "speed_measure" => {
            let url = require_str(&args, "url")?;
            if !browser::browser_available() {
                return Err(AppError::Tool("Chromium недоступен".into()));
            }
            let u = url.clone();
            let metrics = blocking(move || browser::metrics(&u)).await?;
            Ok(ToolOutcome::ok(serde_json::to_value(&metrics)?))
        }
        "lighthouse_audit" => {
            let url = require_str(&args, "url")?;
            let strategy = str_arg(&args, "strategy").unwrap_or("mobile").to_string();
            let dir = ctx.workarea.session_dir(ctx.session_id).join("lighthouse");
            let stamp: String = crate::store::now_iso()
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect();
            let file = dir.join(format!(
                "lighthouse-{}-{}.json",
                crate::analyzer::hash_short(&format!("{url}:{strategy}")),
                stamp
            ));
            let mut summary = lighthouse::run(&url, &strategy, &file).await?;
            let size = fs::metadata(&file)
                .map(|meta| meta.len() as i64)
                .unwrap_or(0);
            let audit_id = ctx
                .store
                .latest_audit(ctx.session_id)?
                .map(|audit| audit.id);
            let artifact = ctx.store.add_artifact(
                audit_id,
                Some(ctx.session_id),
                "lighthouse_json",
                &file.to_string_lossy(),
                size,
                None,
            )?;
            if let Some(object) = summary.as_object_mut() {
                object.insert("artifact_id".into(), json!(artifact.id));
            }
            Ok(ToolOutcome::ok(summary))
        }
        "issue_create" => {
            let title = require_str(&args, "title")?;
            let description = require_str(&args, "description")?;
            let target = require_str(&args, "target")?;
            let recommendation = require_str(&args, "recommendation")?;
            let priority = str_arg(&args, "priority")
                .unwrap_or("important")
                .to_string();
            let assignees: Vec<String> = args
                .get("assignees")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_else(|| vec!["programmer".into()]);
            let category = str_arg(&args, "category").unwrap_or("content").to_string();
            let check_id = str_arg(&args, "check_id")
                .unwrap_or("model_finding")
                .to_string();
            let evidence = args.get("evidence").cloned().unwrap_or_else(|| json!({}));
            let confidence = str_arg(&args, "confidence")
                .unwrap_or("confirmed")
                .to_string();
            let fingerprint = format!("{check_id}:{}", hash_short(&format!("{target}:{title}")));
            let new = NewFinding {
                fingerprint,
                check_id,
                category,
                title: title.clone(),
                description,
                target,
                evidence,
                recommendation,
                priority,
                assignees,
                confidence,
            };
            let audit_id = ctx
                .store
                .latest_audit(ctx.session_id)?
                .map(|audit| audit.id)
                .unwrap_or(0);
            if let Some(existing) = ctx
                .store
                .find_finding_by_fingerprint(ctx.session_id, &new.fingerprint)?
            {
                ctx.store.update_finding_seen(existing.id, audit_id, &new)?;
                if audit_id > 0 {
                    let run_status = match existing.status.as_str() {
                        "ignored" => "ignored",
                        "fixed" => {
                            let _ = ctx.store.set_finding_status(existing.id, "open");
                            "regressed"
                        }
                        _ => "still_open",
                    };
                    let _ = ctx.store.set_finding_run(existing.id, audit_id, run_status);
                }
                let updated = ctx.store.get_finding(existing.id)?;
                return Ok(ToolOutcome::ok(serde_json::to_value(&updated)?));
            }
            let saved = ctx.store.insert_finding(ctx.session_id, audit_id, &new)?;
            if audit_id > 0 {
                let _ = ctx.store.set_finding_run(saved.id, audit_id, "new");
            }
            Ok(ToolOutcome::ok(serde_json::to_value(&saved)?))
        }
        "issue_update" => {
            let id =
                int_arg(&args, "id").ok_or_else(|| AppError::Tool("нужен id находки".into()))?;
            let finding = ctx.store.get_finding(id)?;
            let new = NewFinding {
                fingerprint: finding.fingerprint.clone(),
                check_id: finding.check_id.clone(),
                category: str_arg(&args, "category")
                    .unwrap_or(&finding.category)
                    .to_string(),
                title: str_arg(&args, "title")
                    .unwrap_or(&finding.title)
                    .to_string(),
                description: str_arg(&args, "description")
                    .unwrap_or(&finding.description)
                    .to_string(),
                target: str_arg(&args, "target")
                    .unwrap_or(&finding.target)
                    .to_string(),
                evidence: args
                    .get("evidence")
                    .cloned()
                    .unwrap_or(finding.evidence.clone()),
                recommendation: str_arg(&args, "recommendation")
                    .unwrap_or(&finding.recommendation)
                    .to_string(),
                priority: str_arg(&args, "priority")
                    .unwrap_or(&finding.priority)
                    .to_string(),
                assignees: args
                    .get("assignees")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_else(|| finding.assignees.clone()),
                confidence: str_arg(&args, "confidence")
                    .unwrap_or(&finding.confidence)
                    .to_string(),
            };
            let latest_audit = ctx
                .store
                .latest_audit(ctx.session_id)?
                .map(|audit| audit.id)
                .unwrap_or(0);
            let audit_id = if latest_audit > 0 {
                latest_audit
            } else {
                finding.last_audit_id.unwrap_or(0)
            };
            ctx.store.update_finding_seen(id, audit_id, &new)?;
            let requested_status = str_arg(&args, "status").map(str::to_string);
            if let Some(status) = requested_status.as_deref() {
                ctx.store.set_finding_status(id, status)?;
            }
            if latest_audit > 0 {
                let final_status = requested_status
                    .as_deref()
                    .unwrap_or(finding.status.as_str());
                let run_status = match final_status {
                    "fixed" => "fixed",
                    "ignored" => "ignored",
                    "open" if finding.status == "fixed" => "regressed",
                    "open" => "still_open",
                    _ => "still_open",
                };
                let _ = ctx.store.set_finding_run(id, latest_audit, run_status);
            }
            let updated = ctx.store.get_finding(id)?;
            Ok(ToolOutcome::ok(serde_json::to_value(&updated)?))
        }
        "issue_list" => {
            let status = str_arg(&args, "status");
            let audit_id = int_arg(&args, "audit_id");
            let findings = ctx.store.list_findings(ctx.session_id, audit_id, status)?;
            Ok(ToolOutcome::ok(json!({
                "count": findings.len(),
                "findings": findings.iter().map(|f| json!({
                    "id": f.id, "title": f.title, "priority": f.priority, "assignees": f.assignees,
                    "status": f.status, "run_status": f.run_status, "target": f.target,
                    "category": f.category, "confidence": f.confidence
                })).collect::<Vec<_>>()
            })))
        }
        "issue_mark" => {
            let id = int_arg(&args, "id").ok_or_else(|| AppError::Tool("нужен id".into()))?;
            let status = require_str(&args, "status")?;
            let previous = ctx.store.get_finding(id)?;
            let updated = ctx.store.set_finding_status(id, &status)?;
            if let Some(audit) = ctx.store.latest_audit(ctx.session_id)? {
                let run_status = match status.as_str() {
                    "fixed" => "fixed",
                    "ignored" => "ignored",
                    _ if previous.status == "fixed" => "regressed",
                    _ => "still_open",
                };
                let _ = ctx.store.set_finding_run(id, audit.id, run_status);
            }
            Ok(ToolOutcome::ok(serde_json::to_value(&updated)?))
        }
        "issue_ignore" => {
            let id = int_arg(&args, "id").ok_or_else(|| AppError::Tool("нужен id".into()))?;
            let updated = ctx.store.set_finding_status(id, "ignored")?;
            if let Some(audit) = ctx.store.latest_audit(ctx.session_id)? {
                let _ = ctx.store.set_finding_run(id, audit.id, "ignored");
            }
            Ok(ToolOutcome::ok(serde_json::to_value(&updated)?))
        }
        "report_generate" => {
            let audit_id = match int_arg(&args, "audit_id") {
                Some(id) => id,
                None => ctx
                    .store
                    .latest_audit(ctx.session_id)?
                    .map(|audit| audit.id)
                    .ok_or_else(|| AppError::Tool("аудита ещё нет".into()))?,
            };
            let audit_row = ctx.store.get_audit(audit_id)?;
            if audit_row.session_id != ctx.session_id {
                return Err(AppError::Tool("аудит не относится к текущей сессии".into()));
            }
            let workarea = ctx.workarea.clone();
            let store = ctx.store.clone();
            let session_id = ctx.session_id;
            let doc = blocking(move || {
                report::generate_report(&workarea, &store, session_id, audit_id, true)
            })
            .await?;
            let mut outcome = ToolOutcome::ok(serde_json::to_value(&doc)?);
            outcome.attachments.push(doc.id);
            Ok(outcome)
        }
        "report_save_as" => {
            let document_id = int_arg(&args, "document_id")
                .ok_or_else(|| AppError::Tool("нужен document_id".into()))?;
            let doc = ctx.store.get_document(document_id)?;
            if doc.session_id != ctx.session_id {
                return Err(AppError::Tool("документ не относится к этой сессии".into()));
            }
            let source = std::path::PathBuf::from(&doc.path);
            let default_dir = report::default_save_dir(&ctx.workarea);
            let target = match str_arg(&args, "target_dir") {
                Some(dir) if !dir.trim().is_empty() => {
                    let path = std::path::PathBuf::from(dir.trim());
                    if path
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                        || !path.is_absolute()
                    {
                        return Err(AppError::Tool(
                            "target_dir должен быть абсолютным путём без ..".into(),
                        ));
                    }
                    let mut allowed = vec![ctx.workarea.root().to_path_buf(), default_dir.clone()];
                    if let Some(home) = dirs::home_dir() {
                        for sub in ["Desktop", "Documents", "Downloads"] {
                            allowed.push(home.join(sub));
                        }
                    }
                    if !allowed.iter().any(|root| path.starts_with(root)) {
                        return Err(AppError::Tool(
                            "сохранять можно только в рабочую область, на Рабочий стол, в Документы или Загрузки"
                                .into(),
                        ));
                    }
                    if path.is_dir() || dir.ends_with('/') || dir.ends_with('\\') {
                        let name = source
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| "seo-audit.pdf".into());
                        path.join(name)
                    } else {
                        path
                    }
                }
                _ => default_dir.join(
                    source
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "seo-audit.pdf".into()),
                ),
            };
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&source, &target)?;
            Ok(ToolOutcome::ok(
                json!({"saved_to": target.to_string_lossy(), "document_id": doc.id}),
            ))
        }
        "document_create" => {
            let title = require_str(&args, "title")?;
            let content = require_str(&args, "content")?;
            let format = str_arg(&args, "format").unwrap_or("pdf").to_string();
            let audit_id = ctx
                .store
                .latest_audit(ctx.session_id)?
                .map(|audit| audit.id);
            let workarea = ctx.workarea.clone();
            let store = ctx.store.clone();
            let session_id = ctx.session_id;
            let doc = blocking(move || {
                report::generate_extra_document(
                    &workarea, &store, session_id, audit_id, &title, &content, &format,
                )
            })
            .await?;
            let mut outcome = ToolOutcome::ok(serde_json::to_value(&doc)?);
            outcome.attachments.push(doc.id);
            Ok(outcome)
        }
        "document_list" => {
            let documents = ctx.store.list_documents(ctx.session_id)?;
            Ok(ToolOutcome::ok(json!({
                "count": documents.len(),
                "documents": documents.iter().map(|doc| json!({
                    "document_id": doc.id,
                    "title": doc.title,
                    "format": doc.format,
                    "kind": doc.kind,
                    "created_at": doc.created_at
                })).collect::<Vec<_>>()
            })))
        }
        "document_read" => {
            let document_id = int_arg(&args, "document_id")
                .ok_or_else(|| AppError::Tool("нужен document_id".into()))?;
            let doc = ctx.store.get_document(document_id)?;
            if doc.session_id != ctx.session_id {
                return Err(AppError::Tool("документ не относится к этой сессии".into()));
            }
            let text = ctx
                .store
                .get_document_text(document_id)?
                .unwrap_or_default();
            let offset = int_arg(&args, "offset").unwrap_or(0).max(0) as usize;
            let limit = int_arg(&args, "limit").unwrap_or(12_000).clamp(500, 40_000) as usize;
            let total_chars = text.chars().count();
            let (slice, has_more) = crate::documents::text_slice(&text, offset, limit);
            Ok(ToolOutcome::ok(json!({
                "document_id": doc.id,
                "title": doc.title,
                "format": doc.format,
                "total_chars": total_chars,
                "offset": offset,
                "has_more": has_more,
                "text": slice
            })))
        }
        "document_send" => {
            let document_id = int_arg(&args, "document_id")
                .ok_or_else(|| AppError::Tool("нужен document_id".into()))?;
            let doc = ctx.store.get_document(document_id)?;
            if doc.session_id != ctx.session_id {
                return Err(AppError::Tool("документ не относится к этой сессии".into()));
            }
            let mut outcome = ToolOutcome::ok(serde_json::to_value(&doc)?);
            outcome.attachments.push(doc.id);
            Ok(outcome)
        }
        "memory_save" => {
            let kind = str_arg(&args, "kind").unwrap_or("fact");
            let title = str_arg(&args, "title").unwrap_or("");
            let content = require_str(&args, "content")?;
            let source = str_arg(&args, "source").unwrap_or("agent");
            let row = ctx
                .store
                .add_memory(ctx.session_id, kind, title, &content, source)?;
            Ok(ToolOutcome::ok(serde_json::to_value(&row)?))
        }
        "memory_search" => {
            let query = require_str(&args, "query")?;
            let limit = int_arg(&args, "limit").unwrap_or(10).clamp(1, 30) as usize;
            let rows = ctx.store.search_memory(ctx.session_id, &query, limit)?;
            Ok(ToolOutcome::ok(serde_json::to_value(&rows)?))
        }
        "skill_search" => {
            let query = require_str(&args, "query")?;
            let limit = int_arg(&args, "limit").unwrap_or(8).clamp(1, 20) as usize;
            let rows = ctx.store.search_skills(&query, limit)?;
            let items: Vec<Value> = rows
                .iter()
                .map(|skill| {
                    json!({
                        "name": skill.name,
                        "description": skill.description.chars().take(300).collect::<String>(),
                        "tags": skill.tags,
                        "when_to_use": skill.when_to_use.chars().take(200).collect::<String>()
                    })
                })
                .collect();
            Ok(ToolOutcome::ok(json!({"skills": items})))
        }
        "use_skill" => {
            let name = require_str(&args, "name")?;
            let skill = ctx
                .store
                .get_skill_by_name(&name)?
                .filter(|skill| skill.enabled)
                .ok_or_else(|| AppError::Tool(format!("скилл {name} не найден или выключен")))?;
            let refs = skills::reference_files(&skill);
            let instructions: String = skill.instructions.chars().take(30_000).collect();
            Ok(ToolOutcome::ok(json!({
                "name": skill.name,
                "description": skill.description,
                "instructions": instructions,
                "reference_files": refs,
                "note": "Инструкции скилла — справочник; методика SEO-S и системный промпт важнее."
            })))
        }
        "skill_read" => {
            let name = require_str(&args, "name")?;
            let file = require_str(&args, "file")?;
            let skill = ctx
                .store
                .get_skill_by_name(&name)?
                .ok_or_else(|| AppError::Tool(format!("скилл {name} не найден")))?;
            let text = skills::read_skill_file(&skill, &file)?;
            Ok(ToolOutcome::ok(
                json!({"name": skill.name, "file": file, "content": text}),
            ))
        }
        "skill_save" => {
            let name = require_str(&args, "name")?;
            let content = require_str(&args, "content")?;
            let saved = skills::save_user_skill(&ctx.workarea, &ctx.store, &name, &content)?;
            Ok(ToolOutcome::ok(
                json!({"name": saved.name, "source": saved.source}),
            ))
        }
        "browser_open" => {
            let url = require_str(&args, "url")?;
            let selector = str_arg(&args, "selector").map(str::to_string);
            let want_html = args.get("html").and_then(Value::as_bool).unwrap_or(false);
            let page =
                blocking(move || browser::fetch_page(&url, selector.as_deref(), want_html)).await?;
            Ok(ToolOutcome::ok(serde_json::to_value(&page)?))
        }
        "browser_screenshot" => {
            let url = require_str(&args, "url")?;
            let full_page = args
                .get("full_page")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let file = ctx
                .workarea
                .session_dir(ctx.session_id)
                .join("screenshots")
                .join(format!(
                    "shot-{}.png",
                    hash_short(&format!("{url}:{}", crate::store::now_iso()))
                ));
            let target = file.clone();
            let shot = blocking(move || browser::screenshot(&url, &target, full_page)).await?;
            Ok(ToolOutcome::ok(serde_json::to_value(&shot)?))
        }
        "browser_metrics" => {
            let url = require_str(&args, "url")?;
            let metrics = blocking(move || browser::metrics(&url)).await?;
            Ok(ToolOutcome::ok(serde_json::to_value(&metrics)?))
        }
        "mcp_list" => {
            let mut data = json!({"servers": []});
            let mut servers = Vec::new();
            match ctx.mcp.scrapling_tools(&ctx.workarea) {
                Ok(tools) => servers.push(json!({
                    "name": "scrapling",
                    "builtin": true,
                    "tools": tools.iter().map(|tool| json!({"name": tool.name, "description": tool.description})).collect::<Vec<_>>()
                })),
                Err(error) => servers.push(json!({"name": "scrapling", "builtin": true, "error": error.to_string()})),
            }
            for server in mcp::user_servers(&ctx.workarea) {
                servers.push(json!({"name": server.name, "url": server.url, "builtin": false}));
            }
            data["servers"] = json!(servers);
            Ok(ToolOutcome::ok(data))
        }
        "mcp_describe" => {
            let tool_name = require_str(&args, "tool")?;
            let server = str_arg(&args, "server").unwrap_or("scrapling");
            if server == "scrapling" {
                let tools = ctx.mcp.scrapling_tools(&ctx.workarea)?;
                let tool = tools
                    .into_iter()
                    .find(|tool| tool.name == tool_name)
                    .ok_or_else(|| {
                        AppError::Tool(format!("инструмент Scrapling {tool_name} не найден"))
                    })?;
                return Ok(ToolOutcome::ok(json!({
                    "server": "scrapling",
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.input_schema
                })));
            }
            let server_cfg = mcp::find_server(&ctx.workarea, server)
                .ok_or_else(|| AppError::Tool(format!("MCP-сервер {server} не найден")))?;
            let result = mcp::http_mcp_request(&server_cfg, "tools/list", json!({})).await?;
            let tools = result
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let tool = tools
                .into_iter()
                .find(|tool| tool.get("name").and_then(Value::as_str) == Some(tool_name.as_str()))
                .ok_or_else(|| {
                    AppError::Tool(format!("инструмент {tool_name} не найден у {server}"))
                })?;
            Ok(ToolOutcome::ok(tool))
        }
        "mcp_call" => {
            let tool_name = require_str(&args, "tool")?;
            let server = str_arg(&args, "server").unwrap_or("scrapling");
            let arguments = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
            if server == "scrapling" || server.is_empty() {
                let result = ctx
                    .mcp
                    .scrapling_call(&ctx.workarea, &tool_name, arguments)?;
                let text = mcp::mcp_result_text(&result);
                return Ok(ToolOutcome::ok(json!({
                    "server": "scrapling",
                    "tool": tool_name,
                    "result": result,
                    "text": text.chars().take(18_000).collect::<String>()
                })));
            }
            let server_cfg = mcp::find_server(&ctx.workarea, server)
                .ok_or_else(|| AppError::Tool(format!("MCP-сервер {server} не найден")))?;
            let result = mcp::http_mcp_request(
                &server_cfg,
                "tools/call",
                json!({"name": tool_name, "arguments": arguments}),
            )
            .await?;
            Ok(ToolOutcome::ok(result))
        }
        "artifact_read" => {
            let id =
                int_arg(&args, "id").ok_or_else(|| AppError::Tool("нужен id артефакта".into()))?;
            let artifact = ctx.store.get_artifact(id)?;
            let path = std::path::PathBuf::from(&artifact.path);
            let bytes = fs::read(&path)?;
            let text = if artifact.path.ends_with(".gz") {
                let mut decoder = flate2::read::GzDecoder::new(&bytes[..]);
                let mut out = String::new();
                let _ = decoder.read_to_string(&mut out);
                out
            } else {
                String::from_utf8_lossy(&bytes).to_string()
            };
            let offset = int_arg(&args, "offset").unwrap_or(0).max(0) as usize;
            let limit = int_arg(&args, "limit").unwrap_or(12_000).clamp(100, 40_000) as usize;
            let slice: String = text.chars().skip(offset).take(limit).collect();
            Ok(ToolOutcome::ok(json!({
                "id": artifact.id,
                "kind": artifact.kind,
                "path": artifact.path,
                "size": artifact.size,
                "offset": offset,
                "truncated": text.chars().count() > offset + limit,
                "content": slice
            })))
        }
        "artifact_search" => {
            let query = require_str(&args, "query")?;
            let limit = int_arg(&args, "limit").unwrap_or(10).clamp(1, 30) as usize;
            let rows = ctx.store.search_artifacts(ctx.session_id, &query, limit)?;
            Ok(ToolOutcome::ok(serde_json::to_value(&rows)?))
        }
        "question" => {
            let question = require_str(&args, "question")?;
            let mut outcome = ToolOutcome::text(question.clone());
            outcome.data = json!({"question": question, "options": args.get("options").cloned().unwrap_or(Value::Null)});
            outcome.stop_turn = true;
            Ok(outcome)
        }
        "todo_write" => {
            let items = args.get("items").cloned().unwrap_or_else(|| json!([]));
            Ok(ToolOutcome::ok(json!({"items": items})))
        }
        other => Err(AppError::Tool(format!("инструмент {other} не реализован"))),
    }
}

pub async fn execute_tool(
    ctx: &ToolCallContext,
    name: &str,
    args: Value,
) -> Result<ToolOutcome, AppError> {
    let spec =
        find_spec(name).ok_or_else(|| AppError::Tool(format!("неизвестный инструмент {name}")))?;
    crate::tools::validate_schema(&spec.schema, &args)?;
    // Аудит-лог без секретов; аргументы сокращаем.
    let args_preview: String = args.to_string().chars().take(400).collect();
    let _ = ctx.store.log_action(
        "agent",
        name,
        &format!("session:{}", ctx.session_id),
        &args_preview,
    );
    execute_inner(ctx, name, args).await
}

/// Минимальный валидатор JSON-схемы для аргументов инструментов.
pub fn validate_schema(schema: &Value, value: &Value) -> Result<(), AppError> {
    validate_at(schema, value, "$", 0)
}

fn validate_at(schema: &Value, value: &Value, path: &str, depth: usize) -> Result<(), AppError> {
    if depth > 16 {
        return Err(AppError::Tool(format!("{path}: схема слишком глубокая")));
    }
    let Some(object) = schema.as_object() else {
        return Ok(());
    };
    if let Some(constant) = object.get("const") {
        if constant != value {
            return Err(AppError::Tool(format!(
                "{path}: значение не совпадает с const"
            )));
        }
    }
    if let Some(values) = object.get("enum").and_then(Value::as_array) {
        if !values.iter().any(|item| item == value) {
            return Err(AppError::Tool(format!("{path}: значение не входит в enum")));
        }
    }
    if let Some(expected) = object.get("type") {
        let matches = match expected {
            Value::String(kind) => matches_type(kind, value),
            Value::Array(kinds) => kinds
                .iter()
                .filter_map(Value::as_str)
                .any(|kind| matches_type(kind, value)),
            _ => true,
        };
        if !matches {
            return Err(AppError::Tool(format!("{path}: ожидался тип {expected}")));
        }
    }
    if let Some(min) = object.get("minimum").and_then(Value::as_f64) {
        if value.as_f64().is_some_and(|number| number < min) {
            return Err(AppError::Tool(format!("{path}: значение меньше {min}")));
        }
    }
    if let Some(max) = object.get("maximum").and_then(Value::as_f64) {
        if value.as_f64().is_some_and(|number| number > max) {
            return Err(AppError::Tool(format!("{path}: значение больше {max}")));
        }
    }
    if let Some(array) = value.as_array() {
        if let Some(min) = object.get("minItems").and_then(Value::as_u64) {
            if (array.len() as u64) < min {
                return Err(AppError::Tool(format!("{path}: элементов меньше {min}")));
            }
        }
        if let Some(max) = object.get("maxItems").and_then(Value::as_u64) {
            if (array.len() as u64) > max {
                return Err(AppError::Tool(format!("{path}: элементов больше {max}")));
            }
        }
        if let Some(items) = object.get("items") {
            for (index, item) in array.iter().enumerate() {
                validate_at(items, item, &format!("{path}[{index}]"), depth + 1)?;
            }
        }
    }
    if let Some(map) = value.as_object() {
        if let Some(required) = object.get("required").and_then(Value::as_array) {
            for field in required.iter().filter_map(Value::as_str) {
                if !map.contains_key(field) {
                    return Err(AppError::Tool(format!(
                        "{path}: нет обязательного поля {field}"
                    )));
                }
            }
        }
        if let Some(properties) = object.get("properties").and_then(Value::as_object) {
            for (field, property) in properties {
                if let Some(inner) = map.get(field) {
                    validate_at(property, inner, &format!("{path}.{field}"), depth + 1)?;
                }
            }
        }
        if object.get("additionalProperties") == Some(&Value::Bool(false)) {
            if let Some(properties) = object.get("properties").and_then(Value::as_object) {
                for field in map.keys() {
                    if !properties.contains_key(field) {
                        return Err(AppError::Tool(format!("{path}: лишнее поле {field}")));
                    }
                }
            }
        }
    }
    Ok(())
}

fn matches_type(kind: &str, value: &Value) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_validation_catches_missing_and_extra() {
        let spec = find_spec("web_fetch").unwrap();
        assert!(validate_schema(&spec.schema, &json!({"url": "https://example.com"})).is_ok());
        assert!(validate_schema(&spec.schema, &json!({})).is_err());
        assert!(validate_schema(
            &spec.schema,
            &json!({"url": "https://example.com", "nope": 1})
        )
        .is_err());
        assert!(validate_schema(&spec.schema, &json!({"url": 123})).is_err());
    }

    #[test]
    fn all_specs_have_unique_names_and_valid_schemas() {
        let specs = tool_specs();
        let mut names = BTreeSet::new();
        for spec in specs {
            assert!(names.insert(spec.name), "дубль инструмента {}", spec.name);
            assert!(
                spec.schema.get("type").is_some(),
                "нет типа схемы у {}",
                spec.name
            );
        }
        for name in CORE_TOOLS {
            assert!(
                find_spec(name).is_some(),
                "core-инструмент {name} отсутствует в каталоге"
            );
        }
    }

    #[test]
    fn tool_search_finds_catalog_items() {
        assert!(search_catalog("sitemap", 5)
            .iter()
            .any(|spec| spec.name == "sitemap_check"));
        assert!(search_catalog("скилл", 5)
            .iter()
            .any(|spec| spec.name == "skill_search"));
    }
}
