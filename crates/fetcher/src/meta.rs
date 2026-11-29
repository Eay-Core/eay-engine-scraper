//! Adapter API resmi Meta (Threads & Instagram) sebagai sumber feed.
//!
//! Recipe memakai feed `meta-threads://me` atau `meta-instagram://me`; token diambil dari env
//! (`EAY_THREADS_TOKEN` / `EAY_INSTAGRAM_TOKEN`) agar tidak pernah tersimpan di file recipe.
//! Keduanya hanya bisa membaca akun milik pemegang token (Threads: akun sendiri; Instagram:
//! akun Business/Creator yang login).

use chrono::{DateTime, Utc};
use eay_scraper_core::error::{Result, ScraperError};
use eay_scraper_core::model::FeedItem;
use eay_scraper_core::url_norm::{hash_canonical_url, normalize_url};
use serde::Deserialize;

const THREADS_API: &str = "https://graph.threads.com/v1.0/me/threads";
const INSTAGRAM_API: &str = "https://graph.instagram.com/v27.0/me/media";
const THREADS_FIELDS: &str = "id,text,permalink,timestamp,username,media_type,media_url";
const INSTAGRAM_FIELDS: &str = "id,caption,permalink,timestamp,username,media_type,media_url,thumbnail_url";
const PAGE_LIMIT: u32 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaPlatform {
    Threads,
    Instagram,
}

impl MetaPlatform {
    /// `Some` bila URL feed memakai skema adapter Meta
    pub fn from_feed_url(feed_url: &str) -> Option<Self> {
        match feed_url.split_once("://")?.0 {
            "meta-threads" => Some(Self::Threads),
            "meta-instagram" => Some(Self::Instagram),
            _ => None,
        }
    }

    pub fn token_env(self) -> &'static str {
        match self {
            Self::Threads => "EAY_THREADS_TOKEN",
            Self::Instagram => "EAY_INSTAGRAM_TOKEN",
        }
    }

    /// URL request lengkap dengan token. Jangan di-log.
    pub fn request_url(self, token: &str) -> String {
        let (base, fields) = match self {
            Self::Threads => (THREADS_API, THREADS_FIELDS),
            Self::Instagram => (INSTAGRAM_API, INSTAGRAM_FIELDS),
        };
        let mut u = url::Url::parse(base).expect("static url");
        u.query_pairs_mut()
            .append_pair("fields", fields)
            .append_pair("limit", &PAGE_LIMIT.to_string())
            .append_pair("access_token", token);
        u.into()
    }

    pub fn token_from_env(self) -> Result<String> {
        std::env::var(self.token_env())
            .ok()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| ScraperError::Recipe(format!("{} is not set", self.token_env())))
    }
}

#[derive(Debug, Deserialize)]
struct Page {
    #[serde(default)]
    data: Vec<Post>,
}

