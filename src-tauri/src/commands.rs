use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use tauri::{AppHandle, State};

use crate::agent::{self, ChatReply};
use crate::audit::{self, AuditSummary};
use crate::error::AppError;
use crate::llm::{self, LlmProfile, ModelInfo};
use crate::report;
use crate::skills;
use crate::store::{AuditRow, DocumentRow, Finding, MessageRecord, Session, SkillRow, Store};
use crate::urls::{normalize_sections, normalize_site_input};
use crate::workspace::Secrets;
use crate::AppState;

fn workarea(state: &State<'_, AppState>) -> crate::workspace::Workarea {
    state.workarea.clone()
}

fn store(state: &State<'_, AppState>) -> Arc<Store> {
    state.store.clone()
}

#[tauri::command]
pub fn open_external(url: String) -> Result<(), AppError> {
    const ALLOWED: &[&str] = &[
        "https://bazarow.ru/",
        "https://www.donationalerts.com/r/bazarow_ru",
    ];
    let target = url.trim();
    if !ALLOWED.contains(&target) {
        return Err(AppError::State("ссылка не разрешена".into()));
    }
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/C", "start", "", target]);
        cmd
    };
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let mut command = std::process::Command::new("xdg-open");
    #[cfg(target_os = "macos")]
    command.arg(target);
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    command.arg(target);
    #[cfg(target_os = "windows")]
    let _ = target;
    #[cfg(not(target_os = "windows"))]
    command.spawn()?;
    #[cfg(target_os = "windows")]
    command.spawn()?;
    Ok(())
}

#[tauri::command]
pub fn workspace_status(state: State<'_, AppState>) -> Result<Value, AppError> {
    let workarea = workarea(&state);
    let store = store(&state);
    let secrets = workarea.load_secrets()?;
    let settings = workarea.load_settings()?;
    let scrapling = crate::mcp::scrapling_path(&workarea);
    Ok(json!({
        "path": workarea.root().to_string_lossy(),
        "db_path": workarea.db_path().to_string_lossy(),
        "schema_version": store.schema_version()?,
        "skills_count": store.count_skills()?,
        "browser_available": crate::browser::browser_available(),
        "browser_path": crate::browser::browser_path().map(|p| p.to_string_lossy().to_string()),
        "scrapling_available": scrapling.is_some(),
        "scrapling_path": scrapling.map(|p| p.to_string_lossy().to_string()),
        "model_configured": !secrets.endpoint.trim().is_empty() && !settings.model.trim().is_empty(),
    }))
}

#[tauri::command]
pub fn settings_get(state: State<'_, AppState>) -> Result<Value, AppError> {
    let workarea = workarea(&state);
    let store = store(&state);
    let secrets = workarea.load_secrets()?;
    let settings = workarea.load_settings()?;
    let scrapling = crate::mcp::scrapling_path(&workarea);
    Ok(json!({
        "endpoint": secrets.endpoint,
        "api_key": secrets.api_key,
        "model": settings.model,
        "context_window": settings.context_window.unwrap_or(llm::DEFAULT_CONTEXT_WINDOW),
        "context_window_explicit": settings.context_window.is_some(),
        "compression_percent": settings.compression_percent,
        "sample_per_template": settings.sample_per_template,
        "scrapling_path": settings.scrapling_path,
        "browser_path": settings.browser_path,
        "default_pdf_dir": settings.default_pdf_dir,
        "browser_available": crate::browser::browser_available(),
        "scrapling_available": scrapling.is_some(),
        "scrapling_resolved": scrapling.map(|p| p.to_string_lossy().to_string()),
        "skills_count": store.count_skills()?,
    }))
}

#[derive(Debug, serde::Deserialize)]
pub struct SettingsInput {
    pub endpoint: String,
    #[serde(default)]
    pub api_key: String,
    pub model: String,
    #[serde(default)]
    pub context_window: Option<u32>,
    #[serde(default)]
    pub sample_per_template: Option<u32>,
    #[serde(default)]
    pub scrapling_path: Option<String>,
    #[serde(default)]
    pub default_pdf_dir: Option<String>,
}

