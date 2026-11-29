use crate::client::HttpFetcher;
use crate::robots::Robots;
use crate::sitemap::{parse_sitemap, Sitemap};
use chrono::{DateTime, Utc};
use eay_scraper_core::error::{Result, ScraperError};
use eay_scraper_core::url_norm::normalize_url;
use scraper::{Html, Selector};
use std::collections::{BinaryHeap, HashSet};
use std::time::Duration;
use tracing::{debug, info, warn};
use url::Url;

/// Token user-agent untuk pencocokan grup robots.txt
pub const ROBOTS_AGENT: &str = "eay-scraper";

/// Ekstensi yang jelas bukan halaman HTML — tidak perlu di-fetch untuk link following
const SKIP_EXT: &[&str] = &[
    ".jpg", ".jpeg", ".png", ".gif", ".webp", ".svg", ".ico", ".pdf", ".zip", ".gz", ".mp4", ".mp3",
    ".css", ".js", ".json", ".xml", ".rss", ".woff", ".woff2",
];

#[derive(Debug, Clone)]
pub struct CrawlConfig {
    /// 0 = hanya sitemap; >0 = ikuti link HTML sampai kedalaman ini
    pub max_depth: u32,
    /// Batas total URL yang ditemukan
    pub max_pages: usize,
    /// Batas sitemap yang diproses (termasuk anak dari sitemap index)
    pub max_sitemaps: usize,
    /// Jeda minimum antar request ke host (ditimpa `Crawl-delay` bila lebih besar)
    pub base_delay: Duration,
}