#[derive(Debug, Deserialize)]
struct Post {
    id: String,
    /// Threads
    text: Option<String>,
    /// Instagram
    caption: Option<String>,
    permalink: Option<String>,
    timestamp: Option<String>,
    username: Option<String>,
    media_type: Option<String>,
    media_url: Option<String>,
    thumbnail_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ErrorBody {
    error: ApiError,
}

#[derive(Debug, Deserialize)]
struct ApiError {
    message: String,
    #[serde(default)]
    code: i64,
}

/// Ubah respons JSON Graph API (satu halaman) jadi item feed.
/// Isi post disimpan sebagai HTML sederhana di `summary`, media sebagai `<img>`.
pub fn parse_meta_response(platform: MetaPlatform, provider_id: &str, body: &str) -> Result<Vec<FeedItem>> {
    if let Ok(err) = serde_json::from_str::<ErrorBody>(body) {
        // 190 = token kadaluarsa/invalid: perlu token baru, bukan retry
        return Err(ScraperError::Recipe(format!(
            "{platform:?} API error {}: {}",
            err.error.code, err.error.message
        )));
    }
    let page: Page = serde_json::from_str(body).map_err(|e| ScraperError::Parse(format!("{platform:?} API: {e}")))?;

    Ok(page
        .data
        .into_iter()
        .filter_map(|p| {
            let raw_link = p.permalink.clone()?;
            let canonical_url = normalize_url(&raw_link).ok()?;
            let text = p.text.or(p.caption).unwrap_or_default();
            let title = match text.lines().next().map(str::trim).filter(|l| !l.is_empty()) {
                Some(line) if line.chars().count() > 120 => format!("{}…", line.chars().take(120).collect::<String>()),
                Some(line) => line.to_string(),
                None => format!("{platform:?} {} {}", p.media_type.as_deref().unwrap_or("post"), p.id),
            };
            let image = match p.media_type.as_deref() {
                Some("VIDEO") => p.thumbnail_url.or(p.media_url),
                Some("IMAGE" | "CAROUSEL_ALBUM") => p.media_url,
                _ => None,
            };
            let mut summary = html_escape(&text).replace('\n', "<br>");
            if let Some(src) = image {
                summary.push_str(&format!(r#"<img src="{}">"#, html_escape(&src)));
            }
            Some(FeedItem {
                provider_id: provider_id.to_string(),
                title,
                original_url: raw_link,
                url_hash: hash_canonical_url(&canonical_url),
                canonical_url,
                // Graph API memakai offset tanpa titik dua (+0000), bukan RFC 3339 murni
                published_at: p
                    .timestamp
                    .and_then(|t| DateTime::parse_from_str(&t, "%Y-%m-%dT%H:%M:%S%z").ok())
                    .map(|d| d.with_timezone(&Utc)),
                summary: (!summary.is_empty()).then_some(summary),
                author: p.username.map(|u| format!("@{u}")),
            })
        })
        .collect())
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_scheme() {
        assert_eq!(MetaPlatform::from_feed_url("meta-threads://me"), Some(MetaPlatform::Threads));
        assert_eq!(MetaPlatform::from_feed_url("meta-instagram://me"), Some(MetaPlatform::Instagram));
        assert_eq!(MetaPlatform::from_feed_url("https://x.test/rss"), None);
    }

    #[test]
    fn parses_threads_page() {
        let body = r#"{"data":[
            {"id":"1","media_type":"TEXT_POST","text":"Today Is Monday\nline two <b>","username":"tester",
             "permalink":"https://www.threads.com/@tester/post/abc","timestamp":"2023-10-17T05:42:03+0000"},
            {"id":"2","media_type":"IMAGE","media_url":"https://cdn.test/i.jpg","username":"tester",
             "permalink":"https://www.threads.com/@tester/post/def","timestamp":"2023-10-18T00:00:00+0000"},
            {"id":"3","text":"no permalink, skipped"}
        ],"paging":{"cursors":{"after":"X"}}}"#;
        let items = parse_meta_response(MetaPlatform::Threads, "threads-me", body).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Today Is Monday");
        assert_eq!(items[0].author.as_deref(), Some("@tester"));
        assert_eq!(items[0].published_at.unwrap().to_rfc3339(), "2023-10-17T05:42:03+00:00");
        assert_eq!(items[0].summary.as_deref(), Some("Today Is Monday<br>line two &lt;b&gt;"));
        assert_eq!(items[1].title, "Threads IMAGE 2");
        assert_eq!(items[1].summary.as_deref(), Some(r#"<img src="https://cdn.test/i.jpg">"#));
    }

    #[test]
    fn parses_instagram_caption_and_video_thumbnail() {
        let body = r#"{"data":[{"id":"9","caption":"Halo IG","media_type":"VIDEO",
            "media_url":"https://cdn.test/v.mp4","thumbnail_url":"https://cdn.test/t.jpg","username":"brand",
            "permalink":"https://www.instagram.com/p/XYZ/","timestamp":"2026-01-02T03:04:05+0000"}]}"#;
        let items = parse_meta_response(MetaPlatform::Instagram, "ig-me", body).unwrap();
        assert_eq!(items[0].title, "Halo IG");
        assert!(items[0].summary.as_deref().unwrap().ends_with(r#"<img src="https://cdn.test/t.jpg">"#));
    }

    #[test]
    fn api_error_is_reported_without_token() {
        let body = r#"{"error":{"message":"Error validating access token","type":"OAuthException","code":190}}"#;
        let err = parse_meta_response(MetaPlatform::Threads, "t", body).unwrap_err().to_string();
        assert!(err.contains("190") && err.contains("validating access token"), "{err}");
    }

    #[test]
    fn request_url_carries_fields_and_token() {
        let u = MetaPlatform::Instagram.request_url("TOK");
        assert!(u.starts_with("https://graph.instagram.com/v27.0/me/media?fields=id%2Ccaption"));
        assert!(u.ends_with("&limit=50&access_token=TOK"));
    }
}