#[tauri::command]
pub fn settings_save(state: State<'_, AppState>, input: SettingsInput) -> Result<Value, AppError> {
    let workarea = workarea(&state);
    let endpoint = input.endpoint.trim().to_string();
    if endpoint.is_empty() {
        return Err(AppError::Llm("укажите API endpoint".into()));
    }
    let model = input.model.trim().to_string();
    if model.is_empty() {
        return Err(AppError::Llm("выберите модель".into()));
    }
    let context_window = input
        .context_window
        .map(|value| llm::pick_context_window(Some(value), None))
        .transpose()?;
    workarea.save_secrets(&Secrets {
        endpoint,
        api_key: input.api_key.trim().to_string(),
    })?;
    let mut settings = workarea.load_settings()?;
    settings.model = model;
    if let Some(window) = context_window {
        settings.context_window = Some(window);
    }
    if let Some(sample) = input.sample_per_template {
        settings.sample_per_template = sample.clamp(1, 10);
    }
    if let Some(path) = input.scrapling_path {
        settings.scrapling_path = if path.trim().is_empty() {
            None
        } else {
            Some(path.trim().to_string())
        };
    }
    if let Some(dir) = input.default_pdf_dir {
        settings.default_pdf_dir = if dir.trim().is_empty() {
            None
        } else {
            Some(dir.trim().to_string())
        };
    }
    workarea.save_settings(&settings)?;
    store(&state).log_action("user", "settings_save", "settings", &settings.model)?;
    settings_get(state)
}

#[tauri::command]
pub async fn models_list(
    state: State<'_, AppState>,
    endpoint: Option<String>,
    api_key: Option<String>,
) -> Result<Vec<ModelInfo>, AppError> {
    let workarea = workarea(&state);
    let secrets = workarea.load_secrets()?;
    let profile = LlmProfile {
        endpoint: endpoint.unwrap_or(secrets.endpoint),
        api_key: api_key.unwrap_or(secrets.api_key),
        model: String::new(),
    };
    llm::list_models(&profile).await
}

#[tauri::command]
pub fn sessions_list(state: State<'_, AppState>) -> Result<Vec<Session>, AppError> {
    store(&state).list_sessions()
}

#[tauri::command]
pub fn session_get(state: State<'_, AppState>, session_id: i64) -> Result<Session, AppError> {
    store(&state).get_session(session_id)
}

#[tauri::command]
pub async fn site_structure_preview(url: String) -> Result<Value, AppError> {
    let preview = audit::preview_structure(&url).await?;
    serde_json::to_value(preview).map_err(Into::into)
}

#[tauri::command]
pub fn session_create(
    state: State<'_, AppState>,
    url: String,
    excluded_sections: Option<Vec<String>>,
) -> Result<Session, AppError> {
    let (normalized, domain) = normalize_site_input(&url)?;
    let store = store(&state);
    let session = store.create_session(&domain, &domain, normalized.as_str())?;
    let excluded = normalize_sections(&excluded_sections.unwrap_or_default());
    if !excluded.is_empty() {
        store.set_session_excluded_sections(session.id, &excluded)?;
    }
    store.log_action(
        "user",
        "session_create",
        &format!("session:{}", session.id),
        &domain,
    )?;
    store.get_session(session.id)
}

#[tauri::command]
pub fn session_rename(
    state: State<'_, AppState>,
    session_id: i64,
    title: String,
) -> Result<Session, AppError> {
    store(&state).rename_session(session_id, &title)
}

#[tauri::command]
pub fn session_delete(state: State<'_, AppState>, session_id: i64) -> Result<(), AppError> {
    let store = store(&state);
    store.delete_session(session_id)?;
    let dir = workarea(&state).session_dir(session_id);
    if dir.exists() {
        let _ = fs::remove_dir_all(dir);
    }
    Ok(())
}

#[tauri::command]
pub fn session_messages(
    state: State<'_, AppState>,
    session_id: i64,
    after_id: Option<i64>,
) -> Result<Vec<MessageRecord>, AppError> {
    let store = store(&state);
    let mut messages = match after_id {
        Some(after) if after > 0 => store.messages_after(session_id, after, 500)?,
        _ => {
            let mut messages = store.recent_messages(session_id, 500)?;
            messages.sort_by_key(|message| message.id);
            messages
        }
    };
    for message in &mut messages {
        message.attachments = store.message_documents(message.id)?;
    }
    Ok(messages)
}

#[tauri::command]
pub async fn chat_send(
    state: State<'_, AppState>,
    app: AppHandle,
    session_id: i64,
    message: String,
    attachment_ids: Option<Vec<i64>>,
) -> Result<ChatReply, AppError> {
    agent::run_chat(
        agent::ChatRuntime {
            workarea: workarea(&state),
            store: store(&state),
            mcp: state.mcp.clone(),
            audits: state.audits.clone(),
            tasks: state.tasks.clone(),
            app: Some(app),
        },
        session_id,
        message,
        attachment_ids.unwrap_or_default(),
    )
    .await
}

#[tauri::command]
pub fn chat_cancel(state: State<'_, AppState>, task_id: i64) -> Result<(), AppError> {
    if let Ok(guard) = state.tasks.lock() {
        if let Some(token) = guard.get(&task_id) {
            token.store(true, Ordering::SeqCst);
            return Ok(());
        }
    }
    Err(AppError::State(format!("задача {task_id} не найдена")))
}

