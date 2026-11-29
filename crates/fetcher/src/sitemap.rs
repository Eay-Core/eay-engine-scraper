use chrono::{DateTime, NaiveDate, Utc};
use eay_scraper_core::error::{Result, ScraperError};
use flate2::read::GzDecoder;
use quick_xml::events::Event;
use quick_xml::Reader;
use std::io::Read;

/// Batas ukuran sitemap setelah dekompresi (spesifikasi sitemaps.org: 50MB). Mencegah gzip bomb.
const MAX_SITEMAP_BYTES: u64 = 50 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitemapEntry {
    pub loc: String,
    /// `<lastmod>` atau `<news:publication_date>`
    pub lastmod: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sitemap {
    /// `<sitemapindex>`: daftar sitemap anak
    Index(Vec<SitemapEntry>),
    /// `<urlset>` (termasuk Google News) atau sitemap teks
    Urls(Vec<SitemapEntry>),
}

/// Parse sitemap dari bytes mentah. Gzip dideteksi dari magic bytes, bukan ekstensi,
/// karena server kadang sudah mendekompresi `.xml.gz` lewat Content-Encoding.
pub fn parse_sitemap(raw: &[u8]) -> Result<Sitemap> {
    let mut decompressed = Vec::new();
    let bytes = if raw.starts_with(&[0x1f, 0x8b]) {
        GzDecoder::new(raw)
            .take(MAX_SITEMAP_BYTES)
            .read_to_end(&mut decompressed)
            .map_err(|e| ScraperError::Parse(format!("gzip sitemap: {e}")))?;
        &decompressed[..]
    } else {
        raw
    };

    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if !trimmed.starts_with('<') {
        // Sitemap teks: satu URL per baris
        let urls = trimmed
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("http://") || l.starts_with("https://"))
            .map(|l| SitemapEntry { loc: l.to_string(), lastmod: None })
            .collect();
        return Ok(Sitemap::Urls(urls));
    }
    parse_xml(trimmed)
}

fn parse_xml(xml: &str) -> Result<Sitemap> {
    let mut reader = Reader::from_str(xml);
    let mut is_index = false;
    let mut entries = Vec::new();
    let mut current: Option<SitemapEntry> = None;
    let mut field: Option<Vec<u8>> = None;
    let mut text = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.local_name().as_ref().to_vec();
                match name.as_slice() {
                    b"sitemapindex" => is_index = true,
                    b"url" | b"sitemap" => current = Some(SitemapEntry { loc: String::new(), lastmod: None }),
                    b"loc" | b"lastmod" | b"publication_date" => {
                        field = Some(name);
                        text.clear();
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(e)) if field.is_some() => {
                text.push_str(&e.decode().map_err(|e| ScraperError::Parse(e.to_string()))?)
            }
            Ok(Event::CData(e)) if field.is_some() => {
                text.push_str(&e.decode().map_err(|e| ScraperError::Parse(e.to_string()))?)
            }
            Ok(Event::GeneralRef(e)) if field.is_some() => {
                if let Ok(Some(c)) = e.resolve_char_ref() {
                    text.push(c);
                } else {
                    let name = e.decode().map_err(|e| ScraperError::Parse(e.to_string()))?;
                    text.push_str(match name.as_ref() {
                        "amp" => "&",
                        "lt" => "<",
                        "gt" => ">",
                        "quot" => "\"",
                        "apos" => "'",
                        _ => "",
                    });
                }
            }
            Ok(Event::End(e)) => {
                let name = e.local_name();
                match name.as_ref() {
                    b"url" | b"sitemap" => {
                        if let Some(entry) = current.take().filter(|c| !c.loc.is_empty()) {
                            entries.push(entry);
                        }
                    }
                    n if field.as_deref() == Some(n) => {
                        if let Some(entry) = current.as_mut() {
                            let value = text.trim();
                            match n {
                                b"loc" => entry.loc = value.to_string(),
                                // lastmod menang atas publication_date bila keduanya ada
                                b"lastmod" => entry.lastmod = parse_w3c_date(value).or(entry.lastmod),
                                _ => entry.lastmod = entry.lastmod.or_else(|| parse_w3c_date(value)),
                            }
                        }
                        field = None;
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ScraperError::Parse(format!("sitemap XML: {e}"))),
            _ => {}
        }
    }

    Ok(if is_index { Sitemap::Index(entries) } else { Sitemap::Urls(entries) })
}

/// Format W3C Datetime yang dipakai sitemap: `2024-05-01` atau RFC 3339 penuh
fn parse_w3c_date(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .map(|d| d.and_utc())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use std::io::Write;

    const URLSET: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"
        xmlns:news="http://www.google.com/schemas/sitemap-news/0.9">
  <url><loc>https://ex.com/a?x=1&amp;y=2</loc><lastmod>2024-05-01</lastmod></url>
  <url><loc><![CDATA[https://ex.com/b]]></loc>
    <news:news><news:publication_date>2024-05-02T10:00:00+07:00</news:publication_date></news:news>
  </url>
  <url><loc>  </loc></url>
</urlset>"#;

    #[test]
    fn parses_urlset_with_entities_cdata_and_news_dates() {
        let Sitemap::Urls(urls) = parse_sitemap(URLSET.as_bytes()).unwrap() else { panic!("expected urlset") };
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[0].loc, "https://ex.com/a?x=1&y=2");
        assert_eq!(urls[0].lastmod.unwrap().to_rfc3339(), "2024-05-01T00:00:00+00:00");
        assert_eq!(urls[1].loc, "https://ex.com/b");
        assert_eq!(urls[1].lastmod.unwrap().to_rfc3339(), "2024-05-02T03:00:00+00:00");
    }

    #[test]
    fn parses_index() {
        let xml = r#"<sitemapindex xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
            <sitemap><loc>https://ex.com/s1.xml.gz</loc><lastmod>2024-01-01</lastmod></sitemap>
            <sitemap><loc>https://ex.com/s2.xml</loc></sitemap></sitemapindex>"#;
        let Sitemap::Index(children) = parse_sitemap(xml.as_bytes()).unwrap() else { panic!("expected index") };
        assert_eq!(children.iter().map(|c| c.loc.as_str()).collect::<Vec<_>>(), ["https://ex.com/s1.xml.gz", "https://ex.com/s2.xml"]);
    }

    #[test]
    fn parses_gzipped_and_text_sitemaps() {
        let mut gz = GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(URLSET.as_bytes()).unwrap();
        let Sitemap::Urls(urls) = parse_sitemap(&gz.finish().unwrap()).unwrap() else { panic!() };
        assert_eq!(urls.len(), 2);

        let Sitemap::Urls(urls) = parse_sitemap(b"https://ex.com/1\n\nnot-a-url\nhttps://ex.com/2\n").unwrap() else { panic!() };
        assert_eq!(urls.len(), 2);
    }

    #[test]
    fn malformed_xml_is_an_error_not_a_panic() {
        assert!(parse_sitemap(b"<urlset><url><loc>x</url></urlset>").is_err());
    }
}
