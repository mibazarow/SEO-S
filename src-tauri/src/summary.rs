use serde::{Deserialize, Serialize};

use crate::error::AppError;

/// Откуда взято утверждение в сводке. Текст со страницы не может стать
/// решением: происхождение фиксируется и проверяется.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactOrigin {
    Owner,
    Tool,
    Agent,
    External,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SummaryFact {
    pub text: String,
    pub origin: FactOrigin,
    #[serde(default)]
    pub source_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructuredSummary {
    pub template_version: String,
    pub model: String,
    pub goal: String,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub decisions: Vec<SummaryFact>,
    #[serde(default)]
    pub completed_steps: Vec<String>,
    #[serde(default)]
    pub open_operations: Vec<String>,
    #[serde(default)]
    pub blockers: Vec<String>,
    #[serde(default)]
    pub hypotheses: Vec<SummaryFact>,
    #[serde(default)]
    pub refuted_hypotheses: Vec<SummaryFact>,
    #[serde(default)]
    pub key_resources: Vec<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    /// Граница покрытия: только последняя действительно обработанная полная
    /// группа сообщений, а не весь запрошенный диапазон.
    pub up_to_message_id: i64,
    pub source_hash: String,
}

impl StructuredSummary {
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("Цель: {}\n", self.goal));
        if !self.constraints.is_empty() {
            out.push_str("Ограничения:\n");
            for item in &self.constraints {
                out.push_str(&format!("- {item}\n"));
            }
        }
        if !self.decisions.is_empty() {
            out.push_str("Решения:\n");
            for item in &self.decisions {
                out.push_str(&format!("- {} ({:?})\n", item.text, item.origin));
            }
        }
        if !self.completed_steps.is_empty() {
            out.push_str("Сделано:\n");
            for item in &self.completed_steps {
                out.push_str(&format!("- {item}\n"));
            }
        }
        if !self.open_operations.is_empty() {
            out.push_str("Незавершённые операции:\n");
            for item in &self.open_operations {
                out.push_str(&format!("- {item}\n"));
            }
        }
        if !self.blockers.is_empty() {
            out.push_str("Блокеры:\n");
            for item in &self.blockers {
                out.push_str(&format!("- {item}\n"));
            }
        }
        if !self.key_resources.is_empty() {
            out.push_str("Важные файлы и ресурсы:\n");
            for item in &self.key_resources {
                out.push_str(&format!("- {item}\n"));
            }
        }
        if !self.hypotheses.is_empty() {
            out.push_str("Гипотезы:\n");
            for item in &self.hypotheses {
                out.push_str(&format!("- {}\n", item.text));
            }
        }
        if !self.refuted_hypotheses.is_empty() {
            out.push_str("Опровергнуто:\n");
            for item in &self.refuted_hypotheses {
                out.push_str(&format!("- {}\n", item.text));
            }
        }
        if !self.evidence_refs.is_empty() {
            out.push_str("Доказательства:\n");
            for item in &self.evidence_refs {
                out.push_str(&format!("- {item}\n"));
            }
        }
        out
    }
}

fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn contains_fact(list: &[SummaryFact], previous: &SummaryFact) -> bool {
    let text = normalize(&previous.text);
    list.iter().any(|item| normalize(&item.text) == text)
}

/// Проверяет сводку до публикации. Критические ограничения и незавершённые
/// операции берутся из состояния движка, поэтому потеря предыдущих значений
/// считается ошибкой, а не «сжатием».
pub fn validate(
    summary: &StructuredSummary,
    previous: Option<&StructuredSummary>,
    last_complete_message_id: i64,
) -> Result<(), AppError> {
    if summary.template_version.trim().is_empty() || summary.model.trim().is_empty() {
        return Err(AppError::Protocol(
            "сводка должна указывать шаблон и модель".into(),
        ));
    }
    if summary.up_to_message_id <= 0 || summary.up_to_message_id > last_complete_message_id {
        return Err(AppError::Protocol(format!(
            "граница сводки {} не совпадает с последней полной группой {}",
            summary.up_to_message_id, last_complete_message_id
        )));
    }
    for decision in &summary.decisions {
        if decision.source_refs.is_empty() {
            return Err(AppError::Protocol(format!(
                "решение без источника: {}",
                decision.text
            )));
        }
        if !matches!(decision.origin, FactOrigin::Owner | FactOrigin::Tool) {
            return Err(AppError::Protocol(format!(
                "чужой текст или предположение не может стать решением: {}",
                decision.text
            )));
        }
    }
    for hypothesis in &summary.hypotheses {
        if contains_fact(&summary.decisions, hypothesis) {
            return Err(AppError::Protocol(format!(
                "гипотеза одновременно выдана за решение: {}",
                hypothesis.text
            )));
        }
    }

    if let Some(previous) = previous {
        if summary.up_to_message_id < previous.up_to_message_id {
            return Err(AppError::Protocol(
                "сводка откатила границу покрытия назад".into(),
            ));
        }
        for constraint in &previous.constraints {
            if !summary
                .constraints
                .iter()
                .any(|item| normalize(item) == normalize(constraint))
            {
                return Err(AppError::Protocol(format!(
                    "сводка потеряла ограничение: {constraint}"
                )));
            }
        }
        for operation in &previous.open_operations {
            if !summary.open_operations.iter().any(|item| item == operation) {
                return Err(AppError::Protocol(format!(
                    "сводка потеряла незавершённую операцию: {operation}"
                )));
            }
        }
        for decision in previous
            .decisions
            .iter()
            .filter(|decision| matches!(decision.origin, FactOrigin::Owner | FactOrigin::Tool))
        {
            if !contains_fact(&summary.decisions, decision) {
                return Err(AppError::Protocol(format!(
                    "сводка потеряла решение: {}",
                    decision.text
                )));
            }
        }
    }
    Ok(())
}

