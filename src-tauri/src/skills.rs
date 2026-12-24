use std::fs;
use std::path::{Path, PathBuf};

use crate::error::AppError;
use crate::store::{SkillRow, Store};
use crate::workspace::Workarea;

#[derive(Debug, Clone)]
pub struct ParsedSkill {
    pub name: String,
    pub description: String,
    pub tags: String,
    pub when_to_use: String,
    pub instructions: String,
}

fn strip_quotes(value: &str) -> String {
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value);
    let value = value
        .strip_prefix('\'')
        .and_then(|v| v.strip_suffix('\''))
        .unwrap_or(value);
    value.trim().to_string()
}

/// Разбирает SKILL.md: frontmatter (name/description/tags/when-to-use) + тело.
pub fn parse_skill_markdown(raw: &str, fallback_name: &str) -> ParsedSkill {
    let mut name = String::new();
    let mut description = String::new();
    let mut tags = String::new();
    let mut when_to_use = String::new();
    let mut body = raw;

    if let Some(rest) = raw.strip_prefix("---") {
        let rest = rest.strip_prefix('\n').unwrap_or(rest);
        if let Some(end) = rest.find("\n---") {
            let front = &rest[..end];
            body = rest[end + 4..].trim_start_matches(['\r', '\n']);
            for line in front.lines() {
                if line.starts_with(' ') || line.starts_with('\t') || line.trim().is_empty() {
                    continue;
                }
                if let Some((key, value)) = line.split_once(':') {
                    let value = strip_quotes(value);
                    match key.trim() {
                        "name" => name = value,
                        "description" => description = value,
                        "tags" | "keywords" => tags = value,
                        "when-to-use" | "when_to_use" => when_to_use = value,
                        _ => {}
                    }
                }
            }
        }
    }

    if description.is_empty() {
        description = body
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .unwrap_or("")
            .chars()
            .take(400)
            .collect();
    }
    let name = if name.is_empty() {
        fallback_name.to_string()
    } else {
        name
    };
    ParsedSkill {
        name,
        description,
        tags,
        when_to_use,
        instructions: raw.to_string(),
    }
}

fn repo_tag(file: &Path) -> String {
    let text = file.to_string_lossy().replace('\\', "/");
    let parts: Vec<&str> = text.split('/').filter(|part| !part.is_empty()).collect();
    if let Some(index) = parts.iter().position(|part| *part == "Skills") {
        if let Some(name) = parts.get(index + 1) {
            let cleaned: String = name
                .chars()
                .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
                .collect();
            let cleaned = cleaned.trim_matches('-').to_string();
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
    }
    file.parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|name| {
            name.chars()
                .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
                .collect::<String>()
                .trim_matches('-')
                .to_string()
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "skill".into())
}

fn collect_skill_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, ".git" | "node_modules" | "target" | "__pycache__") {
                continue;
            }
            collect_skill_files(&path, out);
        } else if path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md") {
            out.push(path);
        }
    }
}

fn priority_for(name: &str, path: &Path) -> i64 {
    let lower = format!("{} {}", name, path.to_string_lossy()).to_lowercase();
    let mut priority = 0;
    if lower.contains("yandex") || lower.contains("ru-seo") {
        priority += 100;
    }
    if lower.contains("seo-audit") || lower.contains("technical-seo") || lower.contains("full-seo")
    {
        priority += 50;
    }
    if lower.contains("kitful") || lower.contains("copywriter") || lower.contains("content") {
        priority += 10;
    }
    priority
}

