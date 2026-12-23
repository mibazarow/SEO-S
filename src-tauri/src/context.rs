use std::cmp::Reverse;

use serde::Serialize;

use crate::error::AppError;

/// Секции контекста в порядке стабильного префикса. Порядок не зависит от
/// значений данных, чтобы одинаковый вход давал одинаковую сборку.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionKind {
    Rules,
    Capabilities,
    Skills,
    TaskContract,
    UserRequest,
    RecentToolCycles,
    Summary,
    Memory,
    SiteMap,
    Sources,
}

impl SectionKind {
    fn order(self) -> u8 {
        match self {
            Self::Rules => 0,
            Self::Capabilities => 1,
            Self::Skills => 2,
            Self::TaskContract => 3,
            Self::UserRequest => 4,
            Self::RecentToolCycles => 5,
            Self::Summary => 6,
            Self::Memory => 7,
            Self::SiteMap => 8,
            Self::Sources => 9,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rules => "rules",
            Self::Capabilities => "capabilities",
            Self::Skills => "skills",
            Self::TaskContract => "task_contract",
            Self::UserRequest => "user_request",
            Self::RecentToolCycles => "recent_tool_cycles",
            Self::Summary => "summary",
            Self::Memory => "memory",
            Self::SiteMap => "site_map",
            Self::Sources => "sources",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextSection {
    pub kind: SectionKind,
    pub title: String,
    pub content: String,
    /// Защищённые секции не вытесняются бюджетом: правила, задача и запреты.
    pub protected: bool,
    pub priority: u8,
    pub source_id: String,
    pub source_version: Option<String>,
}

impl ContextSection {
    pub fn new(
        kind: SectionKind,
        title: impl Into<String>,
        content: impl Into<String>,
        protected: bool,
        priority: u8,
    ) -> Self {
        Self {
            kind,
            title: title.into(),
            content: content.into(),
            protected,
            priority,
            source_id: kind.as_str().to_string(),
            source_version: None,
        }
    }

    pub fn source(mut self, source_id: impl Into<String>, version: Option<String>) -> Self {
        self.source_id = source_id.into();
        self.source_version = version;
        self
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct ContextBudget {
    pub model_window: u32,
    pub reserve_output: u32,
    pub protocol_margin: u32,
}

impl ContextBudget {
    pub fn effective(self) -> Result<u32, AppError> {
        let reserved = self.reserve_output + self.protocol_margin;
        if self.model_window == 0 || reserved >= self.model_window {
            return Err(AppError::Protocol(format!(
                "бюджет контекста некорректен: окно {}, резерв {}",
                self.model_window, reserved
            )));
        }
        Ok(self.model_window - reserved)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ManifestEntry {
    pub source_id: String,
    pub kind: SectionKind,
    pub title: String,
    pub version: Option<String>,
    pub estimated_tokens: u32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextManifest {
    pub model_window: u32,
    pub effective_window: u32,
    pub reserve_output: u32,
    pub protocol_margin: u32,
    pub estimated_tokens: u32,
    pub included: Vec<ManifestEntry>,
    pub excluded: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextBundle {
    pub sections: Vec<ContextSection>,
    pub manifest: ContextManifest,
    pub estimated_tokens: u32,
}

impl ContextBundle {
    pub fn render(&self) -> String {
        let mut out = String::new();
        for section in &self.sections {
            out.push_str("## ");
            out.push_str(&section.title);
            out.push('\n');
            out.push_str(&section.content);
            out.push_str("\n\n");
        }
        out
    }
}

/// Взвешенная оценка токенов по классам символов. Калибровка HARNESS:
/// латиница/цифры ~3.6 символа на токен, пробелы ~4, пунктуация ~2.8,
/// кириллица и другие широкие символы ~2.1. Округление вверх: лучше сжать
/// чуть раньше, чем получить отказ провайдера по окну.
pub fn estimate_tokens(text: &str) -> u32 {
    let mut word = 0u32;
    let mut space = 0u32;
    let mut punctuation = 0u32;
    let mut wide = 0u32;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            word += 1;
        } else if ch.is_ascii_whitespace() {
            space += 1;
        } else if ch.is_ascii() {
            punctuation += 1;
        } else {
            wide += 1;
        }
    }
    let estimate = f64::from(word) / 3.6
        + f64::from(space) / 4.0
        + f64::from(punctuation) / 2.8
        + f64::from(wide) / 2.1;
    estimate.ceil().max(1.0) as u32
}

/// Собирает контекст в бюджет всего запроса. Защищённое ядро не обрезается
/// молча: при нехватке места возвращается явная ошибка с предложением.
pub fn compile(
    mut sections: Vec<ContextSection>,
    budget: ContextBudget,
) -> Result<ContextBundle, AppError> {
    let effective = budget.effective()?;
    sections.sort_by_key(|section| (section.kind.order(), Reverse(section.priority)));

    let protected_total: u32 = sections
        .iter()
        .filter(|section| section.protected)
        .map(section_tokens)
        .sum();
    if protected_total > effective {
        return Err(AppError::Protocol(format!(
            "защищённые правила и контракт задачи не помещаются в окно: нужно {protected_total} токенов, доступно {effective}. Выберите модель с большим окном или разделите задачу."
        )));
    }

    let mut remaining = effective;
    let mut included = Vec::new();
    let mut excluded = Vec::new();
    let mut selected = Vec::new();

    for section in sections {
        let tokens = section_tokens(&section);
        let entry = ManifestEntry {
            source_id: section.source_id.clone(),
            kind: section.kind,
            title: section.title.clone(),
            version: section.source_version.clone(),
            estimated_tokens: tokens,
            reason: String::new(),
        };
        if section.protected {
            remaining -= tokens;
            selected.push(section);
            included.push(ManifestEntry {
                reason: "защищённая секция".into(),
                ..entry
            });
        } else if tokens <= remaining {
            remaining -= tokens;
            selected.push(section);
            included.push(ManifestEntry {
                reason: format!("приоритет {}", entry.kind.as_str()),
                ..entry
            });
        } else {
            excluded.push(ManifestEntry {
                reason: "не помещается в бюджет запроса".into(),
                ..entry
            });
        }
    }

    let estimated_tokens = included.iter().map(|entry| entry.estimated_tokens).sum();
    Ok(ContextBundle {
        sections: selected,
        manifest: ContextManifest {
            model_window: budget.model_window,
            effective_window: effective,
            reserve_output: budget.reserve_output,
            protocol_margin: budget.protocol_margin,
            estimated_tokens,
            included,
            excluded,
        },
        estimated_tokens,
    })
}

fn section_tokens(section: &ContextSection) -> u32 {
    estimate_tokens(&section.title) + estimate_tokens(&section.content) + 8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(
        kind: SectionKind,
        title: &str,
        content: &str,
        protected: bool,
        priority: u8,
    ) -> ContextSection {
        ContextSection::new(kind, title, content, protected, priority)
    }

    fn budget(window: u32) -> ContextBudget {
        ContextBudget {
            model_window: window,
            reserve_output: 100,
            protocol_margin: 50,
        }
    }

    #[test]
    fn russian_text_costs_more_than_ascii_of_same_length() {
        assert!(estimate_tokens("абвгдежзий") > estimate_tokens("abcdefghij"));
    }

    #[test]
    fn protected_sections_survive_small_window() {
        let sections = vec![
            section(
                SectionKind::Rules,
                "Правила",
                "bitrix только читать",
                true,
                100,
            ),
            section(
                SectionKind::TaskContract,
                "Задача",
                "кнопки жёлтые",
                true,
                100,
            ),
            section(
                SectionKind::Memory,
                "Память",
                &"факт ".repeat(500),
                false,
                10,
            ),
        ];
        let compiled = compile(sections, budget(600)).expect("compiled");
        assert_eq!(compiled.sections.len(), 2);
        assert_eq!(compiled.manifest.excluded.len(), 1);
        assert!(compiled
            .manifest
            .included
            .iter()
            .any(|entry| entry.kind == SectionKind::Rules));
        assert!(compiled
            .manifest
            .excluded
            .iter()
            .any(|entry| entry.kind == SectionKind::Memory));
    }

    #[test]
    fn protected_overflow_is_an_error_not_silent_truncation() {
        let sections = vec![section(
            SectionKind::Rules,
            "Правила",
            &"важное правило ".repeat(2000),
            true,
            100,
        )];
        let error = compile(sections, budget(500)).expect_err("must not truncate");
        assert!(error.to_string().contains("разделите задачу"));
    }

    #[test]
    fn identical_input_gives_identical_order() {
        let build = || {
            vec![
                section(SectionKind::Memory, "Память", "факт", false, 5),
                section(SectionKind::Rules, "Правила", "правило", true, 10),
                section(SectionKind::TaskContract, "Задача", "цель", true, 10),
                section(SectionKind::Sources, "Источники", "страница", false, 1),
            ]
        };
        let first = compile(build(), budget(2000)).expect("first");
        let second = compile(build(), budget(2000)).expect("second");
        let order = |bundle: &ContextBundle| {
            bundle
                .sections
                .iter()
                .map(|section| section.kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&first), order(&second));
        assert_eq!(
            order(&first),
            vec![
                SectionKind::Rules,
                SectionKind::TaskContract,
                SectionKind::Memory,
                SectionKind::Sources
            ]
        );
    }

    #[test]
    fn invalid_budget_is_rejected() {
        let budget = ContextBudget {
            model_window: 100,
            reserve_output: 80,
            protocol_margin: 20,
        };
        assert!(budget.effective().is_err());
    }
}