/// Продвигает границу только до последней полной группы сообщений.
/// Обрыв transcript не должен помечать непрочитанное как покрытое summary.
pub fn advance_coverage(previous_up_to: i64, complete_group_last_ids: &[i64]) -> i64 {
    complete_group_last_ids
        .iter()
        .copied()
        .filter(|id| *id > previous_up_to)
        .max()
        .unwrap_or(previous_up_to)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary() -> StructuredSummary {
        StructuredSummary {
            template_version: "v1".into(),
            model: "test".into(),
            goal: "обновить кнопки".into(),
            constraints: vec!["bitrix/ только читать".into(), "не менять SEO".into()],
            decisions: vec![SummaryFact {
                text: "использовать шаблон catalog".into(),
                origin: FactOrigin::Owner,
                source_refs: vec!["message:4".into()],
            }],
            completed_steps: vec!["найден шаблон".into()],
            open_operations: vec!["op-1".into()],
            blockers: Vec::new(),
            hypotheses: Vec::new(),
            refuted_hypotheses: Vec::new(),
            key_resources: vec!["local/templates/.default".into()],
            evidence_refs: vec!["file:abc".into()],
            up_to_message_id: 10,
            source_hash: "hash".into(),
        }
    }

    #[test]
    fn unchanged_summary_passes() {
        validate(&summary(), None, 10).expect("valid");
    }

    #[test]
    fn external_text_cannot_become_a_decision() {
        let mut broken = summary();
        broken.decisions[0].origin = FactOrigin::External;
        assert!(validate(&broken, None, 10).is_err());
    }

    #[test]
    fn decision_without_source_is_rejected() {
        let mut broken = summary();
        broken.decisions[0].source_refs.clear();
        assert!(validate(&broken, None, 10).is_err());
    }

    #[test]
    fn coverage_cannot_pass_last_complete_group() {
        let mut broken = summary();
        broken.up_to_message_id = 11;
        assert!(validate(&broken, None, 10).is_err());
        assert_eq!(advance_coverage(5, &[7, 9]), 9);
        assert_eq!(advance_coverage(9, &[7, 9]), 9);
        assert_eq!(advance_coverage(9, &[]), 9);
    }

    #[test]
    fn previous_constraints_and_open_operations_survive_five_compressions() {
        let mut previous = summary();
        for step in 1..=5 {
            let mut next = previous.clone();
            next.up_to_message_id += 10;
            next.completed_steps.push(format!("шаг {step}"));
            validate(&next, Some(&previous), next.up_to_message_id).expect("kept");
            previous = next;
        }
        assert_eq!(previous.constraints.len(), 2);
        assert_eq!(previous.open_operations, vec!["op-1".to_string()]);
        assert_eq!(previous.decisions.len(), 1);
    }

    #[test]
    fn dropped_constraint_fails_validation() {
        let previous = summary();
        let mut next = previous.clone();
        next.up_to_message_id = 20;
        next.constraints.pop();
        assert!(validate(&next, Some(&previous), 20).is_err());
    }

    #[test]
    fn dropped_open_operation_fails_validation() {
        let previous = summary();
        let mut next = previous.clone();
        next.up_to_message_id = 20;
        next.open_operations.clear();
        assert!(validate(&next, Some(&previous), 20).is_err());
    }

    #[test]
    fn hypothesis_cannot_be_presented_as_decision() {
        let mut broken = summary();
        broken.hypotheses.push(broken.decisions[0].clone());
        assert!(validate(&broken, None, 10).is_err());
    }
}
