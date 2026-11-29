use chrono::{DateTime, Utc};
use eay_scraper_core::error::{Result, ScraperError};
use eay_scraper_core::model::FeedItem;
use eay_scraper_core::url_norm::{hash_canonical_url, normalize_url};
use rss::Channel;
use std::io::Cursor;
use tracing::warn;

/// Parser feed serbaguna yang mampu membaca RSS 2.0 dan Atom feed
pub fn parse_feed_content(provider_id: &str, content_bytes: &[u8]) -> Result<Vec<FeedItem>> {
    // 1. Coba parse sebagai RSS 2.0
    if let Ok(channel) = Channel::read_from(Cursor::new(content_bytes)) {
        let mut items = Vec::new();
        for item in channel.items() {
            let raw_link = item
                .link()
                .or_else(|| item.guid().map(|g| g.value()))
                .unwrap_or_default();

            if raw_link.is_empty() {
                continue;
            }

            let canonical_url = match normalize_url(raw_link) {
                Ok(u) => u,
                Err(_) => continue,
            };

            let title = item.title().unwrap_or("Untitled").trim().to_string();
            let summary = item.description().map(|s| s.trim().to_string());
            let author = item.author().map(|s| s.trim().to_string());
            let published_at = item
                .pub_date()
                .and_then(|d| DateTime::parse_from_rfc2822(d).ok())
                .map(|dt| dt.with_timezone(&Utc));

            let url_hash = hash_canonical_url(&canonical_url);

            items.push(FeedItem {
                provider_id: provider_id.to_string(),
                title,
                original_url: raw_link.to_string(),
                canonical_url,
                url_hash,
                published_at,
                summary,
                author,
            });
        }
        return Ok(items);
    }

    // 2. Coba parse sebagai Atom Feed
    if let Ok(feed) = atom_syndication::Feed::read_from(Cursor::new(content_bytes)) {
        let mut items = Vec::new();
        for entry in feed.entries() {
            let raw_link = entry
                .links()
                .first()
                .map(|l| l.href().to_string())
                .unwrap_or_else(|| entry.id().to_string());

            if raw_link.is_empty() {
                continue;
            }

            let canonical_url = match normalize_url(&raw_link) {
                Ok(u) => u,
                Err(_) => continue,
            };

            let title = entry.title().as_str().trim().to_string();
            let summary = entry.summary().map(|s| s.as_str().trim().to_string());
            let author = entry.authors().first().map(|a| a.name().to_string());
            let published_at = Some(entry.updated().with_timezone(&Utc));
            let url_hash = hash_canonical_url(&canonical_url);

            items.push(FeedItem {
                provider_id: provider_id.to_string(),
                title,
                original_url: raw_link,
                canonical_url,
                url_hash,
                published_at,
                summary,
                author,
            });
        }
        return Ok(items);
    }

    // 3. Halaman publik channel Telegram (t.me/s/<channel>)
    let html = String::from_utf8_lossy(content_bytes);
    if html.contains("tgme_widget_message_wrap") {
        return Ok(parse_telegram_channel(provider_id, &html));
    }

    warn!("Failed to parse feed as RSS, Atom or Telegram channel");
    Err(ScraperError::Parse("Unrecognized feed format (not RSS, Atom or Telegram)".into()))
}

/// Ubah halaman `https://t.me/s/<channel>` jadi item feed (satu pesan = satu item).
/// Isi pesan disimpan sebagai HTML di `summary`; dipakai bersama recipe `mode: feed_only`.
fn parse_telegram_channel(provider_id: &str, html: &str) -> Vec<FeedItem> {
    use scraper::{Html, Selector};
    let doc = Html::parse_document(html);
    let sel = |s: &str| Selector::parse(s).expect("static selector");
    let (msg_sel, text_sel, date_sel, owner_sel) = (
        sel(".tgme_widget_message[data-post]"),
        sel(".tgme_widget_message_text"),
        sel("a.tgme_widget_message_date"),
        sel(".tgme_widget_message_owner_name"),
    );

    let mut items = Vec::new();
    for msg in doc.select(&msg_sel) {
        let Some(post) = msg.value().attr("data-post") else { continue };
        let raw_link = format!("https://t.me/{post}");
        let Ok(canonical_url) = normalize_url(&raw_link) else { continue };

        let text_el = msg.select(&text_sel).next();
        let text: String = text_el.map(|t| t.text().collect::<Vec<_>>().join(" ")).unwrap_or_default();
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        // Pesan media tanpa caption: judul dari link post saja
        let title = if text.is_empty() {
            format!("Telegram post {post}")
        } else {
            let mut t: String = text.chars().take(120).collect();
            if text.chars().count() > 120 {
                t.push('…');
            }
            t
        };
        let published_at = msg
            .select(&date_sel)
            .next()
            .and_then(|a| a.select(&sel("time")).next())
            .and_then(|t| t.value().attr("datetime"))
            .and_then(|d| DateTime::parse_from_rfc3339(d).ok())
            .map(|d| d.with_timezone(&Utc));
        let author = msg.select(&owner_sel).next().map(|o| o.text().collect::<String>().trim().to_string());

        items.push(FeedItem {
            provider_id: provider_id.to_string(),
            title,
            original_url: raw_link,
            url_hash: hash_canonical_url(&canonical_url),
            canonical_url,
            published_at,
            summary: text_el.map(|t| t.inner_html()),
            author,
        });
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_telegram_channel_page() {
        let html = r#"<div class="tgme_widget_message_wrap"><div class="tgme_widget_message" data-post="chan/12">
            <a class="tgme_widget_message_owner_name"><span>Chan</span></a>
            <div class="tgme_widget_message_text"><b>Breaking</b>: harga emas naik<br>hari ini</div>
            <a class="tgme_widget_message_date" href="https://t.me/chan/12"><time datetime="2026-11-11T12:27:06+00:00">12:27</time></a>
          </div></div>
          <div class="tgme_widget_message_wrap"><div class="tgme_widget_message" data-post="chan/13"></div></div>"#;
        let items = parse_feed_content("tg", html.as_bytes()).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].canonical_url, "https://t.me/chan/12");
        assert_eq!(items[0].title, "Breaking : harga emas naik hari ini");
        assert_eq!(items[0].author.as_deref(), Some("Chan"));
        assert_eq!(items[0].published_at.unwrap().to_rfc3339(), "2026-11-11T12:27:06+00:00");
        assert!(items[0].summary.as_deref().unwrap().contains("<b>Breaking</b>"));
        assert_eq!(items[1].title, "Telegram post chan/13");
    }

    #[test]
    fn unknown_format_is_an_error() {
        assert!(parse_feed_content("x", b"<html>nope</html>").is_err());
    }
}
