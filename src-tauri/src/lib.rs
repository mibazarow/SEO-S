#![recursion_limit = "256"]
mod agent;
mod analyzer;
mod audit;
mod browser;
mod commands;
mod context;
mod documents;
mod error;
mod lighthouse;
mod llm;
mod mcp;
mod net;
mod report;
mod skills;
mod store;
mod summary;
mod tools;
mod urls;
mod workspace;

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use tauri::Manager;

use crate::error::AppError;
use crate::mcp::McpManager;
use crate::store::Store;
use crate::workspace::Workarea;

pub struct AppState {
    pub workarea: Workarea,
    pub store: Arc<Store>,
    pub mcp: Arc<McpManager>,
    pub audits: Arc<Mutex<HashMap<i64, Arc<AtomicBool>>>>,
    pub tasks: Arc<Mutex<HashMap<i64, Arc<AtomicBool>>>>,
}

fn init_state(app: &tauri::App) -> Result<AppState, AppError> {
    let workarea = Workarea::detect();
    workarea.ensure()?;
    let store = Arc::new(Store::open(&workarea.db_path(), &workarea.backups_dir())?);
    let aborted = store.mark_running_audits_aborted().unwrap_or(0);
    let _ = store.mark_running_tasks_aborted();
    if aborted > 0 {
        workarea.log(&format!(
            "прервано незавершённых аудитов при старте: {aborted}"
        ));
    }

    let resource_dir = app.path().resource_dir().ok();
    // Встроенный Chromium: ресурс из поставки или системный Chrome.
    if let Some(root) = resource_dir.as_ref() {
        let browser_paths = [
            "resources/browser/chrome-headless-shell-mac-arm64/chrome-headless-shell",
            "resources/browser/chrome-headless-shell-mac-x64/chrome-headless-shell",
            "resources/browser/chrome-headless-shell-win64/chrome-headless-shell.exe",
            "resources/browser/chrome-headless-shell-linux64/chrome-headless-shell",
        ];
        for relative in browser_paths {
            let candidate = root.join(relative);
            let fallback = root.join(relative.trim_start_matches("resources/"));
            if candidate.is_file() {
                browser::set_browser_path(candidate);
                break;
            }
            if fallback.is_file() {
                browser::set_browser_path(fallback);
                break;
            }
        }
        for relative in [
            "resources/scrapling/scrapling-mcp",
            "resources/scrapling/scrapling-mcp.exe",
        ] {
            let candidate = root.join(relative);
            let fallback = root.join(relative.trim_start_matches("resources/"));
            if candidate.is_file() {
                mcp::set_scrapling_path(candidate);
                break;
            }
            if fallback.is_file() {
                mcp::set_scrapling_path(fallback);
                break;
            }
        }
        for candidate in [
            root.join("resources/scrapling/browsers"),
            root.join("scrapling/browsers"),
        ] {
            if candidate.is_dir() {
                mcp::set_scrapling_browsers_path(candidate);
                break;
            }
        }
        for candidate in [root.join("resources/lighthouse"), root.join("lighthouse")] {
            if candidate
                .join("node_modules/lighthouse/cli/index.js")
                .is_file()
            {
                lighthouse::set_lighthouse_dir(candidate);
                break;
            }
        }
    }
    if let Ok(settings) = workarea.load_settings() {
        if let Some(path) = settings.browser_path {
            let path = std::path::PathBuf::from(path);
            if path.is_file() {
                browser::set_browser_path(path);
            }
        }
    }

    match skills::sync_skills(&store, &workarea, resource_dir.as_deref()) {
        Ok(count) => workarea.log(&format!("синхронизировано скиллов: {count}")),
        Err(error) => workarea.log(&format!("ошибка синхронизации скиллов: {error}")),
    }

    Ok(AppState {
        workarea,
        store,
        mcp: Arc::new(McpManager::new()),
        audits: Arc::new(Mutex::new(HashMap::new())),
        tasks: Arc::new(Mutex::new(HashMap::new())),
    })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let state = init_state(app).map_err(|error| -> Box<dyn std::error::Error> {
                Box::new(std::io::Error::other(error.to_string()))
            })?;
            app.manage(state);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::open_external,
            commands::workspace_status,
            commands::settings_get,
            commands::settings_save,
            commands::models_list,
            commands::sessions_list,
            commands::session_get,
            commands::site_structure_preview,
            commands::session_create,
            commands::session_rename,
            commands::session_delete,
            commands::session_messages,
            commands::chat_send,
            commands::chat_cancel,
            commands::audit_start,
            commands::audit_cancel,
            commands::audits_list,
            commands::findings_list,
            commands::audit_findings,
            commands::export_findings,
            commands::finding_set_status,
            commands::documents_list,
            commands::document_upload,
            commands::document_save_as,
            commands::skills_list,
            commands::skill_set_enabled,
            commands::skill_save_command,
            commands::components_check,
            commands::default_dirs,
        ])
        .run(tauri::generate_context!())
        .expect("ошибка запуска SEO-S");
}