pub async fn run_session_audit(
    state: &State<'_, AppState>,
    app: Option<AppHandle>,
    session_id: i64,
) -> Result<AuditSummary, AppError> {
    let store = store(state);
    let _session = store.get_session(session_id)?;
    let audit = store.create_audit(session_id)?;
    let token = Arc::new(AtomicBool::new(false));
    state
        .audits
        .lock()
        .map_err(|_| AppError::State("задачи аудита заблокированы".into()))?
        .insert(audit.id, token.clone());
    let result = audit::run_audit(
        workarea(state),
        store.clone(),
        state.mcp.clone(),
        app,
        session_id,
        audit.id,
        token,
    )
    .await;
    if let Ok(mut guard) = state.audits.lock() {
        guard.remove(&audit.id);
    }
    result
}

#[tauri::command]
pub async fn audit_start(
    state: State<'_, AppState>,
    app: AppHandle,
    session_id: i64,
) -> Result<AuditSummary, AppError> {
    run_session_audit(&state, Some(app), session_id).await
}

#[tauri::command]
pub fn audit_cancel(state: State<'_, AppState>, audit_id: i64) -> Result<(), AppError> {
    if let Ok(guard) = state.audits.lock() {
        if let Some(token) = guard.get(&audit_id) {
            token.store(true, Ordering::SeqCst);
            return Ok(());
        }
    }
    Err(AppError::State(format!("аудит {audit_id} не запущен")))
}

#[tauri::command]
pub fn audits_list(state: State<'_, AppState>, session_id: i64) -> Result<Vec<AuditRow>, AppError> {
    store(&state).list_audits(session_id)
}

#[tauri::command]
pub fn findings_list(
    state: State<'_, AppState>,
    session_id: i64,
    audit_id: Option<i64>,
    status: Option<String>,
) -> Result<Vec<Finding>, AppError> {
    store(&state).list_findings(session_id, audit_id, status.as_deref())
}

#[tauri::command]
pub fn audit_findings(
    state: State<'_, AppState>,
    session_id: i64,
    audit_id: i64,
) -> Result<Vec<Finding>, AppError> {
    let store = store(&state);
    let audit = store.get_audit(audit_id)?;
    if audit.session_id != session_id {
        return Err(AppError::State("аудит не относится к сессии".into()));
    }
    store.findings_for_run(audit_id)
}

#[tauri::command]
pub fn export_findings(
    state: State<'_, AppState>,
    session_id: i64,
    audit_id: i64,
    format: String,
) -> Result<Value, AppError> {
    let workarea = workarea(&state);
    let store = store(&state);
    let audit = store.get_audit(audit_id)?;
    if audit.session_id != session_id {
        return Err(AppError::State("аудит не относится к сессии".into()));
    }
    let findings = store.findings_for_run(audit_id)?;
    let format = if format.eq_ignore_ascii_case("json") {
        "json"
    } else {
        "csv"
    };
    let content = if format == "json" {
        serde_json::to_string_pretty(&findings)?
    } else {
        let mut out = String::from(
            "id,priority,status,run_status,category,title,target,recommendation,assignees\n",
        );
        for item in &findings {
            let cells = [
                item.id.to_string(),
                item.priority.clone(),
                item.status.clone(),
                item.run_status.clone().unwrap_or_default(),
                item.category.clone(),
                item.title.clone(),
                item.target.clone(),
                item.recommendation.clone(),
                item.assignees.join("; "),
            ];
            let row: Vec<String> = cells
                .into_iter()
                .map(|cell| format!("\"{}\"", cell.replace('"', "\"\"")))
                .collect();
            out.push_str(&row.join(","));
            out.push('\n');
        }
        out
    };
    let dir = workarea.session_dir(session_id).join("exports");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("findings-{audit_id}.{format}"));
    fs::write(&path, content)?;
    Ok(json!({
        "path": path.to_string_lossy(),
        "count": findings.len(),
        "format": format
    }))
}

#[tauri::command]
pub fn finding_set_status(
    state: State<'_, AppState>,
    id: i64,
    status: String,
) -> Result<Finding, AppError> {
    let store = store(&state);
    let finding = store.get_finding(id)?;
    let updated = store.set_finding_status(id, &status)?;
    if let Some(audit) = store.latest_audit(finding.session_id)? {
        let run_status = match status.as_str() {
            "fixed" => "fixed",
            "ignored" => "ignored",
            "open" if finding.status == "fixed" => "regressed",
            _ => "still_open",
        };
        let _ = store.set_finding_run(id, audit.id, run_status);
    }
    Ok(updated)
}

