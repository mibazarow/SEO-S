use std::collections::BTreeSet;

use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::error::AppError;

const TRACKING_PARAMS: &[&str] = &[
    "utm_source",
    "utm_medium",
    "utm_campaign",
    "utm_term",
    "utm_content",
    "utm_id",
    "yclid",
    "gclid",
    "fbclid",
    "from",
    "ref",
    "referrer",
    "mc_cid",
    "mc_eid",
    "roistat",
    "ymclid",
    "openstat",
];

/// Нормализует стартовый URL сайта и возвращает URL + домен без www.
pub fn normalize_site_input(input: &str) -> Result<(Url, String), AppError> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err(AppError::Http("пустая ссылка на сайт".into()));
    }
    let with_scheme = if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let mut url = Url::parse(&with_scheme)
        .map_err(|e| AppError::Http(format!("некорректная ссылка: {e}")))?;
    url.set_fragment(None);
    let host = url
        .host_str()
        .ok_or_else(|| AppError::Http("в ссылке нет домена".into()))?
        .trim_start_matches("www.")
        .to_lowercase();
    if host.is_empty() || !host.contains('.') {
        return Err(AppError::Http("не похоже на адрес сайта".into()));
    }
    Ok((url, host))
}

pub fn normalize_url(base: &Url, href: &str) -> Option<Url> {
    let href = href.trim();
    if href.is_empty()
        || href.starts_with('#')
        || href.starts_with("mailto:")
        || href.starts_with("tel:")
        || href.starts_with("javascript:")
        || href.starts_with("data:")
    {
        return None;
    }
    let mut url = base.join(href).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_fragment(None);
    url.set_host(Some(&url.host_str()?.to_lowercase())).ok()?;
    let filtered: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(key, _)| !TRACKING_PARAMS.contains(&key.to_lowercase().as_str()))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    let has_query = !filtered.is_empty();
    if has_query {
        url.query_pairs_mut()
            .clear()
            .extend_pairs(filtered.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    } else {
        url.set_query(None);
    }
    let path = url.path().to_string();
    let cleaned = if path.len() > 1 {
        path.trim_end_matches('/').to_string()
    } else {
        "/".to_string()
    };
    url.set_path(&cleaned);
    Some(url)
}

pub fn same_site(a: &Url, b: &Url) -> bool {
    let strip = |host: Option<&str>| host.unwrap_or("").trim_start_matches("www.").to_lowercase();
    strip(a.host_str()) == strip(b.host_str())
}

pub fn site_host(url: &Url) -> String {
    url.host_str()
        .unwrap_or("")
        .trim_start_matches("www.")
        .to_lowercase()
}

fn is_dynamic_segment(segment: &str) -> bool {
    if segment.is_empty() {
        return false;
    }
    if segment.chars().all(|ch| ch.is_ascii_digit()) {
        return true;
    }
    if segment.len() >= 16
        && segment
            .chars()
            .all(|ch| ch.is_ascii_hexdigit() || ch == '-')
    {
        return true;
    }
    false
}

/// Раздел сайта — первый сегмент пути; для главной `/`.
pub fn section_of(url: &Url) -> String {
    let first = url
        .path_segments()
        .and_then(|mut segments| segments.find(|segment| !segment.is_empty()));
    match first {
        Some(segment) => format!("/{}", segment.to_lowercase()),
        None => "/".into(),
    }
}

/// Приводит список исключённых разделов к виду `/catalog`; главную исключить нельзя.
pub fn normalize_sections(sections: &[String]) -> Vec<String> {
    let mut result = BTreeSet::new();
    for raw in sections {
        if let Some(first) = raw.trim().split('/').find(|part| !part.is_empty()) {
            result.insert(format!("/{}", first.to_lowercase()));
        }
    }
    result.into_iter().collect()
}

pub fn is_excluded_section(url: &Url, excluded: &[String]) -> bool {
    let section = section_of(url);
    section != "/" && excluded.iter().any(|item| item == &section)
}

/// Область полного обхода: URL или путь -> префикс пути; пусто или "/" -> весь сайт.
pub fn normalize_scope(base: &Url, input: &str) -> String {
    let raw = input.trim();
    if raw.is_empty() || raw == "/" {
        return String::new();
    }
    let parsed = if raw.starts_with("http://") || raw.starts_with("https://") {
        Url::parse(raw).ok()
    } else {
        let with_slash = if raw.starts_with('/') {
            raw.to_string()
        } else {
            format!("/{raw}")
        };
        base.join(&with_slash).ok()
    };
    let Some(parsed) = parsed else {
        return String::new();
    };
    let path = parsed.path().trim_end_matches('/').to_lowercase();
    if path.is_empty() {
        String::new()
    } else {
        path
    }
}

pub fn in_scope(url: &Url, scope: &str) -> bool {
    if scope.is_empty() {
        return true;
    }
    let path = url.path().trim_end_matches('/').to_lowercase();
    path == scope || path.starts_with(&format!("{scope}/"))
}

