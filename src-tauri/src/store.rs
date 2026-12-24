use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::AppError;

pub const SCHEMA_VERSION: i64 = 3;

const SESSION_SELECT: &str =
    "SELECT s.id, s.title, s.domain, s.start_url, s.created_at, s.updated_at,
    (SELECT status FROM audit a WHERE a.session_id = s.id ORDER BY a.id DESC LIMIT 1),
    (SELECT started_at FROM audit a WHERE a.session_id = s.id ORDER BY a.id DESC LIMIT 1),
    (SELECT COUNT(*) FROM finding f WHERE f.session_id = s.id AND f.status = 'open'),
    s.excluded_sections
 FROM session s";

pub fn now_iso() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: i64,
    pub title: String,
    pub domain: String,
    pub start_url: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub last_audit_status: Option<String>,
    #[serde(default)]
    pub last_audit_at: Option<String>,
    #[serde(default)]
    pub open_findings: i64,
    #[serde(default)]
    pub excluded_sections: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageRecord {
    pub id: i64,
    pub session_id: i64,
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub tool_calls: Option<String>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub attachments: Vec<DocumentRow>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRow {
    pub id: i64,
    pub session_id: i64,
    pub status: String,
    pub started_at: String,
    #[serde(default)]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub coverage: Option<Value>,
    #[serde(default)]
    pub summary: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditPageRow {
    pub id: i64,
    pub audit_id: i64,
    pub url: String,
    pub template: String,
    pub status_code: Option<i64>,
    pub content_type: Option<String>,
    pub rendered: bool,
    pub depth: i64,
    pub artifact_path: Option<String>,
    pub facts: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Finding {
    pub id: i64,
    pub session_id: i64,
    pub fingerprint: String,
    pub check_id: String,
    pub category: String,
    pub title: String,
    pub description: String,
    pub target: String,
    pub evidence: Value,
    pub recommendation: String,
    pub priority: String,
    pub assignees: Vec<String>,
    pub confidence: String,
    pub status: String,
    pub first_audit_id: Option<i64>,
    pub last_audit_id: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub run_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewFinding {
    pub fingerprint: String,
    pub check_id: String,
    pub category: String,
    pub title: String,
    pub description: String,
    pub target: String,
    pub evidence: Value,
    pub recommendation: String,
    pub priority: String,
    pub assignees: Vec<String>,
    #[serde(default = "default_confidence")]
    pub confidence: String,
}

fn default_confidence() -> String {
    "confirmed".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentRow {
    pub id: i64,
    pub session_id: i64,
    pub audit_id: Option<i64>,
    pub kind: String,
    pub format: String,
    pub title: String,
    pub path: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillRow {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub tags: String,
    pub when_to_use: String,
    pub instructions: String,
    pub enabled: bool,
    pub source: String,
    pub priority: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRow {
    pub id: i64,
    pub session_id: i64,
    pub kind: String,
    pub title: String,
    pub content: String,
    pub source: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRow {
    pub id: i64,
    pub audit_id: Option<i64>,
    pub session_id: Option<i64>,
    pub kind: String,
    pub path: String,
    pub size: i64,
    pub hash: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRow {
    pub id: i64,
    pub session_id: i64,
    pub status: String,
    pub kind: String,
    pub prompt: String,
    pub result: Option<String>,
    pub error: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditLogRow {
    pub id: i64,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub result: String,
    pub created_at: String,
}

pub struct Store {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Store")
    }
}

impl Store {
    pub fn open(path: &Path, backups_dir: &Path) -> Result<Self, AppError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;",
        )?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(AppError::Startup(format!(
                "схема базы новее приложения: v{version} > v{SCHEMA_VERSION}"
            )));
        }
        if version > 0 && version < SCHEMA_VERSION {
            let _ = std::fs::create_dir_all(backups_dir);
            let copy = backups_dir.join(format!("app-before-migration-v{version}.db"));
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
            let _ = std::fs::copy(path, copy);
        }
        migrate(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, AppError> {
        self.conn
            .lock()
            .map_err(|_| AppError::State("база данных заблокирована".into()))
    }

    pub fn schema_version(&self) -> Result<i64, AppError> {
        Ok(self
            .lock()?
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>, AppError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row("SELECT value FROM setting WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), AppError> {
        self.lock()?.execute(
            "INSERT INTO setting (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // --- сессии ---

    pub fn create_session(
        &self,
        title: &str,
        domain: &str,
        start_url: &str,
    ) -> Result<Session, AppError> {
        let now = now_iso();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO session (title, domain, start_url, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![title, domain, start_url, now, now],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.get_session(id)
    }

    pub fn get_session(&self, id: i64) -> Result<Session, AppError> {
        let conn = self.lock()?;
        let sql = format!("{SESSION_SELECT} WHERE s.id = ?1");
        conn.query_row(&sql, [id], map_session)
            .optional()?
            .ok_or_else(|| AppError::State(format!("сессия {id} не найдена")))
    }

    pub fn list_sessions(&self) -> Result<Vec<Session>, AppError> {
        let conn = self.lock()?;
        let sql = format!("{SESSION_SELECT} ORDER BY s.updated_at DESC, s.id DESC");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map([], map_session)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn set_session_excluded_sections(
        &self,
        id: i64,
        sections: &[String],
    ) -> Result<(), AppError> {
        let encoded = serde_json::to_string(sections)?;
        self.lock()?.execute(
            "UPDATE session SET excluded_sections = ?1, updated_at = ?2 WHERE id = ?3",
            params![encoded, now_iso(), id],
        )?;
        Ok(())
    }

    pub fn rename_session(&self, id: i64, title: &str) -> Result<Session, AppError> {
        let title = title.trim();
        if title.is_empty() {
            return Err(AppError::State(
                "название сессии не может быть пустым".into(),
            ));
        }
        self.lock()?.execute(
            "UPDATE session SET title = ?1, updated_at = ?2 WHERE id = ?3",
            params![title, now_iso(), id],
        )?;
        self.get_session(id)
    }

    pub fn update_session_start_url(&self, id: i64, start_url: &str) -> Result<(), AppError> {
        self.lock()?.execute(
            "UPDATE session SET start_url = ?1, updated_at = ?2 WHERE id = ?3",
            params![start_url, now_iso(), id],
        )?;
        Ok(())
    }

    pub fn touch_session(&self, id: i64) -> Result<(), AppError> {
        self.lock()?.execute(
            "UPDATE session SET updated_at = ?1 WHERE id = ?2",
            params![now_iso(), id],
        )?;
        Ok(())
    }

    pub fn delete_session(&self, id: i64) -> Result<(), AppError> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM message_document
             WHERE message_id IN (SELECT id FROM message WHERE session_id = ?1)
                OR document_id IN (SELECT id FROM document WHERE session_id = ?1)",
            [id],
        )?;
        conn.execute(
            "DELETE FROM finding_run WHERE finding_id IN (SELECT id FROM finding WHERE session_id = ?1)",
            [id],
        )?;
        for table in ["audit_page", "url_inventory"] {
            conn.execute(
                &format!("DELETE FROM {table} WHERE audit_id IN (SELECT id FROM audit WHERE session_id = ?1)"),
                [id],
            )?;
        }
        for table in [
            "finding",
            "document",
            "memory",
            "context_summary",
            "artifact",
            "task_event",
            "task",
            "audit",
            "message",
        ] {
            conn.execute(&format!("DELETE FROM {table} WHERE session_id = ?1"), [id])?;
        }
        conn.execute("DELETE FROM session WHERE id = ?1", [id])?;
        Ok(())
    }

    // --- сообщения ---

    #[allow(clippy::too_many_arguments)]
    pub fn add_message(
        &self,
        session_id: i64,
        role: &str,
        content: &str,
        tool_calls: Option<&str>,
        tool_call_id: Option<&str>,
        tool_name: Option<&str>,
        reasoning: Option<&str>,
    ) -> Result<MessageRecord, AppError> {
        let now = now_iso();
        let conn = self.lock()?;
        let exists: Option<i64> = conn
            .query_row(
                "SELECT id FROM session WHERE id = ?1",
                [session_id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(AppError::State(format!("сессия {session_id} не найдена")));
        }
        conn.execute(
            "INSERT INTO message (session_id, role, content, tool_calls, tool_call_id, tool_name, reasoning, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![session_id, role, content, tool_calls, tool_call_id, tool_name, reasoning, now],
        )?;
        let id = conn.last_insert_rowid();
        conn.execute(
            "UPDATE session SET updated_at = ?1 WHERE id = ?2",
            params![now, session_id],
        )?;
        drop(conn);
        self.get_message(id)
    }

    pub fn get_message(&self, id: i64) -> Result<MessageRecord, AppError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT id, session_id, role, content, tool_calls, tool_call_id, tool_name, reasoning, created_at
             FROM message WHERE id = ?1",
            [id],
            map_message,
        )
        .optional()?
        .ok_or_else(|| AppError::State(format!("сообщение {id} не найдено")))
    }

    pub fn recent_messages(
        &self,
        session_id: i64,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, AppError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, tool_calls, tool_call_id, tool_name, reasoning, created_at
             FROM message WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let mut rows = stmt
            .query_map(params![session_id, limit as i64], map_message)?
            .collect::<Result<Vec<_>, _>>()?;
        rows.reverse();
        Ok(rows)
    }

    pub fn messages_after(
        &self,
        session_id: i64,
        after_id: i64,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, AppError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, content, tool_calls, tool_call_id, tool_name, reasoning, created_at
             FROM message WHERE session_id = ?1 AND id > ?2 ORDER BY id ASC LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![session_id, after_id, limit as i64], map_message)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // --- аудиты ---

    pub fn create_audit(&self, session_id: i64) -> Result<AuditRow, AppError> {
        let now = now_iso();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO audit (session_id, status, started_at) VALUES (?1, 'running', ?2)",
            params![session_id, now],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.get_audit(id)
    }

    pub fn get_audit(&self, id: i64) -> Result<AuditRow, AppError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT id, session_id, status, started_at, finished_at, coverage_json, summary_json, error
             FROM audit WHERE id = ?1",
            [id],
            map_audit,
        )
        .optional()?
        .ok_or_else(|| AppError::State(format!("аудит {id} не найден")))
    }

    pub fn latest_audit(&self, session_id: i64) -> Result<Option<AuditRow>, AppError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT id, session_id, status, started_at, finished_at, coverage_json, summary_json, error
                 FROM audit WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
                [session_id],
                map_audit,
            )
            .optional()?)
    }

    pub fn list_audits(&self, session_id: i64) -> Result<Vec<AuditRow>, AppError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, status, started_at, finished_at, coverage_json, summary_json, error
             FROM audit WHERE session_id = ?1 ORDER BY id DESC",
        )?;
        let rows = stmt
            .query_map([session_id], map_audit)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn finish_audit(
        &self,
        id: i64,
        status: &str,
        coverage: Option<&Value>,
        summary: Option<&Value>,
        error: Option<&str>,
    ) -> Result<(), AppError> {
        let coverage_json = coverage.map(|value| value.to_string());
        let summary_json = summary.map(|value| value.to_string());
        self.lock()?.execute(
            "UPDATE audit SET status = ?1, finished_at = ?2, coverage_json = ?3, summary_json = ?4, error = ?5 WHERE id = ?6",
            params![status, now_iso(), coverage_json, summary_json, error, id],
        )?;
        Ok(())
    }

    pub fn mark_running_audits_aborted(&self) -> Result<usize, AppError> {
        let changed = self.lock()?.execute(
            "UPDATE audit SET status = 'aborted', finished_at = ?1, error = 'приложение было закрыто во время аудита'
             WHERE status = 'running'",
            [now_iso()],
        )?;
        Ok(changed)
    }

    pub fn mark_running_tasks_aborted(&self) -> Result<usize, AppError> {
        let changed = self.lock()?.execute(
            "UPDATE task SET status = 'error', error = 'приложение было закрыто во время задачи', finished_at = ?1
             WHERE status = 'running'",
            [now_iso()],
        )?;
        Ok(changed)
    }

    pub fn add_audit_page(&self, row: &AuditPageRow) -> Result<(), AppError> {
        self.lock()?.execute(
            "INSERT INTO audit_page (audit_id, url, template, status_code, content_type, rendered, depth, artifact_path, facts_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                row.audit_id,
                row.url,
                row.template,
                row.status_code,
                row.content_type,
                row.rendered as i64,
                row.depth,
                row.artifact_path,
                row.facts.to_string()
            ],
        )?;
        Ok(())
    }

    pub fn add_url_inventory(
        &self,
        audit_id: i64,
        url: &str,
        normalized: &str,
        template: &str,
        in_sitemap: bool,
        source: &str,
    ) -> Result<(), AppError> {
        self.lock()?.execute(
            "INSERT INTO url_inventory (audit_id, url, normalized_url, template, in_sitemap, source, last_seen)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![audit_id, url, normalized, template, in_sitemap as i64, source, now_iso()],
        )?;
        Ok(())
    }

    pub fn add_url_inventory_many(
        &self,
        audit_id: i64,
        rows: &[(String, String, String, bool, String)],
    ) -> Result<(), AppError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO url_inventory (audit_id, url, normalized_url, template, in_sitemap, source, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            let now = now_iso();
            for (url, normalized, template, in_sitemap, source) in rows {
                stmt.execute(params![
                    audit_id,
                    url,
                    normalized,
                    template,
                    *in_sitemap as i64,
                    source,
                    now
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_audit_pages(&self, audit_id: i64) -> Result<Vec<AuditPageRow>, AppError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, audit_id, url, template, status_code, content_type, rendered, depth, artifact_path, facts_json
             FROM audit_page WHERE audit_id = ?1 ORDER BY id",
        )?;
        let rows = stmt
            .query_map([audit_id], |row| {
                let facts_raw: Option<String> = row.get(9)?;
                Ok(AuditPageRow {
                    id: row.get(0)?,
                    audit_id: row.get(1)?,
                    url: row.get(2)?,
                    template: row.get(3)?,
                    status_code: row.get(4)?,
                    content_type: row.get(5)?,
                    rendered: row.get::<_, i64>(6)? != 0,
                    depth: row.get(7)?,
                    artifact_path: row.get(8)?,
                    facts: facts_raw
                        .and_then(|raw| serde_json::from_str(&raw).ok())
                        .unwrap_or(Value::Null),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // --- находки ---

    pub fn find_finding_by_fingerprint(
        &self,
        session_id: i64,
        fingerprint: &str,
    ) -> Result<Option<Finding>, AppError> {
        let conn = self.lock()?;
        let id: Option<i64> = conn
            .query_row(
                "SELECT id FROM finding WHERE session_id = ?1 AND fingerprint = ?2",
                params![session_id, fingerprint],
                |row| row.get(0),
            )
            .optional()?;
        drop(conn);
        match id {
            Some(id) => Ok(Some(self.get_finding(id)?)),
            None => Ok(None),
        }
    }

    pub fn get_finding(&self, id: i64) -> Result<Finding, AppError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT f.id, f.session_id, f.fingerprint, f.check_id, f.category, f.title, f.description,
                f.target, f.evidence_json, f.recommendation, f.priority, f.assignees_json,
                f.confidence, f.status, f.first_audit_id, f.last_audit_id, f.created_at, f.updated_at,
                (SELECT run_status FROM finding_run fr WHERE fr.finding_id = f.id ORDER BY fr.id DESC LIMIT 1)
             FROM finding f WHERE f.id = ?1",
            [id],
            map_finding,
        )
        .optional()?
        .ok_or_else(|| AppError::State(format!("находка {id} не найдена")))
    }

    pub fn insert_finding(
        &self,
        session_id: i64,
        audit_id: i64,
        finding: &NewFinding,
    ) -> Result<Finding, AppError> {
        let now = now_iso();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO finding (session_id, fingerprint, check_id, category, title, description, target,
                evidence_json, recommendation, priority, assignees_json, confidence, status,
                first_audit_id, last_audit_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'open', ?13, ?13, ?14, ?14)",
            params![
                session_id,
                finding.fingerprint,
                finding.check_id,
                finding.category,
                finding.title,
                finding.description,
                finding.target,
                finding.evidence.to_string(),
                finding.recommendation,
                finding.priority,
                serde_json::to_string(&finding.assignees)?,
                finding.confidence,
                audit_id,
                now
            ],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.get_finding(id)
    }

    pub fn update_finding_seen(
        &self,
        id: i64,
        audit_id: i64,
        finding: &NewFinding,
    ) -> Result<(), AppError> {
        self.lock()?.execute(
            "UPDATE finding SET title = ?1, description = ?2, target = ?3, evidence_json = ?4,
                recommendation = ?5, priority = ?6, assignees_json = ?7, confidence = ?8,
                last_audit_id = ?9, updated_at = ?10 WHERE id = ?11",
            params![
                finding.title,
                finding.description,
                finding.target,
                finding.evidence.to_string(),
                finding.recommendation,
                finding.priority,
                serde_json::to_string(&finding.assignees)?,
                finding.confidence,
                audit_id,
                now_iso(),
                id
            ],
        )?;
        Ok(())
    }

    pub fn set_finding_status(&self, id: i64, status: &str) -> Result<Finding, AppError> {
        if !matches!(status, "open" | "fixed" | "ignored") {
            return Err(AppError::State(format!(
                "недопустимый статус находки: {status}"
            )));
        }
        self.lock()?.execute(
            "UPDATE finding SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![status, now_iso(), id],
        )?;
        self.get_finding(id)
    }

    pub fn set_finding_run(
        &self,
        finding_id: i64,
        audit_id: i64,
        run_status: &str,
    ) -> Result<(), AppError> {
        self.lock()?.execute(
            "INSERT INTO finding_run (finding_id, audit_id, run_status) VALUES (?1, ?2, ?3)
             ON CONFLICT(finding_id, audit_id) DO UPDATE SET run_status = excluded.run_status",
            params![finding_id, audit_id, run_status],
        )?;
        Ok(())
    }

    pub fn list_findings(
        &self,
        session_id: i64,
        audit_id: Option<i64>,
        status: Option<&str>,
    ) -> Result<Vec<Finding>, AppError> {
        let conn = self.lock()?;
        let audit_id = match audit_id {
            Some(id) => Some(id),
            None => conn
                .query_row(
                    "SELECT id FROM audit WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
                    [session_id],
                    |row| row.get(0),
                )
                .optional()?,
        };
        let sql = "SELECT f.id, f.session_id, f.fingerprint, f.check_id, f.category, f.title, f.description,
                f.target, f.evidence_json, f.recommendation, f.priority, f.assignees_json,
                f.confidence, f.status, f.first_audit_id, f.last_audit_id, f.created_at, f.updated_at,
                CASE WHEN ?2 IS NULL THEN NULL ELSE
                    (SELECT run_status FROM finding_run fr WHERE fr.finding_id = f.id AND fr.audit_id = ?2 LIMIT 1)
                END
             FROM finding f WHERE f.session_id = ?1
                AND (?3 IS NULL OR f.status = ?3)
             ORDER BY CASE f.priority WHEN 'blocker' THEN 0 WHEN 'important' THEN 1 ELSE 2 END, f.id DESC";
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt
            .query_map(params![session_id, audit_id, status], map_finding)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn open_findings(&self, session_id: i64) -> Result<Vec<Finding>, AppError> {
        self.list_findings(session_id, None, Some("open"))
    }

    pub fn findings_for_run(&self, audit_id: i64) -> Result<Vec<Finding>, AppError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT f.id, f.session_id, f.fingerprint, f.check_id, f.category, f.title, f.description,
                f.target, f.evidence_json, f.recommendation, f.priority, f.assignees_json,
                f.confidence, f.status, f.first_audit_id, f.last_audit_id, f.created_at, f.updated_at,
                fr.run_status
             FROM finding f JOIN finding_run fr ON fr.finding_id = f.id
             WHERE fr.audit_id = ?1 ORDER BY f.id",
        )?;
        let rows = stmt
            .query_map([audit_id], map_finding)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // --- документы ---

    pub fn add_document(
        &self,
        session_id: i64,
        audit_id: Option<i64>,
        kind: &str,
        format: &str,
        title: &str,
        path: &str,
    ) -> Result<DocumentRow, AppError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO document (session_id, audit_id, kind, format, title, path, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![session_id, audit_id, kind, format, title, path, now_iso()],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.get_document(id)
    }

    pub fn add_uploaded_document(
        &self,
        session_id: i64,
        format: &str,
        title: &str,
        path: &str,
        extracted_text: &str,
    ) -> Result<DocumentRow, AppError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO document (session_id, audit_id, kind, format, title, path, created_at, extracted_text)
             VALUES (?1, NULL, 'upload', ?2, ?3, ?4, ?5, ?6)",
            params![
                session_id,
                format,
                title,
                path,
                now_iso(),
                extracted_text
            ],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.get_document(id)
    }

    pub fn get_document_text(&self, id: i64) -> Result<Option<String>, AppError> {
        Ok(self
            .lock()?
            .query_row(
                "SELECT extracted_text FROM document WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn attach_document(&self, message_id: i64, document_id: i64) -> Result<(), AppError> {
        self.lock()?.execute(
            "INSERT OR IGNORE INTO message_document (message_id, document_id) VALUES (?1, ?2)",
            params![message_id, document_id],
        )?;
        Ok(())
    }

    pub fn message_documents(&self, message_id: i64) -> Result<Vec<DocumentRow>, AppError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT d.id, d.session_id, d.audit_id, d.kind, d.format, d.title, d.path, d.created_at
             FROM document d JOIN message_document md ON md.document_id = d.id
             WHERE md.message_id = ?1 ORDER BY d.id",
        )?;
        let rows = stmt
            .query_map([message_id], map_document)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_document(&self, id: i64) -> Result<DocumentRow, AppError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT id, session_id, audit_id, kind, format, title, path, created_at FROM document WHERE id = ?1",
            [id],
            map_document,
        )
        .optional()?
        .ok_or_else(|| AppError::State(format!("документ {id} не найден")))
    }

    pub fn has_final_report(&self, session_id: i64, audit_id: i64) -> Result<bool, AppError> {
        let count: i64 = self.lock()?.query_row(
            "SELECT COUNT(*) FROM document WHERE session_id = ?1 AND audit_id = ?2
             AND kind = 'audit' AND format = 'pdf' AND title LIKE '%итоговый%'",
            params![session_id, audit_id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn list_documents(&self, session_id: i64) -> Result<Vec<DocumentRow>, AppError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, audit_id, kind, format, title, path, created_at
             FROM document WHERE session_id = ?1 ORDER BY id DESC",
        )?;
        let rows = stmt
            .query_map([session_id], map_document)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // --- скиллы ---

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_skill(
        &self,
        name: &str,
        description: &str,
        tags: &str,
        when_to_use: &str,
        instructions: &str,
        source: &str,
        priority: i64,
    ) -> Result<(), AppError> {
        self.lock()?.execute(
            "INSERT INTO skill (name, description, tags, when_to_use, instructions, enabled, source, priority, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7, ?8)
             ON CONFLICT(name) DO UPDATE SET description = excluded.description, tags = excluded.tags,
                when_to_use = excluded.when_to_use, instructions = excluded.instructions,
                source = excluded.source, priority = excluded.priority, updated_at = excluded.updated_at",
            params![name, description, tags, when_to_use, instructions, source, priority, now_iso()],
        )?;
        Ok(())
    }

    pub fn count_skills(&self) -> Result<i64, AppError> {
        Ok(self
            .lock()?
            .query_row("SELECT COUNT(*) FROM skill", [], |row| row.get(0))?)
    }

    pub fn list_skills(&self, enabled_only: bool) -> Result<Vec<SkillRow>, AppError> {
        let conn = self.lock()?;
        let sql = if enabled_only {
            "SELECT id, name, description, tags, when_to_use, instructions, enabled, source, priority, updated_at
             FROM skill WHERE enabled = 1 ORDER BY priority DESC, name"
        } else {
            "SELECT id, name, description, tags, when_to_use, instructions, enabled, source, priority, updated_at
             FROM skill ORDER BY priority DESC, name"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt
            .query_map([], map_skill)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn search_skills(&self, query: &str, limit: usize) -> Result<Vec<SkillRow>, AppError> {
        let conn = self.lock()?;
        let like = format!("%{}%", query.trim().to_lowercase());
        let mut stmt = conn.prepare(
            "SELECT id, name, description, tags, when_to_use, instructions, enabled, source, priority, updated_at
             FROM skill WHERE enabled = 1 AND (
                lower(name) LIKE ?1 OR lower(description) LIKE ?1 OR lower(tags) LIKE ?1
                OR lower(when_to_use) LIKE ?1 OR lower(instructions) LIKE ?1
             ) ORDER BY priority DESC, name LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![like, limit as i64], map_skill)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_skill_by_name(&self, name: &str) -> Result<Option<SkillRow>, AppError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT id, name, description, tags, when_to_use, instructions, enabled, source, priority, updated_at
                 FROM skill WHERE name = ?1",
                [name],
                map_skill,
            )
            .optional()?)
    }

    pub fn set_skill_enabled(&self, id: i64, enabled: bool) -> Result<(), AppError> {
        self.lock()?.execute(
            "UPDATE skill SET enabled = ?1, updated_at = ?2 WHERE id = ?3",
            params![enabled as i64, now_iso(), id],
        )?;
        Ok(())
    }

    pub fn delete_skill(&self, id: i64) -> Result<(), AppError> {
        self.lock()?
            .execute("DELETE FROM skill WHERE id = ?1", [id])?;
        Ok(())
    }

    // --- память ---

    pub fn add_memory(
        &self,
        session_id: i64,
        kind: &str,
        title: &str,
        content: &str,
        source: &str,
    ) -> Result<MemoryRow, AppError> {
        let now = now_iso();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO memory (session_id, kind, title, content, source, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![session_id, kind, title, content, source, now],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        let conn = self.lock()?;
        Ok(conn.query_row(
            "SELECT id, session_id, kind, title, content, source, updated_at FROM memory WHERE id = ?1",
            [id],
            map_memory,
        )?)
    }

    pub fn list_memory(&self, session_id: i64) -> Result<Vec<MemoryRow>, AppError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, kind, title, content, source, updated_at
             FROM memory WHERE session_id = ?1 ORDER BY id DESC",
        )?;
        let rows = stmt
            .query_map([session_id], map_memory)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn search_memory(
        &self,
        session_id: i64,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryRow>, AppError> {
        let conn = self.lock()?;
        let like = format!("%{}%", query.trim().to_lowercase());
        let mut stmt = conn.prepare(
            "SELECT id, session_id, kind, title, content, source, updated_at
             FROM memory WHERE session_id = ?1 AND (lower(title) LIKE ?2 OR lower(content) LIKE ?2)
             ORDER BY id DESC LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![session_id, like, limit as i64], map_memory)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // --- артефакты ---

    pub fn add_artifact(
        &self,
        audit_id: Option<i64>,
        session_id: Option<i64>,
        kind: &str,
        path: &str,
        size: i64,
        hash: Option<&str>,
    ) -> Result<ArtifactRow, AppError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO artifact (audit_id, session_id, kind, path, size, hash, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![audit_id, session_id, kind, path, size, hash, now_iso()],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        let conn = self.lock()?;
        Ok(conn.query_row(
            "SELECT id, audit_id, session_id, kind, path, size, hash, created_at FROM artifact WHERE id = ?1",
            [id],
            map_artifact,
        )?)
    }

    pub fn get_artifact(&self, id: i64) -> Result<ArtifactRow, AppError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT id, audit_id, session_id, kind, path, size, hash, created_at FROM artifact WHERE id = ?1",
            [id],
            map_artifact,
        )
        .optional()?
        .ok_or_else(|| AppError::State(format!("артефакт {id} не найден")))
    }

    pub fn search_artifacts(
        &self,
        session_id: i64,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ArtifactRow>, AppError> {
        let conn = self.lock()?;
        let like = format!("%{}%", query.trim().to_lowercase());
        let mut stmt = conn.prepare(
            "SELECT id, audit_id, session_id, kind, path, size, hash, created_at FROM artifact
             WHERE session_id = ?1 AND (lower(kind) LIKE ?2 OR lower(path) LIKE ?2)
             ORDER BY id DESC LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![session_id, like, limit as i64], map_artifact)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // --- сводки контекста ---

    pub fn save_summary(
        &self,
        session_id: i64,
        summary_json: &str,
        up_to_message_id: i64,
        source_hash: &str,
    ) -> Result<(), AppError> {
        self.lock()?.execute(
            "INSERT INTO context_summary (session_id, summary_json, up_to_message_id, source_hash, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![session_id, summary_json, up_to_message_id, source_hash, now_iso()],
        )?;
        Ok(())
    }

    pub fn latest_summary(&self, session_id: i64) -> Result<Option<(String, i64)>, AppError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT summary_json, up_to_message_id FROM context_summary
                 WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
                [session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    // --- задачи и журнал ---

    pub fn create_task(
        &self,
        session_id: i64,
        kind: &str,
        prompt: &str,
    ) -> Result<TaskRow, AppError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO task (session_id, status, kind, prompt, started_at) VALUES (?1, 'running', ?2, ?3, ?4)",
            params![session_id, kind, prompt, now_iso()],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        let conn = self.lock()?;
        Ok(conn.query_row(
            "SELECT id, session_id, status, kind, prompt, result, error, started_at, finished_at FROM task WHERE id = ?1",
            [id],
            map_task,
        )?)
    }

    pub fn finish_task(
        &self,
        id: i64,
        status: &str,
        result: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), AppError> {
        self.lock()?.execute(
            "UPDATE task SET status = ?1, result = ?2, error = ?3, finished_at = ?4 WHERE id = ?5",
            params![status, result, error, now_iso(), id],
        )?;
        Ok(())
    }

    pub fn add_task_event(
        &self,
        task_id: i64,
        session_id: i64,
        kind: &str,
        payload: &Value,
    ) -> Result<(), AppError> {
        self.lock()?.execute(
            "INSERT INTO task_event (task_id, session_id, type, payload, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![task_id, session_id, kind, payload.to_string(), now_iso()],
        )?;
        Ok(())
    }

    pub fn log_action(
        &self,
        actor: &str,
        action: &str,
        target: &str,
        result: &str,
    ) -> Result<(), AppError> {
        self.lock()?.execute(
            "INSERT INTO audit_log (actor, action, target, result, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![actor, action, target, result, now_iso()],
        )?;
        Ok(())
    }

    pub fn list_audit_log(&self, limit: usize) -> Result<Vec<AuditLogRow>, AppError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, actor, action, target, result, created_at FROM audit_log ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map([limit as i64], |row| {
                Ok(AuditLogRow {
                    id: row.get(0)?,
                    actor: row.get(1)?,
                    action: row.get(2)?,
                    target: row.get(3)?,
                    result: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

fn migrate(conn: &mut Connection) -> Result<(), AppError> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE setting (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE session (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                title TEXT NOT NULL, domain TEXT NOT NULL, start_url TEXT NOT NULL,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE message (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id INTEGER NOT NULL, role TEXT NOT NULL, content TEXT NOT NULL DEFAULT '',
                tool_calls TEXT, tool_call_id TEXT, tool_name TEXT, reasoning TEXT,
                created_at TEXT NOT NULL
             );
             CREATE INDEX idx_message_session ON message(session_id, id);
             CREATE TABLE audit (
                id INTEGER PRIMARY KEY AUTOINCREMENT, session_id INTEGER NOT NULL,
                status TEXT NOT NULL, started_at TEXT NOT NULL, finished_at TEXT,
                coverage_json TEXT, summary_json TEXT, error TEXT
             );
             CREATE INDEX idx_audit_session ON audit(session_id, id);
             CREATE TABLE audit_page (
                id INTEGER PRIMARY KEY AUTOINCREMENT, audit_id INTEGER NOT NULL,
                url TEXT NOT NULL, template TEXT NOT NULL DEFAULT '', status_code INTEGER,
                content_type TEXT, rendered INTEGER NOT NULL DEFAULT 0,
                depth INTEGER NOT NULL DEFAULT 0, artifact_path TEXT, facts_json TEXT
             );
             CREATE INDEX idx_audit_page_audit ON audit_page(audit_id);
             CREATE TABLE url_inventory (
                id INTEGER PRIMARY KEY AUTOINCREMENT, audit_id INTEGER NOT NULL,
                url TEXT NOT NULL, normalized_url TEXT NOT NULL, template TEXT NOT NULL DEFAULT '',
                in_sitemap INTEGER NOT NULL DEFAULT 0, source TEXT NOT NULL DEFAULT '',
                last_seen TEXT NOT NULL
             );
             CREATE INDEX idx_url_inventory_audit ON url_inventory(audit_id, template);
             CREATE TABLE finding (
                id INTEGER PRIMARY KEY AUTOINCREMENT, session_id INTEGER NOT NULL,
                fingerprint TEXT NOT NULL, check_id TEXT NOT NULL, category TEXT NOT NULL,
                title TEXT NOT NULL, description TEXT NOT NULL, target TEXT NOT NULL DEFAULT '',
                evidence_json TEXT NOT NULL DEFAULT '{}', recommendation TEXT NOT NULL DEFAULT '',
                priority TEXT NOT NULL DEFAULT 'important', assignees_json TEXT NOT NULL DEFAULT '[]',
                confidence TEXT NOT NULL DEFAULT 'confirmed', status TEXT NOT NULL DEFAULT 'open',
                first_audit_id INTEGER, last_audit_id INTEGER,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
                UNIQUE(session_id, fingerprint)
             );
             CREATE INDEX idx_finding_session ON finding(session_id, status, priority);
             CREATE TABLE finding_run (
                id INTEGER PRIMARY KEY AUTOINCREMENT, finding_id INTEGER NOT NULL,
                audit_id INTEGER NOT NULL, run_status TEXT NOT NULL,
                UNIQUE(finding_id, audit_id)
             );
             CREATE TABLE document (
                id INTEGER PRIMARY KEY AUTOINCREMENT, session_id INTEGER NOT NULL,
                audit_id INTEGER, kind TEXT NOT NULL, format TEXT NOT NULL DEFAULT 'pdf',
                title TEXT NOT NULL, path TEXT NOT NULL, created_at TEXT NOT NULL
             );
             CREATE TABLE skill (
                id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE,
                description TEXT NOT NULL DEFAULT '', tags TEXT NOT NULL DEFAULT '',
                when_to_use TEXT NOT NULL DEFAULT '', instructions TEXT NOT NULL DEFAULT '',
                enabled INTEGER NOT NULL DEFAULT 1, source TEXT NOT NULL DEFAULT '',
                priority INTEGER NOT NULL DEFAULT 0, updated_at TEXT NOT NULL
             );
             CREATE TABLE memory (
                id INTEGER PRIMARY KEY AUTOINCREMENT, session_id INTEGER NOT NULL,
                kind TEXT NOT NULL DEFAULT 'fact', title TEXT NOT NULL DEFAULT '',
                content TEXT NOT NULL, source TEXT NOT NULL DEFAULT '', updated_at TEXT NOT NULL
             );
             CREATE TABLE artifact (
                id INTEGER PRIMARY KEY AUTOINCREMENT, audit_id INTEGER, session_id INTEGER,
                kind TEXT NOT NULL, path TEXT NOT NULL, size INTEGER NOT NULL DEFAULT 0,
                hash TEXT, created_at TEXT NOT NULL
             );
             CREATE TABLE context_summary (
                id INTEGER PRIMARY KEY AUTOINCREMENT, session_id INTEGER NOT NULL,
                summary_json TEXT NOT NULL, up_to_message_id INTEGER NOT NULL,
                source_hash TEXT, created_at TEXT NOT NULL
             );
             CREATE TABLE task (
                id INTEGER PRIMARY KEY AUTOINCREMENT, session_id INTEGER NOT NULL,
                status TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'chat', prompt TEXT NOT NULL DEFAULT '',
                result TEXT, error TEXT, started_at TEXT NOT NULL, finished_at TEXT
             );
             CREATE TABLE task_event (
                id INTEGER PRIMARY KEY AUTOINCREMENT, task_id INTEGER NOT NULL,
                session_id INTEGER NOT NULL, type TEXT NOT NULL, payload TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL
             );
             CREATE TABLE audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT, actor TEXT NOT NULL, action TEXT NOT NULL,
                target TEXT NOT NULL DEFAULT '', result TEXT NOT NULL DEFAULT '', created_at TEXT NOT NULL
             );
             PRAGMA user_version = 1;",
        )?;
        tx.commit()?;
    }
    if version < 2 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "ALTER TABLE document ADD COLUMN extracted_text TEXT;
             CREATE TABLE message_document (
                message_id INTEGER NOT NULL, document_id INTEGER NOT NULL,
                PRIMARY KEY (message_id, document_id)
             );
             CREATE INDEX idx_message_document_message ON message_document(message_id);
             PRAGMA user_version = 2;",
        )?;
        tx.commit()?;
    }
    if version < 3 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "ALTER TABLE session ADD COLUMN excluded_sections TEXT NOT NULL DEFAULT '[]';
             PRAGMA user_version = 3;",
        )?;
        tx.commit()?;
    }
    Ok(())
}

fn map_session(row: &Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: row.get(0)?,
        title: row.get(1)?,
        domain: row.get(2)?,
        start_url: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
        last_audit_status: row.get(6)?,
        last_audit_at: row.get(7)?,
        open_findings: row.get(8)?,
        excluded_sections: row
            .get::<_, Option<String>>(9)?
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default(),
    })
}

fn map_message(row: &Row<'_>) -> rusqlite::Result<MessageRecord> {
    Ok(MessageRecord {
        id: row.get(0)?,
        session_id: row.get(1)?,
        role: row.get(2)?,
        content: row.get(3)?,
        tool_calls: row.get(4)?,
        tool_call_id: row.get(5)?,
        tool_name: row.get(6)?,
        reasoning: row.get(7)?,
        attachments: Vec::new(),
        created_at: row.get(8)?,
    })
}

fn map_audit(row: &Row<'_>) -> rusqlite::Result<AuditRow> {
    let coverage_raw: Option<String> = row.get(5)?;
    let summary_raw: Option<String> = row.get(6)?;
    Ok(AuditRow {
        id: row.get(0)?,
        session_id: row.get(1)?,
        status: row.get(2)?,
        started_at: row.get(3)?,
        finished_at: row.get(4)?,
        coverage: coverage_raw.and_then(|raw| serde_json::from_str(&raw).ok()),
        summary: summary_raw.and_then(|raw| serde_json::from_str(&raw).ok()),
        error: row.get(7)?,
    })
}

fn map_finding(row: &Row<'_>) -> rusqlite::Result<Finding> {
    let evidence_raw: Option<String> = row.get(8)?;
    let assignees_raw: Option<String> = row.get(11)?;
    Ok(Finding {
        id: row.get(0)?,
        session_id: row.get(1)?,
        fingerprint: row.get(2)?,
        check_id: row.get(3)?,
        category: row.get(4)?,
        title: row.get(5)?,
        description: row.get(6)?,
        target: row.get(7)?,
        evidence: evidence_raw
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or(Value::Null),
        recommendation: row.get(9)?,
        priority: row.get(10)?,
        assignees: assignees_raw
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default(),
        confidence: row.get(12)?,
        status: row.get(13)?,
        first_audit_id: row.get(14)?,
        last_audit_id: row.get(15)?,
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
        run_status: row.get(18)?,
    })
}

fn map_document(row: &Row<'_>) -> rusqlite::Result<DocumentRow> {
    Ok(DocumentRow {
        id: row.get(0)?,
        session_id: row.get(1)?,
        audit_id: row.get(2)?,
        kind: row.get(3)?,
        format: row.get(4)?,
        title: row.get(5)?,
        path: row.get(6)?,
        created_at: row.get(7)?,
    })
}

fn map_skill(row: &Row<'_>) -> rusqlite::Result<SkillRow> {
    Ok(SkillRow {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        tags: row.get(3)?,
        when_to_use: row.get(4)?,
        instructions: row.get(5)?,
        enabled: row.get::<_, i64>(6)? != 0,
        source: row.get(7)?,
        priority: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

fn map_memory(row: &Row<'_>) -> rusqlite::Result<MemoryRow> {
    Ok(MemoryRow {
        id: row.get(0)?,
        session_id: row.get(1)?,
        kind: row.get(2)?,
        title: row.get(3)?,
        content: row.get(4)?,
        source: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

fn map_artifact(row: &Row<'_>) -> rusqlite::Result<ArtifactRow> {
    Ok(ArtifactRow {
        id: row.get(0)?,
        audit_id: row.get(1)?,
        session_id: row.get(2)?,
        kind: row.get(3)?,
        path: row.get(4)?,
        size: row.get(5)?,
        hash: row.get(6)?,
        created_at: row.get(7)?,
    })
}

fn map_task(row: &Row<'_>) -> rusqlite::Result<TaskRow> {
    Ok(TaskRow {
        id: row.get(0)?,
        session_id: row.get(1)?,
        status: row.get(2)?,
        kind: row.get(3)?,
        prompt: row.get(4)?,
        result: row.get(5)?,
        error: row.get(6)?,
        started_at: row.get(7)?,
        finished_at: row.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (Store, std::path::PathBuf) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "seo-s-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (
            Store::open(&dir.join("app.db"), &dir.join("backups")).unwrap(),
            dir,
        )
    }

    #[test]
    fn sessions_findings_and_runs_roundtrip() {
        let (store, dir) = temp_store();
        let session = store
            .create_session("example.com", "example.com", "https://example.com")
            .unwrap();
        assert!(session.excluded_sections.is_empty());
        store
            .set_session_excluded_sections(session.id, &["/catalog".into()])
            .unwrap();
        assert_eq!(
            store.get_session(session.id).unwrap().excluded_sections,
            vec!["/catalog".to_string()]
        );
        let audit = store.create_audit(session.id).unwrap();
        let finding = NewFinding {
            fingerprint: "meta:dup:/product/*".into(),
            check_id: "meta_duplicate_title".into(),
            category: "meta".into(),
            title: "Дубли title".into(),
            description: "Одинаковые title".into(),
            target: "/product/*".into(),
            evidence: serde_json::json!({"count": 10}),
            recommendation: "Сделать уникальные".into(),
            priority: "important".into(),
            assignees: vec!["copywriter".into(), "programmer".into()],
            confidence: "confirmed".into(),
        };
        let saved = store
            .insert_finding(session.id, audit.id, &finding)
            .unwrap();
        store.set_finding_run(saved.id, audit.id, "new").unwrap();
        let listed = store
            .list_findings(session.id, Some(audit.id), None)
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].assignees.len(), 2);
        assert_eq!(listed[0].run_status.as_deref(), Some("new"));
        store.set_finding_status(saved.id, "ignored").unwrap();
        assert_eq!(
            store.list_findings(session.id, None, None).unwrap()[0].status,
            "ignored"
        );
        let docs = store
            .add_document(
                session.id,
                Some(audit.id),
                "audit",
                "pdf",
                "Отчёт",
                "/tmp/a.pdf",
            )
            .unwrap();
        assert_eq!(store.list_documents(session.id).unwrap()[0].id, docs.id);
        store.delete_session(session.id).unwrap();
        assert!(store.list_sessions().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_v1_database_to_attachments() {
        let dir = std::env::temp_dir().join(format!(
            "seo-s-migrate-test-{}-{}",
            std::process::id(),
            now_iso().replace(':', "-")
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("app.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE document (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, session_id INTEGER NOT NULL,
                    audit_id INTEGER, kind TEXT NOT NULL, format TEXT NOT NULL DEFAULT 'pdf',
                    title TEXT NOT NULL, path TEXT NOT NULL, created_at TEXT NOT NULL
                 );
                 CREATE TABLE session (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    title TEXT NOT NULL, domain TEXT NOT NULL, start_url TEXT NOT NULL,
                    created_at TEXT NOT NULL, updated_at TEXT NOT NULL
                 );
                 CREATE TABLE message (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, session_id INTEGER NOT NULL,
                    role TEXT NOT NULL, content TEXT NOT NULL DEFAULT '',
                    tool_calls TEXT, tool_call_id TEXT, tool_name TEXT, reasoning TEXT,
                    created_at TEXT NOT NULL
                 );
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let store = Store::open(&db, &dir.join("backups")).unwrap();
        assert_eq!(store.schema_version().unwrap(), 3);
        let doc = store
            .add_uploaded_document(1, "txt", "a.txt", "/tmp/a.txt", "текст")
            .unwrap();
        assert_eq!(doc.kind, "upload");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn uploads_attach_to_multiple_messages() {
        let (store, dir) = temp_store();
        let session = store
            .create_session("example.com", "example.com", "https://example.com")
            .unwrap();
        let doc = store
            .add_uploaded_document(
                session.id,
                "pdf",
                "audit.pdf",
                "/tmp/audit.pdf",
                "готовый текст",
            )
            .unwrap();
        assert_eq!(
            store.get_document_text(doc.id).unwrap().as_deref(),
            Some("готовый текст")
        );
        let first = store
            .add_message(session.id, "user", "разбери", None, None, None, None)
            .unwrap();
        let second = store
            .add_message(session.id, "assistant", "вот файл", None, None, None, None)
            .unwrap();
        store.attach_document(first.id, doc.id).unwrap();
        store.attach_document(second.id, doc.id).unwrap();
        assert_eq!(store.message_documents(first.id).unwrap().len(), 1);
        assert_eq!(store.message_documents(second.id).unwrap()[0].id, doc.id);
        store.delete_session(session.id).unwrap();
        assert!(store.list_sessions().unwrap().is_empty());
        assert!(store
            .add_message(
                session.id,
                "assistant",
                "осиротевшее",
                None,
                None,
                None,
                None
            )
            .is_err());
        assert!(store.recent_messages(session.id, 10).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
