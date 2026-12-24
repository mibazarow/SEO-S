use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::AppError;

pub const WORKAREA_NAME: &str = "SEO-S_WORKAREA";

#[derive(Debug, Clone)]
pub struct Workarea {
    root: PathBuf,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Secrets {
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub api_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub context_window: Option<u32>,
    #[serde(default = "default_compression")]
    pub compression_percent: u32,
    #[serde(default)]
    pub scrapling_path: Option<String>,
    #[serde(default)]
    pub browser_path: Option<String>,
    #[serde(default)]
    pub default_pdf_dir: Option<String>,
    #[serde(default = "default_sample")]
    pub sample_per_template: u32,
}

fn default_compression() -> u32 {
    80
}

fn default_sample() -> u32 {
    3
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            model: String::new(),
            context_window: None,
            compression_percent: default_compression(),
            scrapling_path: None,
            browser_path: None,
            default_pdf_dir: None,
            sample_per_template: default_sample(),
        }
    }
}

impl Workarea {
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn detect() -> Self {
        let root = match std::env::var("SEO_S_WORKAREA") {
            Ok(value) if !value.trim().is_empty() => PathBuf::from(value),
            _ => dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(WORKAREA_NAME),
        };
        Self { root }
    }

    pub fn ensure(&self) -> Result<(), AppError> {
        for dir in [
            self.root.clone(),
            self.config_dir(),
            self.data_dir(),
            self.skills_dir(),
            self.sessions_dir(),
            self.logs_dir(),
            self.root.join("backups"),
        ] {
            fs::create_dir_all(dir)?;
        }
        if !self.secrets_path().is_file() {
            self.save_secrets(&Secrets::default())?;
        }
        if !self.settings_path().is_file() {
            self.save_settings(&Settings::default())?;
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config_dir(&self) -> PathBuf {
        self.root.join("config")
    }

    pub fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }

    pub fn skills_dir(&self) -> PathBuf {
        self.root.join("skills")
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.root.join("backups")
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir().join("app.db")
    }

    pub fn secrets_path(&self) -> PathBuf {
        self.config_dir().join("secrets.json")
    }

    pub fn settings_path(&self) -> PathBuf {
        self.config_dir().join("settings.json")
    }

    pub fn session_dir(&self, session_id: i64) -> PathBuf {
        self.sessions_dir().join(format!("s-{session_id}"))
    }

    pub fn audit_dir(&self, session_id: i64, audit_id: i64) -> PathBuf {
        self.session_dir(session_id)
            .join("audits")
            .join(format!("a-{audit_id}"))
    }

    pub fn load_secrets(&self) -> Result<Secrets, AppError> {
        if !self.secrets_path().is_file() {
            return Ok(Secrets::default());
        }
        Ok(serde_json::from_str(&fs::read_to_string(
            self.secrets_path(),
        )?)?)
    }

    pub fn save_secrets(&self, secrets: &Secrets) -> Result<(), AppError> {
        write_private(
            &self.secrets_path(),
            &serde_json::to_string_pretty(secrets)?,
        )
    }

    pub fn load_settings(&self) -> Result<Settings, AppError> {
        if !self.settings_path().is_file() {
            return Ok(Settings::default());
        }
        Ok(serde_json::from_str(&fs::read_to_string(
            self.settings_path(),
        )?)?)
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<(), AppError> {
        fs::write(
            self.settings_path(),
            serde_json::to_string_pretty(settings)?,
        )?;
        Ok(())
    }

    pub fn log(&self, message: &str) {
        let path = self.logs_dir().join("app.log");
        let _ = fs::create_dir_all(self.logs_dir());
        let line = format!("{} {}\n", crate::store::now_iso(), message);
        use std::io::Write;
        if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

fn write_private(path: &Path, content: &str) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(windows)]
    {
        if let Ok(user) = std::env::var("USERNAME") {
            let _ = std::process::Command::new("icacls")
                .arg(path)
                .args(["/inheritance:r", "/grant:r"])
                .arg(format!("{user}:F"))
                .output();
        }
    }
    Ok(())
}
