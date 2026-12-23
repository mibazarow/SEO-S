use std::net::IpAddr;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::Url;

use crate::error::AppError;

pub const SELF_UA: &str = "SEO-S-Auditor/1.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UaProfile {
    SelfUa,
    Browser,
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || octets[0] == 0
                || (octets[0] == 100 && (64..=127).contains(&octets[1]))
                || (octets[0] == 169 && octets[1] == 254))
        }
        IpAddr::V6(v6) => {
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80)
        }
    }
}

fn blocked_hostname(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host == "metadata.google.internal"
}

pub fn validate_url(raw: &str) -> Result<Url, AppError> {
    let url = Url::parse(raw.trim()).map_err(|e| AppError::Http(format!("некорректный URL: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(AppError::Http(format!("разрешены только http/https: {}", url.scheme())));
    }
    let host = url
        .host_str()
        .ok_or_else(|| AppError::Http("в URL нет хоста".into()))?;
    if blocked_hostname(host) {
        return Err(AppError::Http(format!("адрес {host} ведёт во внутреннюю сеть")));
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err(AppError::Http(format!("адрес {host} не является публичным")));
        }
    }
    Ok(url)
}

pub async fn assert_public_host(url: &Url) -> Result<(), AppError> {
    let Some(host) = url.host_str() else {
        return Err(AppError::Http("в URL нет хоста".into()));
    };
    if blocked_hostname(host) {
        return Err(AppError::Http(format!("адрес {host} ведёт во внутреннюю сеть")));
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err(AppError::Http(format!("адрес {host} не является публичным")));
        }
        return Ok(());
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs: Vec<_> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| AppError::Http(format!("DNS {host}: {e}")))?
        .collect();
    if addrs.is_empty() {
        return Err(AppError::Http(format!("DNS {host}: адрес не найден")));
    }
    if addrs.iter().any(|addr| !is_public_ip(addr.ip())) {
        return Err(AppError::Http(format!(
            "адрес {host} указывает во внутреннюю сеть — запрос заблокирован"
        )));
    }
    Ok(())
}

pub fn browser_user_agent() -> &'static str {
    const AGENTS: &[&str] = &[
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:132.0) Gecko/20100101 Firefox/132.0",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
    ];
    let index = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_nanos() as usize) % AGENTS.len())
        .unwrap_or(0);
    AGENTS[index]
}

#[derive(Debug, Clone)]
pub struct FetchResult {
    pub status: u16,
    pub final_url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub elapsed_ms: u64,
    pub truncated: bool,
}

impl FetchResult {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn text_lossy(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

fn client(profile: UaProfile) -> Result<reqwest::Client, AppError> {
    let policy = Policy::custom(|attempt| {
        if attempt.previous().len() > 8 {
            return attempt.error("слишком много редиректов");
        }
        let url = attempt.url();
        if !matches!(url.scheme(), "http" | "https") {
            return attempt.error("редирект на недопустимую схему");
        }
        if let Some(host) = url.host_str() {
            if blocked_hostname(host) {
                return attempt.error("редирект во внутреннюю сеть");
            }
            if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
                if !is_public_ip(ip) {
                    return attempt.error("редирект на непубличный адрес");
                }
            }
        }
        attempt.follow()
    });
    let mut builder = reqwest::Client::builder()
        .redirect(policy)
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .danger_accept_invalid_certs(false);
    if profile == UaProfile::Browser {
        builder = builder
            .user_agent(browser_user_agent())
            .default_headers(headers_for_profile(profile));
    } else {
        builder = builder.user_agent(SELF_UA);
    }
    builder
        .build()
        .map_err(|e| AppError::Http(format!("HTTP-клиент не создан: {e}")))
}

fn headers_for_profile(profile: UaProfile) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if profile == UaProfile::Browser {
        let pairs = [
            ("accept", "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8"),
            ("accept-language", "ru-RU,ru;q=0.9,en-US;q=0.8,en;q=0.7"),
            ("sec-fetch-dest", "document"),
            ("sec-fetch-mode", "navigate"),
            ("sec-fetch-site", "none"),
            ("upgrade-insecure-requests", "1"),
        ];
        for (name, value) in pairs {
            if let (Ok(name), Ok(value)) = (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(value)) {
                headers.insert(name, value);
            }
        }
    }
    headers
}

pub async fn fetch_url(
    raw_url: &str,
    profile: UaProfile,
    timeout_secs: u64,
    max_bytes: usize,
) -> Result<FetchResult, AppError> {
    let url = validate_url(raw_url)?;
    assert_public_host(&url).await?;
    let http = client(profile)?;
    let started = Instant::now();
    let mut request = http.get(url.clone()).timeout(Duration::from_secs(timeout_secs.max(1)));
    if profile == UaProfile::Browser {
        request = request.headers(headers_for_profile(profile));
    }
    let response = request
        .send()
        .await
        .map_err(|e| AppError::Http(format!("запрос {url}: {e}")))?;
    let status = response.status().as_u16();
    let final_url = response.url().to_string();
    let mut headers = Vec::new();
    for (name, value) in response.headers() {
        headers.push((name.as_str().to_string(), value.to_str().unwrap_or("").to_string()));
    }
    let mut body = Vec::new();
    let mut truncated = false;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| AppError::Http(format!("чтение ответа {final_url}: {e}")))?;
        if body.len() + chunk.len() > max_bytes {
            let take = max_bytes.saturating_sub(body.len());
            body.extend_from_slice(&chunk[..take]);
            truncated = true;
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Ok(FetchResult {
        status,
        final_url,
        headers,
        body,
        elapsed_ms: started.elapsed().as_millis() as u64,
        truncated,
    })
}

pub async fn fetch_html(url: &str, timeout_secs: u64, max_bytes: usize) -> Result<(FetchResult, UaProfile), AppError> {
    let first = fetch_url(url, UaProfile::SelfUa, timeout_secs, max_bytes).await?;
    if needs_browser_profile(&first) {
        if let Ok(second) = fetch_url(url, UaProfile::Browser, timeout_secs, max_bytes).await {
            if !needs_browser_profile(&second) {
                return Ok((second, UaProfile::Browser));
            }
            return Ok((second, UaProfile::Browser));
        }
    }
    Ok((first, UaProfile::SelfUa))
}

pub fn needs_browser_profile(result: &FetchResult) -> bool {
    let text = String::from_utf8_lossy(&result.body).to_lowercase();
    result.status == 403
        || result.status == 401
        || result.status == 429
        || result.status == 503
        || text.contains("cf-challenge")
        || text.contains("just a moment")
        || text.contains("captcha")
        || text.contains("ddos-guard")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_and_loopback_ips_blocked() {
        assert!(!is_public_ip("127.0.0.1".parse().unwrap()));
        assert!(!is_public_ip("192.168.1.5".parse().unwrap()));
        assert!(!is_public_ip("10.0.0.1".parse().unwrap()));
        assert!(!is_public_ip("169.254.169.254".parse().unwrap()));
        assert!(!is_public_ip("::1".parse().unwrap()));
        assert!(!is_public_ip("fc00::1".parse().unwrap()));
        assert!(is_public_ip("8.8.8.8".parse().unwrap()));
        assert!(is_public_ip("2606:4700:4700::1111".parse().unwrap()));
    }

    #[test]
    fn validate_url_rejects_local_and_bad_schemes() {
        assert!(validate_url("http://localhost:8080/").is_err());
        assert!(validate_url("http://127.0.0.1/").is_err());
        assert!(validate_url("http://192.168.0.10/").is_err());
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("https://example.com/").is_ok());
    }
}