impl Default for CrawlConfig {
    fn default() -> Self {
        Self {
            max_depth: 1,
            max_pages: 500,
            max_sitemaps: 50,
            base_delay: Duration::from_millis(500),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DiscoveredUrl {
    pub url: String,
    pub depth: u32,
    pub lastmod: Option<DateTime<Utc>>,
}

/// Prioritas frontier: konten lebih segar dulu, lalu yang lebih dangkal
#[derive(Debug, PartialEq, Eq)]
struct FrontierItem(DiscoveredUrl);

impl Ord for FrontierItem {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .lastmod
            .cmp(&other.0.lastmod)
            .then_with(|| other.0.depth.cmp(&self.0.depth))
            .then_with(|| other.0.url.cmp(&self.0.url))
    }
}
impl PartialOrd for FrontierItem {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Crawler sopan untuk satu host: robots.txt -> sitemap (index, gzip, news) -> link following.
pub struct Crawler<'a> {
    fetcher: &'a HttpFetcher,
    config: CrawlConfig,
}

impl<'a> Crawler<'a> {
    pub fn new(fetcher: &'a HttpFetcher, config: CrawlConfig) -> Self {
        Self { fetcher, config }
    }

    /// `target` boleh domain polos (`example.com`) atau URL (`https://example.com`)
    pub async fn crawl(&self, target: &str) -> Result<Vec<DiscoveredUrl>> {
        let root = parse_root(target)?;
        let host = root.host_str().unwrap_or_default().to_string();
        let mut politeness = Politeness::new(self.config.base_delay);

        let robots = match self
            .fetcher
            .fetch_text_with_delay(root.join("/robots.txt")?.as_str(), Some(politeness.delay))
            .await
        {
            Ok(txt) => Robots::parse(&txt, ROBOTS_AGENT),
            Err(e) => robots_on_error(&host, &e)?,
        };
        politeness.set_floor(robots.crawl_delay);

        let mut seen: HashSet<String> = HashSet::new();
        let mut found: Vec<DiscoveredUrl> = Vec::new();
        let mut frontier: BinaryHeap<FrontierItem> = BinaryHeap::new();

        // 1. Sitemap
        let mut sitemap_queue: Vec<String> = if robots.sitemaps.is_empty() {
            vec![root.join("/sitemap.xml")?.to_string()]
        } else {
            robots.sitemaps.clone()
        };
        let mut sitemaps_seen = HashSet::new();
        while let Some(sm_url) = sitemap_queue.pop() {
            if sitemaps_seen.len() >= self.config.max_sitemaps || !sitemaps_seen.insert(sm_url.clone()) {
                continue;
            }
            let raw = match self.fetcher.fetch_bytes(&sm_url, Some(politeness.delay)).await {
                Ok(b) => {
                    politeness.on_success();
                    b
                }
                Err(e) => {
                    politeness.on_error(&e);
                    warn!("sitemap fetch failed {sm_url}: {e}");
                    continue;
                }
            };
            match parse_sitemap(&raw) {
                Ok(Sitemap::Index(children)) => sitemap_queue.extend(children.into_iter().map(|c| c.loc)),
                Ok(Sitemap::Urls(entries)) => {
                    for e in entries {
                        self.admit(&e.loc, 0, e.lastmod, &host, &robots, &mut seen, &mut found, &mut frontier);
                    }
                }
                Err(e) => warn!("sitemap parse failed {sm_url}: {e}"),
            }
        }
        info!("[{host}] {} URLs from {} sitemaps", found.len(), sitemaps_seen.len());

        // 2. Tanpa sitemap -> mulai dari homepage
        if found.is_empty() {
            self.admit(root.as_str(), 0, None, &host, &robots, &mut seen, &mut found, &mut frontier);
        }

        // 3. Link following
        if self.config.max_depth > 0 {
            let mut fetched = 0;
            while let Some(FrontierItem(item)) = frontier.pop() {
                if found.len() >= self.config.max_pages || fetched >= self.config.max_pages {
                    break;
                }
                if item.depth >= self.config.max_depth || looks_like_asset(&item.url) {
                    continue;
                }
                fetched += 1;
                let html = match self.fetcher.fetch_text_with_delay(&item.url, Some(politeness.delay)).await {
                    Ok(h) => {
                        politeness.on_success();
                        h
                    }
                    Err(e) => {
                        politeness.on_error(&e);
                        debug!("crawl fetch failed {}: {e}", item.url);
                        continue;
                    }
                };
                for link in extract_links(&html, &item.url) {
                    self.admit(&link, item.depth + 1, None, &host, &robots, &mut seen, &mut found, &mut frontier);
                }
            }
        }

        found.truncate(self.config.max_pages);
        info!("[{host}] crawl done: {} URLs discovered", found.len());
        Ok(found)
    }

    /// Terima URL ke hasil + frontier bila: http(s), host sama, diizinkan robots, belum pernah dilihat
    #[allow(clippy::too_many_arguments)]
    fn admit(
        &self,
        raw: &str,
        depth: u32,
        lastmod: Option<DateTime<Utc>>,
        host: &str,
        robots: &Robots,
        seen: &mut HashSet<String>,
        found: &mut Vec<DiscoveredUrl>,
        frontier: &mut BinaryHeap<FrontierItem>,
    ) {
        if found.len() >= self.config.max_pages {
            return;
        }
        let Ok(canonical) = normalize_url(raw) else { return };
        let Ok(u) = Url::parse(&canonical) else { return };
        if !matches!(u.scheme(), "http" | "https") || !same_site(u.host_str().unwrap_or(""), host) {
            return;
        }
        let path_q = match u.query() {
            Some(q) => format!("{}?{q}", u.path()),
            None => u.path().to_string(),
        };
        if !robots.is_allowed(&path_q) || !seen.insert(canonical.clone()) {
            return;
        }
        let d = DiscoveredUrl { url: canonical, depth, lastmod };
        found.push(d.clone());
        frontier.push(FrontierItem(d));
    }
}

/// RFC 9309 §2.3.1: robots.txt 4xx = tidak ada aturan (boleh semua);
/// 5xx / tidak terjangkau = anggap dilarang semua, jadi crawl dihentikan.
fn robots_on_error(host: &str, e: &ScraperError) -> Result<Robots> {
    match e {
        ScraperError::HttpStatus { code, .. } if (400..500).contains(code) => {
            debug!("robots.txt {code} for {host}: no rules");
            Ok(Robots::allow_all())
        }
        _ => Err(ScraperError::Network(format!(
            "robots.txt unreachable for {host} ({e}); treating site as disallowed"
        ))),
    }
}

/// Backoff dinamis per host: dobel saat 429/5xx/timeout, turun perlahan saat sukses
struct Politeness {
    floor: Duration,
    delay: Duration,
}

impl Politeness {
    fn new(base: Duration) -> Self {
        Self { floor: base, delay: base }
    }
    fn set_floor(&mut self, crawl_delay: Option<Duration>) {
        if let Some(d) = crawl_delay {
            self.floor = self.floor.max(d.min(Duration::from_secs(30)));
            self.delay = self.delay.max(self.floor);
        }
    }
    fn on_success(&mut self) {
        self.delay = (self.delay * 3 / 4).max(self.floor);
    }
    fn on_error(&mut self, e: &ScraperError) {
        let overloaded = match e {
            ScraperError::HttpStatus { code, .. } => *code == 429 || *code >= 500,
            ScraperError::Network(_) => true,
            _ => false,
        };
        if overloaded {
            self.delay = (self.delay * 2).max(Duration::from_millis(250)).min(Duration::from_secs(60));
        }
    }
}

fn parse_root(target: &str) -> Result<Url> {
    let with_scheme = if target.contains("://") { target.to_string() } else { format!("https://{target}") };
    let mut u = Url::parse(&with_scheme)?;
    u.set_path("/");
    u.set_query(None);
    u.set_fragment(None);
    Ok(u)
}

/// `www.ex.com` dan `ex.com` dianggap satu situs
fn same_site(a: &str, b: &str) -> bool {
    a.trim_start_matches("www.") == b.trim_start_matches("www.")
}

fn looks_like_asset(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    SKIP_EXT.iter().any(|e| path.ends_with(e))
}

fn extract_links(html: &str, base: &str) -> Vec<String> {
    let Ok(base) = Url::parse(base) else { return vec![] };
    let doc = Html::parse_document(html);
    let sel = Selector::parse("a[href]").expect("static selector");
    doc.select(&sel)
        .filter_map(|a| a.value().attr("href"))
        .filter(|h| !h.starts_with("javascript:") && !h.starts_with("mailto:") && !h.starts_with('#'))
        .filter_map(|h| base.join(h).ok())
        .map(|u| u.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::ProxyPool;
    use flate2::write::GzEncoder;
    use std::collections::HashMap;
    use std::io::Write;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    type Routes = HashMap<&'static str, (u16, Vec<u8>)>;

    /// Server HTTP mini. `routes` menerima base URL server agar sitemap bisa memuat URL absolut.
    async fn serve(routes: impl FnOnce(&str) -> Routes) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes = Arc::new(routes(&base));
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let (status, body) = routes.get(path.as_str()).cloned().unwrap_or((404, b"nope".to_vec()));
                    let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });
        base
    }

