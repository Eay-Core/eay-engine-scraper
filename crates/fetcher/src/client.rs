use crate::feed::parse_feed_content;
use crate::limiter::DomainRateLimiter;
use crate::proxy::ProxyPool;
use async_trait::async_trait;
use eay_scraper_core::error::{Result, ScraperError};
use eay_scraper_core::model::FeedItem;
use eay_scraper_core::pipeline::Fetcher;
use rand::seq::SliceRandom;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, USER_AGENT};
use reqwest::Client;
use std::time::Duration;
use tracing::{debug, info, warn};
use url::Url;

/// Daftar User-Agent modern realistis untuk rotasi
const USER_AGENTS: &[&str] = &[
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Safari/537.36",
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 14.5; rv:127.0) Gecko/20100101 Firefox/127.0",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:127.0) Gecko/20100101 Firefox/127.0",
];

/// HTTP Fetcher berkinerja tinggi berbasis `reqwest` dengan connection pool,
/// polite rate limiter, proxy rotation, dan evasive headers.
#[derive(Clone)]
pub struct HttpFetcher {
    client: Client,
    /// Satu client per proxy (reqwest mengikat proxy ke client), key = URL proxy
    proxy_clients: std::sync::Arc<std::collections::HashMap<String, Client>>,
    proxy_pool: ProxyPool,
    limiter: DomainRateLimiter,
    max_retries: u32,
}

impl HttpFetcher {
    /// Panic bila URL proxy tidak valid — validasi konfigurasi saat startup, bukan saat request
    pub fn new(proxy_pool: ProxyPool, default_delay: Duration) -> Self {
        let builder = || {
            Client::builder()
                .timeout(Duration::from_secs(20))
                .pool_idle_timeout(Duration::from_secs(60))
                .pool_max_idle_per_host(10)
        };
        let client = builder().build().expect("Failed to build HTTP client");
        let proxy_clients = proxy_pool
            .urls()
            .map(|u| {
                let proxy = reqwest::Proxy::all(u)
                    .unwrap_or_else(|e| panic!("invalid proxy {}: {e}", crate::proxy::redact(u)));
                (u.to_string(), builder().proxy(proxy).build().expect("Failed to build proxy client"))
            })
            .collect();

        Self {
            client,
            proxy_clients: std::sync::Arc::new(proxy_clients),
            proxy_pool,
            limiter: DomainRateLimiter::new(default_delay),
            max_retries: 3,
        }
    }

    pub fn proxy_health(&self) -> Vec<crate::proxy::ProxyHealth> {
        self.proxy_pool.health()
    }

    /// Pilih User-Agent acak untuk evasive anti-scraping
    fn random_user_agent(&self) -> &'static str {
        let mut rng = rand::thread_rng();
        USER_AGENTS.choose(&mut rng).unwrap_or(&USER_AGENTS[0])
    }

    /// Buat default browser headers
    fn build_headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            USER_AGENT,
            HeaderValue::from_static(self.random_user_agent()),
        );
        headers.insert(
            ACCEPT,
            HeaderValue::from_static(
                "text/html,application/xhtml+xml,application/xml;q=0.9,image/webp,*/*;q=0.8",
            ),
        );
        headers.insert(
            ACCEPT_LANGUAGE,
            HeaderValue::from_static("id-ID,id;q=0.9,en-US;q=0.8,en;q=0.7"),
        );
        headers
    }
}

