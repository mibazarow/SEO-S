use serde::Serialize;

/// Ошибки движка; текст всегда можно показать пользователю.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("ошибка файла: {0}")]
    Io(#[from] std::io::Error),

    #[error("ошибка JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("ошибка базы данных: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("база данных повреждена: {0}")]
    DatabaseDamaged(String),

    #[error("{0}")]
    Http(String),

    #[error("{0}")]
    Llm(String),

    #[error("{0}")]
    Tool(String),

    #[error("{0}")]
    Protocol(String),

    #[error("{0}")]
    State(String),

    #[error("{0}")]
    Startup(String),

    #[error("операция отменена")]
    Cancelled,
}

impl Serialize for AppError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}
