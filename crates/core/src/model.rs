use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Metadata dasar tentang provider sumber berita
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderMetadata {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub country: Option<String>,
    pub category: Option<String>,
}

/// Item feed yang ditemukan dari RSS, Atom, sitemap, atau listing page
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeedItem {
    pub provider_id: String,
    pub title: String,
    pub original_url: String,
    pub canonical_url: String,
    pub url_hash: String,
    pub published_at: Option<DateTime<Utc>>,
    pub summary: Option<String>,
    pub author: Option<String>,
}

/// Dokumen artikel lengkap yang telah berhasil di-fetch, di-ekstrak, dan dinormalisasi
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Article {
    pub id: String,
    pub provider_id: String,
    pub original_url: String,
    pub canonical_url: String,
    pub url_hash: String,
    pub title: String,
    pub byline: Option<String>,
    pub summary: Option<String>,
    pub content_text: String,
    pub content_html: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub scraped_at: DateTime<Utc>,
    pub top_image: Option<String>,
    pub tags: Vec<String>,
    pub language: Option<String>,
    pub metadata: HashMap<String, String>,
}

impl Article {
    /// Bangun Article langsung dari item feed (mode `feed_only`): isi = summary feed tanpa HTML
    pub fn from_feed_item(item: FeedItem, language: Option<String>) -> Self {
        let html = item.summary.clone().unwrap_or_default();
        let text = crate::extractor::html_to_text(&html);
        let content_text = if text.is_empty() { item.title.clone() } else { text };
        Article {
            id: uuid::Uuid::new_v4().to_string(),
            provider_id: item.provider_id,
            original_url: item.original_url,
            canonical_url: item.canonical_url,
            url_hash: item.url_hash,
            title: item.title,
            byline: item.author,
            summary: None,
            content_html: (!html.is_empty()).then_some(html),
            content_text,
            published_at: item.published_at,
            scraped_at: Utc::now(),
            top_image: None,
            tags: Vec::new(),
            language,
            metadata: HashMap::new(),
        }
    }
}

/// Batch hasil penelusuran satu siklus
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IngestionBatch {
    pub provider_id: String,
    pub total_discovered: usize,
    pub new_items: usize,
    pub skipped_existing: usize,
    pub failed_items: usize,
    pub articles: Vec<Article>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_item_becomes_article_with_plain_text() {
        let item = FeedItem {
            provider_id: "p".into(),
            title: "Judul".into(),
            original_url: "https://x.test/1".into(),
            canonical_url: "https://x.test/1".into(),
            url_hash: "h".into(),
            published_at: None,
            summary: Some("<p>Isi <b>post</b></p>".into()),
            author: Some("@a".into()),
        };
        let a = Article::from_feed_item(item.clone(), Some("ID".into()));
        assert_eq!(a.content_text, "Isi post");
        assert_eq!(a.content_html.as_deref(), Some("<p>Isi <b>post</b></p>"));
        assert_eq!((a.byline.as_deref(), a.url_hash.as_str()), (Some("@a"), "h"));

        let empty = Article::from_feed_item(FeedItem { summary: None, ..item }, None);
        assert_eq!(empty.content_text, "Judul");
    }
}