impl HttpFetcher {
    /// GET dengan rate limit per domain + retry; mengembalikan response sukses (2xx)
    async fn send_with_retry(&self, url: &str, delay: Option<Duration>) -> Result<reqwest::Response> {
        let parsed_url = Url::parse(url)?;
        let domain = parsed_url.host_str().unwrap_or("unknown");

        // Hormati rate limit per domain
        self.limiter.wait(domain, delay).await;

        let mut attempt = 0;
        let mut last_err = String::new();

        while attempt < self.max_retries {
            attempt += 1;
            debug!("Fetching URL: {} (attempt {}/{})", url, attempt, self.max_retries);

            let proxy = self.proxy_pool.next_proxy();
            let client = proxy.as_ref().and_then(|p| self.proxy_clients.get(p)).unwrap_or(&self.client);
            let proxy_label = proxy.as_deref().map(crate::proxy::redact).unwrap_or_else(|| "direct".into());
            let started = std::time::Instant::now();

            let result = client.get(url).headers(self.build_headers()).send().await;
            let status_label = match &result {
                Ok(r) => r.status().as_u16().to_string(),
                Err(e) if e.is_timeout() => "timeout".into(),
                Err(_) => "error".into(),
            };
            metrics::counter!("eay_http_requests_total", "domain" => domain.to_string(), "status" => status_label.clone())
                .increment(1);
            metrics::histogram!("eay_http_request_duration_seconds", "proxy" => proxy_label.clone())
                .record(started.elapsed().as_secs_f64());

            // Hanya sinyal milik proxy: 407 (auth proxy) atau gagal konek/timeout.
            // 403/429 dari situs target bukan salah proxy — kalau dihitung, satu situs anti-bot
            // bisa mengkarantina semua proxy sehat.
            let proxy_ok = matches!(&result, Ok(r) if r.status().as_u16() != 407);
            if let Some(p) = &proxy {
                if proxy_ok {
                    self.proxy_pool.report_success(p);
                } else {
                    self.proxy_pool.report_failure(p);
                }
                metrics::counter!("eay_proxy_requests_total", "proxy" => proxy_label, "ok" => proxy_ok.to_string())
                    .increment(1);
            }

            match result {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        return Ok(resp);
                    } else if status.as_u16() == 429 {
                        warn!("Rate limited (429) on {}, waiting backoff...", domain);
                        tokio::time::sleep(Duration::from_secs(2u64.pow(attempt))).await;
                        last_err = format!("HTTP 429 Rate limited on {}", domain);
                    } else {
                        return Err(ScraperError::HttpStatus {
                            code: status.as_u16(),
                            message: format!("HTTP request failed with status: {}", status),
                        });
                    }
                }
                Err(err) => {
                    warn!("Request error on {}: {:?}, retrying...", url, err);
                    tokio::time::sleep(Duration::from_millis(500 * attempt as u64)).await;
                    last_err = err.to_string();
                }
            }
        }

        Err(ScraperError::Network(format!(
            "Failed after {} attempts to fetch {}: {}",
            self.max_retries, url, last_err
        )))
    }

    /// Ambil body mentah (untuk konten biner seperti `sitemap.xml.gz`).
    /// `delay` menimpa jeda default per domain (misal dari `Crawl-delay` robots.txt).
    pub async fn fetch_bytes(&self, url: &str, delay: Option<Duration>) -> Result<Vec<u8>> {
        let resp = self.send_with_retry(url, delay).await?;
        let bytes = resp.bytes().await.map_err(|e| ScraperError::Network(e.to_string()))?;
        Ok(bytes.to_vec())
    }

    /// Seperti `fetch_text` tapi dengan jeda per domain kustom
    pub async fn fetch_text_with_delay(&self, url: &str, delay: Option<Duration>) -> Result<String> {
        let resp = self.send_with_retry(url, delay).await?;
        resp.text().await.map_err(|e| ScraperError::Network(e.to_string()))
    }
}

impl HttpFetcher {
    /// Graph API Meta: request langsung (bukan lewat send_with_retry) karena URL membawa token
    /// dan send_with_retry me-log URL. Error HTTP API dibaca dari body JSON-nya.
    async fn fetch_meta(&self, platform: crate::meta::MetaPlatform, provider_id: &str) -> Result<Vec<FeedItem>> {
        let token = platform.token_from_env()?;
        let resp = self
            .client
            .get(platform.request_url(&token))
            .send()
            .await
            // without_url: error reqwest memuat URL lengkap (beserta token) bila tidak dibuang
            .map_err(|e| ScraperError::Network(format!("{platform:?} API: {}", e.without_url())))?;
        let body = resp
            .text()
            .await
            .map_err(|e| ScraperError::Network(format!("{platform:?} API: {}", e.without_url())))?;
        crate::meta::parse_meta_response(platform, provider_id, &body)
    }
}

#[async_trait]
impl Fetcher for HttpFetcher {
    async fn fetch_text(&self, url: &str) -> Result<String> {
        self.fetch_text_with_delay(url, None).await
    }

    async fn fetch_feed_items(&self, provider_id: &str, feed_url: &str) -> Result<Vec<FeedItem>> {
        info!("Fetching feed for [{}] from {}", provider_id, feed_url);
        if let Some(platform) = crate::meta::MetaPlatform::from_feed_url(feed_url) {
            return self.fetch_meta(platform, provider_id).await;
        }
        let content = self.fetch_text(feed_url).await?;
        parse_feed_content(provider_id, content.as_bytes())
    }
}
