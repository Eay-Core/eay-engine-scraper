use crate::config::DaemonConfig;
use crate::watcher::RecipeRegistry;
use chrono::Utc;
use eay_scraper_core::error::Result;
use eay_scraper_core::extractor::DefaultExtractor;
use eay_scraper_core::model::{Article, IngestionBatch};
use eay_scraper_core::pipeline::{Extractor, Fetcher, PageRenderer, RenderOptions, StorageSink};
use eay_scraper_core::queue::{JobKind, QueueBackend};
use eay_scraper_core::recipe::Recipe;
use eay_scraper_core::url_norm::normalize_url;
use eay_scraper_core::url_norm::hash_canonical_url;
use eay_scraper_fetcher::{CrawlConfig, Crawler, DiscoveredUrl, HttpFetcher, ProxyPool};
use eay_scraper_storage_sqlite::SqliteStorage;
use futures::future::join_all;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tracing::{error, info, warn};

/// Orchestrator utama scraping runtime yang menjalankan discovery, deduplikasi,
/// fetching, extracting, dan penyimpanan
#[derive(Clone)]
pub struct EngineRuntime {
    config: DaemonConfig,
    recipes: RecipeRegistry,
    fetcher: Arc<HttpFetcher>,
    /// `None` bila build tanpa fitur `headless` atau proxy butuh kredensial
    renderer: Option<Arc<dyn PageRenderer>>,
    extractor: Arc<DefaultExtractor>,
    storage: SqliteStorage,
    queue: Arc<dyn QueueBackend>,
}

impl EngineRuntime {
    pub async fn new(config: DaemonConfig) -> Result<Self> {
        let recipes = RecipeRegistry::new(&config.recipes_dir);
        recipes.load_all().await?;

        let storage = SqliteStorage::open(&config.db_path)?;
        let queue = crate::queue::open_queue(config.queue_url.as_deref(), &config.db_path)?;
        let fetcher = Arc::new(HttpFetcher::new(
            ProxyPool::from_proxies(config.proxies.clone()),
            Duration::from_millis(800),
        ));
        let extractor = Arc::new(DefaultExtractor::new());
        let renderer = build_renderer(&config.proxies);

        Ok(Self {
            config,
            recipes,
            fetcher,
            renderer,
            extractor,
            storage,
            queue,
        })
    }

    pub fn storage(&self) -> &SqliteStorage {
        &self.storage
    }

    pub fn recipes(&self) -> &RecipeRegistry {
        &self.recipes
    }

    pub fn config(&self) -> &DaemonConfig {
        &self.config
    }

    pub fn proxy_health(&self) -> Vec<eay_scraper_fetcher::proxy::ProxyHealth> {
        self.fetcher.proxy_health()
    }

    pub fn queue(&self) -> &Arc<dyn QueueBackend> {
        &self.queue
    }

    /// Antrekan satu job. `None` jika job identik masih menunggu/berjalan.
    pub async fn enqueue(&self, kind: JobKind) -> Result<Option<String>> {
        self.queue.enqueue(kind, self.config.job_max_attempts).await
    }

    /// Jalankan satu job dari antrean
    async fn execute_job(&self, kind: &JobKind) -> Result<()> {
        match kind {
            JobKind::Provider { provider_id } => {
                let recipe = self.recipes.get_recipe(provider_id).await.ok_or_else(|| {
                    eay_scraper_core::ScraperError::Recipe(format!("recipe not found: {provider_id}"))
                })?;
                let batch = self.run_provider(&recipe).await?;
                // Semua item gagal = kemungkinan situs down/ban -> retry nanti
                metrics::counter!("eay_articles_saved_total", "provider" => provider_id.clone())
                    .increment(batch.new_items as u64);
                if batch.new_items == 0 && batch.failed_items > 0 {
                    return Err(eay_scraper_core::ScraperError::Internal(format!(
                        "all {} items failed for {provider_id}",
                        batch.failed_items
                    )));
                }
                Ok(())
            }
            JobKind::Url { url, recipe_id } => {
                self.scrape_single_url(url, recipe_id.as_deref()).await.map(|_| ())
            }
            JobKind::Crawl { target, max_depth, max_pages, recipe_id } => {
                let cfg = CrawlConfig { max_depth: *max_depth, max_pages: *max_pages, ..Default::default() };
                let report = self.crawl_domain(target, cfg, recipe_id.as_deref(), true).await?;
                info!("Crawl {}: {} discovered, {} enqueued", target, report.discovered, report.enqueued);
                Ok(())
            }
        }
    }