#[tauri::command]
pub fn documents_list(
    state: State<'_, AppState>,
    session_id: i64,
) -> Result<Vec<DocumentRow>, AppError> {
    store(&state).list_documents(session_id)
}

#[tauri::command]
pub async fn document_upload(
    state: State<'_, AppState>,
    session_id: i64,
    path: String,
) -> Result<DocumentRow, AppError> {
    let workarea = workarea(&state);
    let store = store(&state);
    tokio::task::spawn_blocking(move || {
        crate::documents::upload_document(&workarea, &store, session_id, &path)
    })
    .await
    .map_err(|error| AppError::State(format!("загрузка документа прервана: {error}")))?
}

#[tauri::command]
pub fn document_save_as(
    state: State<'_, AppState>,
    document_id: i64,
    target: Option<String>,
) -> Result<Value, AppError> {
    let workarea = workarea(&state);
    let store = store(&state);
    let doc = store.get_document(document_id)?;
    let source = PathBuf::from(&doc.path);
    if !source.is_file() {
        return Err(AppError::State("файл документа не найден на диске".into()));
    }
    let target_path = match target {
        Some(path) if !path.trim().is_empty() => {
            let mut path = PathBuf::from(path.trim());
            if path.is_dir() || path.extension().is_none() {
                let name = source
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| "seo-audit.pdf".into());
                path = path.join(name);
            }
            path
        }
        _ => {
            let dir = report::default_save_dir(&workarea);
            let name = source
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "seo-audit.pdf".into());
            dir.join(name)
        }
    };
    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(&source, &target_path)?;
    store.log_action(
        "user",
        "document_save_as",
        &format!("document:{}", doc.id),
        &target_path.to_string_lossy(),
    )?;
    Ok(json!({
        "saved_to": target_path.to_string_lossy(),
        "document_id": doc.id
    }))
}

#[tauri::command]
pub fn skills_list(state: State<'_, AppState>) -> Result<Vec<Value>, AppError> {
    let rows: Vec<SkillRow> = store(&state).list_skills(false)?;
    Ok(rows
        .into_iter()
        .map(|skill| {
            json!({
                "id": skill.id,
                "name": skill.name,
                "description": skill.description.chars().take(500).collect::<String>(),
                "tags": skill.tags,
                "enabled": skill.enabled,
                "source": skill.source,
                "priority": skill.priority
            })
        })
        .collect())
}

#[tauri::command]
pub fn skill_set_enabled(
    state: State<'_, AppState>,
    id: i64,
    enabled: bool,
) -> Result<(), AppError> {
    store(&state).set_skill_enabled(id, enabled)
}

#[tauri::command]
pub fn skill_save_command(
    state: State<'_, AppState>,
    name: String,
    content: String,
) -> Result<SkillRow, AppError> {
    skills::save_user_skill(&workarea(&state), &store(&state), &name, &content)
}

#[tauri::command]
pub async fn components_check(state: State<'_, AppState>) -> Result<Value, AppError> {
    let workarea = workarea(&state);
    let store = store(&state);
    let browser_path = crate::browser::browser_path();
    let scrapling_path = crate::mcp::scrapling_path(&workarea);
    let mut scrapling_ok = false;
    let mut scrapling_error = None;
    if scrapling_path.is_some() {
        let mcp = state.mcp.clone();
        let wa = workarea.clone();
        let result = tokio::task::spawn_blocking(move || mcp.scrapling_tools(&wa)).await;
        match result {
            Ok(Ok(tools)) => scrapling_ok = !tools.is_empty(),
            Ok(Err(error)) => scrapling_error = Some(error.to_string()),
            Err(error) => scrapling_error = Some(error.to_string()),
        }
    }
    Ok(json!({
        "browser_available": browser_path.is_some(),
        "browser_path": browser_path.map(|p| p.to_string_lossy().to_string()),
        "scrapling_available": scrapling_path.is_some(),
        "scrapling_path": scrapling_path.map(|p| p.to_string_lossy().to_string()),
        "scrapling_browsers_path": crate::mcp::scrapling_browsers_path().map(|p| p.to_string_lossy().to_string()),
        "scrapling_ok": scrapling_ok,
        "lighthouse_available": crate::lighthouse::available(),
        "lighthouse_path": crate::lighthouse::resolved_dir().map(|p| p.to_string_lossy().to_string()),
        "scrapling_error": scrapling_error,
        "skills_count": store.count_skills()?,
        "database": workarea.db_path().to_string_lossy(),
        "workarea": workarea.root().to_string_lossy(),
    }))
}

#[tauri::command]
pub fn default_dirs() -> Value {
    json!({
        "desktop": dirs::desktop_dir().map(|p| p.to_string_lossy().to_string()),
        "home": dirs::home_dir().map(|p| p.to_string_lossy().to_string())
    })
}