/// Шаблон URL: `/product/123` -> `/product/:id`, `/blog/foo/bar` -> `/blog/*`.
pub fn template_of(url: &Url) -> String {
    let segments: Vec<&str> = url
        .path_segments()
        .map(|segments| segments.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    if segments.is_empty() {
        return "/".into();
    }
    let first = segments[0];
    if is_dynamic_segment(first) {
        return "/:id".into();
    }
    let first_norm = format!("/{}", first.to_lowercase());
    if segments.len() == 1 {
        return first_norm;
    }
    if segments.len() == 2 {
        return format!("{first_norm}/:id");
    }
    format!("{first_norm}/*")
}

/// Выборка представителей по шаблонам: до `per_template` страниц, но не больше `max_total`.
pub fn sample_urls(urls: &[Url], per_template: usize, max_total: usize) -> Vec<Url> {
    use std::collections::BTreeMap;
    let mut groups: BTreeMap<String, Vec<Url>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for url in urls {
        let normalized = url.as_str().to_string();
        if seen.insert(normalized) {
            groups
                .entry(template_of(url))
                .or_default()
                .push(url.clone());
        }
    }
    let mut result = Vec::new();
    let mut round = 0;
    loop {
        let mut added = false;
        for group in groups.values() {
            if let Some(url) = group.get(round) {
                if result.len() < max_total {
                    result.push(url.clone());
                    added = true;
                }
            }
        }
        if !added || result.len() >= max_total {
            break;
        }
        round += 1;
        if round >= per_template {
            break;
        }
    }
    result
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateGroup {
    pub template: String,
    pub count: usize,
}

pub fn count_templates(urls: &[Url]) -> Vec<TemplateGroup> {
    use std::collections::BTreeMap;
    let mut map: BTreeMap<String, usize> = BTreeMap::new();
    for url in urls {
        *map.entry(template_of(url)).or_default() += 1;
    }
    map.into_iter()
        .map(|(template, count)| TemplateGroup { template, count })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn normalizes_tracking_and_slash() {
        let base = u("https://example.com/");
        let n = normalize_url(&base, "/catalog/item/?utm_source=x&color=red#top").unwrap();
        assert_eq!(n.as_str(), "https://example.com/catalog/item?color=red");
        assert!(normalize_url(&base, "mailto:a@b.c").is_none());
        assert!(normalize_url(&base, "#anchor").is_none());
    }

    #[test]
    fn section_exclusion_skips_only_named_sections() {
        let excluded =
            normalize_sections(&[" /Catalog/Apples ".into(), "/".into(), "blog/".into()]);
        assert_eq!(excluded, vec!["/blog".to_string(), "/catalog".to_string()]);
        let root = u("https://example.com/");
        let catalog = u("https://example.com/catalog/item");
        let article = u("https://example.com/blog/post");
        assert!(!is_excluded_section(&root, &excluded));
        assert!(is_excluded_section(&catalog, &excluded));
        assert!(is_excluded_section(&article, &excluded));
    }

    #[test]
    fn scope_prefix_matches_section_and_nested_paths() {
        let base = u("https://example.com/");
        let scope = normalize_scope(&base, "catalog/");
        assert_eq!(scope, "/catalog");
        assert!(in_scope(&u("https://example.com/catalog"), &scope));
        assert!(in_scope(&u("https://example.com/catalog/item"), &scope));
        assert!(!in_scope(&u("https://example.com/catalog-old"), &scope));
        assert!(!in_scope(&u("https://example.com/blog"), &scope));
        let whole = normalize_scope(&base, "/");
        assert!(whole.is_empty());
        assert!(in_scope(&u("https://example.com/blog"), &whole));
    }

    #[test]
    fn templates_group_products_and_blog() {
        assert_eq!(template_of(&u("https://example.com/")), "/");
        assert_eq!(template_of(&u("https://example.com/about")), "/about");
        assert_eq!(
            template_of(&u("https://example.com/product/12345")),
            "/product/:id"
        );
        assert_eq!(
            template_of(&u("https://example.com/blog/foo/bar")),
            "/blog/*"
        );
    }

    #[test]
    fn sampling_picks_round_robin_and_respects_max() {
        let urls: Vec<Url> = (0..6)
            .map(|i| u(&format!("https://example.com/product/{i}")))
            .collect();
        let sample = sample_urls(&urls, 3, 5);
        assert_eq!(sample.len(), 3);
        let urls2: Vec<Url> = (0..3)
            .flat_map(|i| {
                [
                    u(&format!("https://example.com/product/{i}")),
                    u(&format!("https://example.com/blog/{i}")),
                ]
            })
            .collect();
        let sample2 = sample_urls(&urls2, 3, 5);
        assert_eq!(sample2.len(), 5);
    }

    #[test]
    fn site_input_normalization() {
        let (_, domain) = normalize_site_input("Example.com/path").unwrap();
        assert_eq!(domain, "example.com");
        assert!(normalize_site_input("").is_err());
    }
}