    fn gzip(s: &str) -> Vec<u8> {
        let mut gz = GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(s.as_bytes()).unwrap();
        gz.finish().unwrap()
    }

    fn cfg(max_depth: u32) -> CrawlConfig {
        CrawlConfig { max_depth, base_delay: Duration::ZERO, ..Default::default() }
    }

    fn paths(found: &[DiscoveredUrl]) -> Vec<(String, u32)> {
        found.iter().map(|d| (Url::parse(&d.url).unwrap().path().to_string(), d.depth)).collect()
    }

    #[tokio::test]
    async fn sitemap_index_gzip_robots_and_freshness() {
        let url = serve(|b| {
            HashMap::from([
                ("/robots.txt", (200, format!("User-agent: *\nDisallow: /private\nSitemap: {b}/index.xml\n").into_bytes())),
                ("/index.xml", (200, format!(
                    "<sitemapindex><sitemap><loc>{b}/old.xml.gz</loc></sitemap><sitemap><loc>{b}/news.xml</loc></sitemap></sitemapindex>"
                ).into_bytes())),
                ("/news.xml", (200, format!(
                    "<urlset><url><loc>{b}/fresh</loc><lastmod>2024-06-01</lastmod></url>\
                     <url><loc>{b}/private/x</loc></url><url><loc>https://other.test/x</loc></url>\
                     <url><loc>{b}/fresh?utm_source=x</loc></url></urlset>"
                ).into_bytes())),
                ("/old.xml.gz", (200, gzip(&format!("<urlset><url><loc>{b}/old</loc><lastmod>2020-01-01</lastmod></url></urlset>")))),
            ])
        })
        .await;
        let f = HttpFetcher::new(ProxyPool::new(), Duration::ZERO);
        let mut found = paths(&Crawler::new(&f, cfg(0)).crawl(&url).await.unwrap());
        found.sort();
        // robots-disallowed, host asing, dan duplikat tracking-param tersaring
        assert_eq!(found, [("/fresh".into(), 0), ("/old".into(), 0)]);
    }

    #[tokio::test]
    async fn follows_links_with_depth_limit_and_cycle_detection() {
        let url = serve(|_| {
            HashMap::from([
                ("/", (200, br#"<a href="/a">a</a><a href="/b#x">b</a><a href="mailto:x@y">m</a><a href="/img.png">i</a>"#.to_vec())),
                ("/a", (200, br#"<a href="/">home</a><a href="/a/deep">deep</a>"#.to_vec())),
                ("/b", (500, b"down".to_vec())),
                ("/a/deep", (200, br#"<a href="/too-deep">x</a>"#.to_vec())),
            ])
        })
        .await;
        let f = HttpFetcher::new(ProxyPool::new(), Duration::ZERO);
        let mut found = paths(&Crawler::new(&f, cfg(2)).crawl(&url).await.unwrap());
        found.sort();
        assert_eq!(
            found,
            [("/".into(), 0), ("/a".into(), 1), ("/a/deep".into(), 2), ("/b".into(), 1), ("/img.png".into(), 1)]
        );
    }

    #[tokio::test]
    async fn robots_5xx_disallows_crawl_but_404_allows() {
        let down = serve(|_| HashMap::from([("/robots.txt", (503, b"busy".to_vec()))])).await;
        let f = HttpFetcher::new(ProxyPool::new(), Duration::ZERO);
        assert!(Crawler::new(&f, cfg(0)).crawl(&down).await.is_err());

        let missing = serve(|_| HashMap::from([("/", (200, b"<p>home</p>".to_vec()))])).await;
        assert_eq!(paths(&Crawler::new(&f, cfg(0)).crawl(&missing).await.unwrap()), [("/".into(), 0)]);
    }

    #[test]
    fn politeness_backs_off_and_recovers() {
        let mut p = Politeness::new(Duration::from_millis(100));
        p.set_floor(Some(Duration::from_millis(400)));
        assert_eq!(p.delay, Duration::from_millis(400));
        p.on_error(&ScraperError::HttpStatus { code: 429, message: String::new() });
        assert_eq!(p.delay, Duration::from_millis(800));
        p.on_error(&ScraperError::HttpStatus { code: 404, message: String::new() });
        assert_eq!(p.delay, Duration::from_millis(800), "404 is not overload");
        for _ in 0..3 {
            p.on_success();
        }
        assert_eq!(p.delay, Duration::from_millis(400), "never below crawl-delay floor");
    }
}