/// Синхронизирует встроенные и пользовательские SKILL.md в БД.
pub fn sync_skills(
    store: &Store,
    workarea: &Workarea,
    resource_root: Option<&Path>,
) -> Result<usize, AppError> {
    let mut files = Vec::new();
    if let Some(root) = resource_root {
        for candidate in [root.join("skills"), root.join("resources/skills")] {
            if candidate.is_dir() {
                collect_skill_files(&candidate, &mut files);
                break;
            }
        }
    }
    if files.is_empty() {
        let env_dir = std::env::var("SEO_S_SKILLS_DIR").ok().map(PathBuf::from);
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../Skills");
        for candidate in [env_dir, Some(manifest)].into_iter().flatten() {
            if candidate.is_dir() {
                collect_skill_files(&candidate, &mut files);
                break;
            }
        }
    }
    let user_dir = workarea.skills_dir();
    let mut user_files = Vec::new();
    collect_skill_files(&user_dir, &mut user_files);
    files.append(&mut user_files);

    let mut count = 0usize;
    let mut seen_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for file in files {
        let Ok(raw) = fs::read_to_string(&file) else {
            continue;
        };
        let folder = file
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("skill");
        let parsed = parse_skill_markdown(&raw, folder);
        let mut final_name = parsed.name.clone();
        if !seen_names.insert(final_name.clone()) {
            let tag = repo_tag(&file);
            final_name = format!("{}-{}", parsed.name, tag);
            let mut index = 2;
            while !seen_names.insert(final_name.clone()) {
                final_name = format!("{}-{}-{}", parsed.name, tag, index);
                index += 1;
            }
        }
        let priority = priority_for(&final_name, &file);
        store.upsert_skill(
            &final_name,
            &parsed.description,
            &parsed.tags,
            &parsed.when_to_use,
            &parsed.instructions,
            &file.to_string_lossy(),
            priority,
        )?;
        count += 1;
    }
    Ok(count)
}

pub fn catalog_text(store: &Store, max_chars: usize) -> String {
    let Ok(skills) = store.list_skills(true) else {
        return String::new();
    };
    let mut out = String::new();
    for skill in skills {
        let short: String = skill.description.chars().take(180).collect();
        let tags = if skill.tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", skill.tags.chars().take(60).collect::<String>())
        };
        let line = format!("- {}: {}{}\n", skill.name, short.replace('\n', " "), tags);
        if out.len() + line.len() > max_chars {
            out.push_str("- … остальные скиллы доступны через skill_search\n");
            break;
        }
        out.push_str(&line);
    }
    out
}

/// Сжатая программа аудита по всем включённым скиллам: описание и пункты-заголовки.
pub fn audit_playbook(store: &Store) -> String {
    let Ok(skills) = store.list_skills(true) else {
        return String::new();
    };
    let mut out = String::new();
    for skill in skills {
        let description: String = skill
            .description
            .replace('\n', " ")
            .chars()
            .take(260)
            .collect();
        out.push_str(&format!("\n### {}\n", skill.name));
        if !description.trim().is_empty() {
            out.push_str(&format!("Описание: {}\n", description.trim()));
        }
        if !skill.tags.trim().is_empty() {
            out.push_str(&format!(
                "Теги: {}\n",
                skill.tags.chars().take(120).collect::<String>()
            ));
        }
        if !skill.when_to_use.trim().is_empty() {
            out.push_str(&format!(
                "Когда применять: {}\n",
                skill
                    .when_to_use
                    .replace('\n', " ")
                    .chars()
                    .take(220)
                    .collect::<String>()
            ));
        }
        let headings: Vec<String> = skill
            .instructions
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with('#'))
            .map(|line| line.trim_start_matches('#').trim().to_string())
            .filter(|line| !line.is_empty())
            .collect();
        if !headings.is_empty() {
            let mut line = String::from("Пункты: ");
            for heading in headings {
                if line.chars().count() + heading.chars().count() > 900 {
                    line.push('…');
                    break;
                }
                line.push_str(&heading);
                line.push_str("; ");
            }
            out.push_str(line.trim_end_matches(' '));
            out.push('\n');
        }
    }
    out
}