    /// Worker: tarik job -> jalankan -> ack/nack. Berjalan selamanya.
    pub async fn run_worker(self: Arc<Self>, worker_id: String) {
        let visibility = Duration::from_secs(self.config.job_visibility_secs);
        info!("Queue worker {} started", worker_id);
        loop {
            let job = match self.queue.lease(&worker_id, visibility).await {
                Ok(Some(job)) => job,
                Ok(None) => {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
                Err(e) => {
                    error!("[{}] lease failed: {}", worker_id, e);
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };

            let started = std::time::Instant::now();
            let outcome = self.execute_job(&job.kind).await;
            let res = match &outcome {
                Ok(()) => self.queue.ack(&job.id, &worker_id).await,
                Err(e) => self.queue.nack(&job.id, &worker_id, &e.to_string()).await,
            };
            let kind_label = job.kind.label();
            metrics::counter!("eay_jobs_total", "kind" => kind_label, "ok" => outcome.is_ok().to_string()).increment(1);
            metrics::histogram!("eay_job_duration_seconds", "kind" => kind_label).record(started.elapsed().as_secs_f64());
            info!(
                worker = %worker_id, job = %job.id, attempt = job.attempts, max = job.max_attempts,
                ms = started.elapsed().as_millis() as u64, ok = outcome.is_ok(),
                "job finished {:?}", job.kind
            );
            if let Err(e) = outcome {
                warn!("[{}] job {} failed (attempt {}/{}): {}", worker_id, job.id, job.attempts, job.max_attempts, e);
            }
            if let Err(e) = res {
                error!("[{}] ack/nack failed for {}: {}", worker_id, job.id, e);
            }
        }
    }

    /// Crawl satu domain (robots.txt -> sitemap -> link following).
    /// Bila `enqueue`, URL baru (belum ada di storage) dimasukkan ke antrean sebagai job `Url`.
    pub async fn crawl_domain(
        &self,
        target: &str,
        config: CrawlConfig,
        recipe_id: Option<&str>,
        enqueue: bool,
    ) -> Result<CrawlReport> {
        let discovered = Crawler::new(&self.fetcher, config).crawl(target).await?;
        let mut report = CrawlReport { discovered: discovered.len(), ..Default::default() };
        if enqueue {
            for d in &discovered {
                if self.storage.contains_hash(&hash_canonical_url(&d.url)).await? {
                    report.already_stored += 1;
                    continue;
                }
                let kind = JobKind::Url { url: d.url.clone(), recipe_id: recipe_id.map(str::to_string) };
                if self.enqueue(kind).await?.is_some() {
                    report.enqueued += 1;
                }
            }
        }
        report.urls = discovered;
        Ok(report)
    }

    /// Jalankan scraping untuk satu URL tunggal secara langsung (bisa dengan atau tanpa recipe)
    pub async fn scrape_single_url(&self, raw_url: &str, recipe_id: Option<&str>) -> Result<Article> {
        let canonical = normalize_url(raw_url)?;
        info!("Single URL scrape: {} (canonical: {})", raw_url, canonical);

        let recipe = if let Some(rid) = recipe_id {
            self.recipes.get_recipe(rid).await
        } else {
            None
        };

        let html = fetch_html(&*self.fetcher, self.renderer.as_deref(), &canonical, recipe.as_ref()).await?;
        let article = self.extractor.extract(&html, &canonical, recipe.as_ref())?;

        // Simpan ke storage
        self.storage.save_article(&article).await?;

        Ok(article)
    }

    /// Jalankan scraping lengkap untuk satu Provider Recipe (Feed discovery -> Deduplikasi -> Fetch -> Simpan)
    pub async fn run_provider(&self, recipe: &Recipe) -> Result<IngestionBatch> {
        info!("--- Starting scrape run for [{}] ({}) ---", recipe.id, recipe.name);

        let mut batch = IngestionBatch {
            provider_id: recipe.id.clone(),
            ..Default::default()
        };

        // 1. Discovery: Kumpulkan feed items dari semua endpoint feed yang terdaftar
        let mut discovered_items = Vec::new();
        let mut feed_errors = Vec::new();
        for feed_url in &recipe.feeds {
            match self.fetcher.fetch_feed_items(&recipe.id, feed_url).await {
                Ok(items) => {
                    info!("Found {} items from feed {}", items.len(), feed_url);
                    discovered_items.extend(items);
                }
                Err(e) => {
                    warn!("Error fetching feed {}: {}", feed_url, e);
                    feed_errors.push(format!("{feed_url}: {e}"));
                }
            }
        }

        // Semua feed gagal = provider tidak terjangkau; jangan dilaporkan sebagai sukses kosong
        if !recipe.feeds.is_empty() && feed_errors.len() == recipe.feeds.len() {
            return Err(eay_scraper_core::ScraperError::Network(format!(
                "all feeds failed for {}: {}",
                recipe.id,
                feed_errors.join("; ")
            )));
        }

        batch.total_discovered = discovered_items.len();

        // 2. Deduplikasi: saring item yang sudah pernah disimpan di SQLite
        let mut items_to_fetch = Vec::new();
        for item in discovered_items {
            match self.storage.contains_hash(&item.url_hash).await {
                Ok(true) => {
                    batch.skipped_existing += 1;
                }
                Ok(false) => {
                    items_to_fetch.push(item);
                }
                Err(e) => {
                    warn!("Storage check failed for {}: {}", item.url_hash, e);
                    items_to_fetch.push(item);
                }
            }
        }

        // feed_only: isi sudah ada di feed, simpan langsung tanpa membuka link (tanpa batas 15)
        if recipe.mode == eay_scraper_core::recipe::IngestMode::FeedOnly {
            for item in items_to_fetch {
                let article = Article::from_feed_item(item, recipe.country.clone());
                match self.storage.save_article(&article).await {
                    Ok(()) => {
                        batch.new_items += 1;
                        batch.articles.push(article);
                    }
                    Err(e) => {
                        error!("Failed to save feed item {}: {}", article.canonical_url, e);
                        batch.failed_items += 1;
                    }
                }
            }
            info!("[{}] feed_only: {} saved, {} failed", recipe.id, batch.new_items, batch.failed_items);
            return Ok(batch);
        }

        // Ambil maksimal 15 item terbaru per batch run agar responsif dan tidak memicu ban
        if items_to_fetch.len() > 15 {
            info!("Capping new items to fetch at 15 for safety");
            items_to_fetch.truncate(15);
        }

        info!(
            "[{}] Discovered: {}, Existing (skipped): {}, New to fetch: {}",
            recipe.id, batch.total_discovered, batch.skipped_existing, items_to_fetch.len()
        );

        // 3. Concurrency-controlled deep fetching
        let semaphore = Arc::new(Semaphore::new(self.config.max_concurrent_tasks));
        let mut tasks = Vec::new();

        for item in items_to_fetch {
            let sem = Arc::clone(&semaphore);
            let fetcher = Arc::clone(&self.fetcher);
            let renderer = self.renderer.clone();
            let extractor = Arc::clone(&self.extractor);
            let storage = self.storage.clone();
            let recipe_clone = recipe.clone();

            tasks.push(tokio::spawn(async move {
                let _permit = sem.acquire().await.unwrap();

                match fetch_html(&*fetcher, renderer.as_deref(), &item.canonical_url, Some(&recipe_clone)).await {
                    Ok(html) => {
                        match extractor.extract(&html, &item.canonical_url, Some(&recipe_clone)) {
                            Ok(mut article) => {
                                // Pertahankan metadata dari feed jika artikel belum memilikinya
                                if article.published_at.is_none() {
                                    article.published_at = item.published_at;
                                }
                                if article.byline.is_none() {
                                    article.byline = item.author;
                                }
                                if article.summary.is_none() {
                                    article.summary = item.summary;
                                }

                                if let Err(e) = storage.save_article(&article).await {
                                    error!("Failed to save article {}: {}", article.canonical_url, e);
                                    None
                                } else {
                                    Some(article)
                                }
                            }
                            Err(e) => {
                                warn!("Extraction error for {}: {}", item.canonical_url, e);
                                None
                            }
                        }
                    }
                    Err(e) => {
                        warn!("Fetch error for {}: {}", item.canonical_url, e);
                        None
                    }
                }
            }));
        }

        let results = join_all(tasks).await;
        for res in results {
            if let Ok(Some(article)) = res {
                batch.new_items += 1;
                batch.articles.push(article);
            } else {
                batch.failed_items += 1;
            }
        }

        info!(
            "--- Finished [{}] => {} new articles saved, {} failed ---",
            recipe.id, batch.new_items, batch.failed_items
        );

        Ok(batch)
    }

    /// Jalankan scraping untuk semua provider yang terdaftar dalam registry
    pub async fn run_all_providers(&self) -> Vec<IngestionBatch> {
        let recipes = self.recipes.list_recipes().await;
        let mut batches = Vec::new();

        for recipe in recipes {
            match self.run_provider(&recipe).await {
                Ok(b) => batches.push(b),
                Err(e) => {
                    error!("Error running provider {}: {}", recipe.id, e);
                }
            }
        }

        batches
    }

    /// Background loop daemon: scheduler berkala mengantrekan semua provider,
    /// `queue_workers` worker mengeksekusinya
    pub async fn start_background_loop(self: Arc<Self>) {
        info!(
            "Starting continuous daemon loop with interval: {} seconds, {} workers",
            self.config.scrape_interval_secs, self.config.queue_workers
        );

        for i in 0..self.config.queue_workers.max(1) {
            let worker_id = format!("{}-{}", std::process::id(), i);
            tokio::spawn(Arc::clone(&self).run_worker(worker_id));
        }

        let mut interval = tokio::time::interval(Duration::from_secs(self.config.scrape_interval_secs));
        loop {
            interval.tick().await;
            info!("Daemon tick at {}: running provider sweeps", Utc::now());

            // Reload recipes jika ada file baru di-drop ke folder recipes/
            let _ = self.recipes.load_all().await;

            for recipe in self.recipes.list_recipes().await {
                if let Err(e) = self.enqueue(JobKind::Provider { provider_id: recipe.id.clone() }).await {
                    error!("Failed to enqueue provider {}: {}", recipe.id, e);
                }
            }
        }
    }
}

#[derive(Debug, Default, serde::Serialize)]
pub struct CrawlReport {
    pub discovered: usize,
    pub already_stored: usize,
    pub enqueued: usize,
    pub urls: Vec<DiscoveredUrl>,
}

/// Chrome di-launch lazy saat recipe `requires_js` pertama kali dipakai.
/// Chrome harus lewat proxy yang sama dengan HTTP agar IP asli tidak bocor; `--proxy-server`
/// tidak mendukung `user:pass@`, jadi proxy berkredensial menonaktifkan renderer.
#[cfg(feature = "headless")]
fn build_renderer(proxies: &[String]) -> Option<Arc<dyn PageRenderer>> {
    use eay_scraper_fetcher::{ChromeRenderer, ChromeRendererConfig};
    // shortcut: satu browser = satu proxy (proxy pertama), tanpa rotasi; upgrade bila render volume tinggi
    let proxy = match proxies.first() {
        None => None,
        Some(p) => match url::Url::parse(p) {
            Ok(u) if u.username().is_empty() && u.password().is_none() => Some(p.clone()),
            _ => {
                warn!("Proxy needs credentials; JS rendering disabled, requires_js recipes use HTTP via proxy");
                return None;
            }
        },
    };
    Some(Arc::new(ChromeRenderer::new(ChromeRendererConfig { proxy, ..Default::default() })))
}

#[cfg(not(feature = "headless"))]
fn build_renderer(_proxies: &[String]) -> Option<Arc<dyn PageRenderer>> {
    None
}

/// Ambil HTML artikel: render via headless browser jika recipe `requires_js`,
/// fallback ke HTTP biasa bila render gagal (Chrome tidak ada, timeout, dll).
async fn fetch_html(
    fetcher: &dyn Fetcher,
    renderer: Option<&dyn PageRenderer>,
    url: &str,
    recipe: Option<&Recipe>,
) -> Result<String> {
    if let Some(renderer) = renderer.filter(|_| recipe.is_some_and(|r| r.requires_js)) {
        let parsed = url::Url::parse(url)?;
        match renderer.render_page(&parsed, &RenderOptions::default()).await {
            Ok(page) => return Ok(page.html),
            Err(e) => warn!("JS render failed for {}, falling back to HTTP: {}", url, e),
        }
    }
    fetcher.fetch_text(url).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use eay_scraper_core::error::ScraperError;
    use eay_scraper_core::model::FeedItem;
    use eay_scraper_core::pipeline::RenderedPage;

    struct FakeHttp;
    #[async_trait]
    impl Fetcher for FakeHttp {
        async fn fetch_text(&self, _: &str) -> Result<String> {
            Ok("http".into())
        }
        async fn fetch_feed_items(&self, _: &str, _: &str) -> Result<Vec<FeedItem>> {
            Ok(vec![])
        }
    }

    struct FakeRender(bool);
    #[async_trait]
    impl PageRenderer for FakeRender {
        async fn render_page(&self, url: &url::Url, _: &RenderOptions) -> Result<RenderedPage> {
            if self.0 {
                Ok(RenderedPage { final_url: url.to_string(), html: "js".into() })
            } else {
                Err(ScraperError::Render("boom".into()))
            }
        }
    }

    fn recipe(requires_js: bool) -> Recipe {
        Recipe::from_yaml(&format!(
            "id: t\nname: t\nbase_url: https://x.test\nrequires_js: {requires_js}\nselectors: {{}}\n"
        ))
        .unwrap()
    }

    #[tokio::test]
    async fn routes_by_requires_js_and_falls_back() {
        let u = "https://x.test/a";
        let (ok, fail) = (FakeRender(true), FakeRender(false));
        assert_eq!(fetch_html(&FakeHttp, Some(&ok), u, Some(&recipe(true))).await.unwrap(), "js");
        assert_eq!(fetch_html(&FakeHttp, Some(&fail), u, Some(&recipe(true))).await.unwrap(), "http");
        assert_eq!(fetch_html(&FakeHttp, Some(&ok), u, Some(&recipe(false))).await.unwrap(), "http");
        assert_eq!(fetch_html(&FakeHttp, Some(&ok), u, None).await.unwrap(), "http");
        assert_eq!(fetch_html(&FakeHttp, None, u, Some(&recipe(true))).await.unwrap(), "http");
    }

    #[cfg(feature = "headless")]
    #[test]
    fn credentialed_proxy_disables_renderer_instead_of_leaking_ip() {
        assert!(build_renderer(&[]).is_some());
        assert!(build_renderer(&["http://1.2.3.4:8080".into()]).is_some());
        assert!(build_renderer(&["http://u:p@1.2.3.4:8080".into()]).is_none());
    }
}