/// Читает файл-справочник внутри папки скилла (защита от path traversal).
pub fn read_skill_file(skill: &SkillRow, file: &str) -> Result<String, AppError> {
    let source = PathBuf::from(&skill.source);
    let base = source
        .parent()
        .ok_or_else(|| AppError::Tool("у скилла нет папки-источника".into()))?;
    let safe_name = file.replace('\\', "/");
    if safe_name.contains("..") || safe_name.starts_with('/') {
        return Err(AppError::Tool("недопустимый путь файла скилла".into()));
    }
    let target = base.join(&safe_name);
    let canonical_base = base
        .canonicalize()
        .map_err(|e| AppError::Tool(format!("папка скилла: {e}")))?;
    let canonical_target = target
        .canonicalize()
        .map_err(|e| AppError::Tool(format!("файл скилла: {e}")))?;
    if !canonical_target.starts_with(&canonical_base) {
        return Err(AppError::Tool("файл скилла вне папки скилла".into()));
    }
    let text = fs::read_to_string(canonical_target)?;
    Ok(text.chars().take(40_000).collect())
}

pub fn reference_files(skill: &SkillRow) -> Vec<String> {
    let base = PathBuf::from(&skill.source);
    let Some(dir) = base.parent() else {
        return Vec::new();
    };
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(rel) = path.strip_prefix(dir) {
                let rel = rel.to_string_lossy().replace('\\', "/");
                if rel != "SKILL.md"
                    && (rel.ends_with(".md") || rel.ends_with(".txt") || rel.ends_with(".json"))
                {
                    files.push(rel);
                }
            }
        }
    }
    files.sort();
    files.truncate(60);
    files
}

pub fn save_user_skill(
    workarea: &Workarea,
    store: &Store,
    name: &str,
    content: &str,
) -> Result<SkillRow, AppError> {
    let slug: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        return Err(AppError::Tool("укажите имя скилла латиницей".into()));
    }
    let dir = workarea.skills_dir().join(slug);
    fs::create_dir_all(&dir)?;
    let path = dir.join("SKILL.md");
    fs::write(&path, content)?;
    let parsed = parse_skill_markdown(content, slug);
    store.upsert_skill(
        &parsed.name,
        &parsed.description,
        &parsed.tags,
        &parsed.when_to_use,
        &parsed.instructions,
        &path.to_string_lossy(),
        priority_for(&parsed.name, &path),
    )?;
    store
        .get_skill_by_name(&parsed.name)?
        .ok_or_else(|| AppError::Tool("скилл сохранён, но не найден в базе".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_and_falls_back() {
        let raw = "---\nname: yandex-seo\ndescription: \"Глубокий скилл под Яндекс\"\ntags: yandex, ru\nwhen-to-use: аудит в РФ\n---\n# Тело\nТекст";
        let parsed = parse_skill_markdown(raw, "folder");
        assert_eq!(parsed.name, "yandex-seo");
        assert_eq!(parsed.description, "Глубокий скилл под Яндекс");
        assert_eq!(parsed.tags, "yandex, ru");
        assert_eq!(parsed.when_to_use, "аудит в РФ");
        assert!(parsed.instructions.contains("# Тело"));
        let plain = parse_skill_markdown("# Заголовок\nОписание без frontmatter", "my-skill");
        assert_eq!(plain.name, "my-skill");
        assert_eq!(plain.description, "Описание без frontmatter");
    }

    #[test]
    fn syncs_bundled_skills_and_finds_yandex() {
        let dir = std::env::temp_dir().join(format!("seo-s-skills-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let wa = Workarea::at(dir.clone());
        wa.ensure().unwrap();
        let store = Store::open(&wa.db_path(), &wa.backups_dir()).unwrap();
        let count = sync_skills(&store, &wa, None).unwrap();
        assert_eq!(count, 172);
        assert_eq!(store.count_skills().unwrap(), 172);
        let found = store.search_skills("yandex", 10).unwrap();
        assert!(found.iter().any(|skill| skill.name == "yandex-seo"));
        let catalog = catalog_text(&store, 9000);
        assert!(catalog.contains("yandex-seo"));
        let playbook = audit_playbook(&store);
        assert!(playbook.contains("### yandex-seo"));
        assert_eq!(playbook.matches("\n### ").count(), 172);
        let _ = std::fs::remove_dir_all(dir);
    }
}
