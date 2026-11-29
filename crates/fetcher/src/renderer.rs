use async_trait::async_trait;
use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::handler::viewport::Viewport;
use chromiumoxide::layout::Point;
use chromiumoxide::Page;
use rand::Rng;
use eay_scraper_core::error::{Result, ScraperError};
use eay_scraper_core::pipeline::{PageRenderer, RenderOptions, RenderedPage};
use futures::StreamExt;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::OnceCell;
use tracing::{debug, warn};
use url::Url;

/// Konfigurasi peluncuran Chromium headless
#[derive(Debug, Clone)]
pub struct ChromeRendererConfig {
    pub headless: bool,
    pub viewport: (u32, u32),
    /// Path Chrome/Chromium; `None` = auto-detect
    pub executable: Option<PathBuf>,
    pub launch_timeout: Duration,
    /// Masking fingerprint otomasi + perilaku mirip manusia (jitter viewport, gerak mouse, jeda acak)
    pub stealth: bool,
    /// Proxy upstream tanpa kredensial (`scheme://host:port`) untuk semua tab
    pub proxy: Option<String>,
}

impl Default for ChromeRendererConfig {
    fn default() -> Self {
        Self {
            headless: true,
            viewport: (1366, 900),
            executable: None,
            launch_timeout: Duration::from_secs(20),
            stealth: true,
            proxy: None,
        }
    }
}

/// `PageRenderer` berbasis Chrome DevTools Protocol.
/// Browser di-launch sekali secara lazy saat render pertama, lalu tiap render memakai tab baru.
pub struct ChromeRenderer {
    config: ChromeRendererConfig,
    browser: OnceCell<Browser>,
}

impl ChromeRenderer {
    pub fn new(config: ChromeRendererConfig) -> Self {
        Self {
            config,
            browser: OnceCell::new(),
        }
    }

    async fn browser(&self) -> Result<&Browser> {
        self.browser
            .get_or_try_init(|| async {
                let (w, h) = if self.config.stealth {
                    jitter_viewport(self.config.viewport, &mut rand::thread_rng())
                } else {
                    self.config.viewport
                };
                let mut builder = BrowserConfig::builder()
                    .window_size(w, h)
                    .viewport(Viewport {
                        width: w,
                        height: h,
                        ..Default::default()
                    })
                    .launch_timeout(self.config.launch_timeout)
                    // Profile unik per instance: default chromiumoxide berbagi dir → SingletonLock bentrok
                    .user_data_dir(std::env::temp_dir().join(format!(
                        "eay-chrome-{}-{}",
                        std::process::id(),
                        self as *const Self as usize
                    )));
                if let Some(proxy) = &self.config.proxy {
                    builder = builder.arg(format!("--proxy-server={proxy}"));
                }
                if self.config.stealth {
                    builder = builder.arg("--disable-blink-features=AutomationControlled");
                }
                if !self.config.headless {
                    builder = builder.with_head();
                }
                if let Some(exe) = &self.config.executable {
                    builder = builder.chrome_executable(exe);
                }
                let cfg = builder.build().map_err(ScraperError::Render)?;
                let (browser, mut handler) = Browser::launch(cfg)
                    .await
                    .map_err(|e| ScraperError::Render(format!("launch failed: {e}")))?;
                // Handler CDP wajib terus di-poll di task terpisah agar runtime tidak ter-block
                tokio::spawn(async move {
                    while let Some(ev) = handler.next().await {
                        if let Err(e) = ev {
                            debug!("CDP handler event error: {e}");
                        }
                    }
                });
                Ok(browser)
            })
            .await
    }

    async fn render_inner(&self, url: &Url, opts: &RenderOptions) -> Result<RenderedPage> {
        let browser = self.browser().await?;
        let page = browser.new_page("about:blank").await.map_err(render_err)?;

        // Timeout membungkus kerja di tab saja, agar tab tetap ditutup saat waktu habis
        let work = async {
            if self.config.stealth {
                apply_stealth(browser, &page).await?;
            }
            page.goto(url.as_str()).await.map_err(render_err)?;
            page.wait_for_navigation().await.map_err(render_err)?;

            if let Some(sel) = &opts.wait_for_selector {
                let js = format!(
                    "new Promise((ok, fail) => {{ const s = {sel}; const t0 = Date.now(); \
                     (function poll() {{ if (document.querySelector(s)) return ok(true); \
                     if (Date.now() - t0 > {ms}) return fail('selector timeout: ' + s); \
                     setTimeout(poll, 100); }})(); }})",
                    sel = serde_json::to_string(sel).unwrap_or_default(),
                    ms = opts.timeout.as_millis()
                );
                page.evaluate(js).await.map_err(render_err)?;
            }

            for _ in 0..opts.scroll_passes {
                page.evaluate(
                    "new Promise(ok => { window.scrollTo(0, document.body.scrollHeight); setTimeout(() => ok(true), 600); })",
                )
                .await
                .map_err(render_err)?;
            }

            if self.config.stealth {
                humanize(&page).await?;
            }

            if let Some(script) = &opts.script {
                page.evaluate(script.as_str()).await.map_err(render_err)?;
            }

            let html = page.content().await.map_err(render_err)?;
            let final_url = page
                .url()
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| url.to_string());
            Ok(RenderedPage { final_url, html })
        };
        let result = tokio::time::timeout(opts.timeout, work)
            .await
            .unwrap_or_else(|_| Err(ScraperError::Render(format!("render timeout after {:?}: {url}", opts.timeout))));

        if let Err(e) = page.close().await {
            warn!("Failed to close tab for {url}: {e}");
        }
        result
    }
}

/// Ukuran viewport diacak ±8% agar tiap instance tidak punya fingerprint layar identik
fn jitter_viewport((w, h): (u32, u32), rng: &mut impl Rng) -> (u32, u32) {
    let mut j = |v: u32| (v as f64 * rng.gen_range(0.92..=1.08)).round() as u32;
    (j(w), j(h))
}

const STEALTH_EXTRA_JS: &str = "
    Object.defineProperty(Object.getPrototypeOf(navigator), 'languages', { get: () => ['id-ID', 'id', 'en-US', 'en'] });
";

/// Pasang evasions sebelum navigasi (script berlaku di setiap dokumen baru)
async fn apply_stealth(browser: &Browser, page: &Page) -> Result<()> {
    // UA asli dari Chrome yang terpasang, tanpa penanda "HeadlessChrome" (versi tetap konsisten)
    let ua = browser
        .user_agent()
        .await
        .map_err(render_err)?
        .replace("HeadlessChrome", "Chrome");
    page.enable_stealth_mode_with_agent(&ua).await.map_err(render_err)?;
    page.evaluate_on_new_document(STEALTH_EXTRA_JS).await.map_err(render_err)?;
    Ok(())
}

/// Gerakan mouse bertahap ke beberapa titik acak dengan jeda variatif, seperti pembaca sungguhan
async fn humanize(page: &Page) -> Result<()> {
    let steps: Vec<(f64, f64, u64)> = {
        let mut rng = rand::thread_rng();
        (0..rng.gen_range(3..=6))
            .map(|_| (rng.gen_range(50.0..900.0), rng.gen_range(50.0..700.0), rng.gen_range(40..220)))
            .collect()
    };
    for (x, y, delay_ms) in steps {
        page.move_mouse(Point { x, y }).await.map_err(render_err)?;
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
    Ok(())
}

fn render_err(e: chromiumoxide::error::CdpError) -> ScraperError {
    ScraperError::Render(e.to_string())
}

#[async_trait]
impl PageRenderer for ChromeRenderer {
    async fn render_page(&self, url: &Url, options: &RenderOptions) -> Result<RenderedPage> {
        self.render_inner(url, options).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Butuh Chrome terpasang: `cargo test -p eay-scraper-fetcher -- --ignored`
    #[tokio::test]
    #[ignore]
    async fn renders_js_generated_dom() {
        let r = ChromeRenderer::new(ChromeRendererConfig::default());
        let url = Url::parse(
            "data:text/html,<div id=root></div><script>setTimeout(()=>{document.getElementById('root').innerHTML='<p class=ok>hydrated</p>'},200)</script>",
        )
        .unwrap();
        let opts = RenderOptions {
            wait_for_selector: Some("p.ok".into()),
            ..Default::default()
        };
        let page = r.render_page(&url, &opts).await.unwrap();
        assert!(page.html.contains("hydrated"), "{}", page.html);
    }

    #[test]
    fn viewport_jitter_stays_within_bounds() {
        let mut rng = rand::thread_rng();
        for _ in 0..200 {
            let (w, h) = jitter_viewport((1000, 1000), &mut rng);
            assert!((920..=1080).contains(&w) && (920..=1080).contains(&h), "{w}x{h}");
        }
    }

    #[tokio::test]
    #[ignore]
    async fn stealth_masks_automation_signals() {
        let r = ChromeRenderer::new(ChromeRendererConfig::default());
        let url = Url::parse("data:text/html,<p>x</p>").unwrap();
        let opts = RenderOptions {
            script: Some(
                "document.body.dataset.probe = JSON.stringify({ wd: navigator.webdriver, ua: navigator.userAgent, \
                 plugins: navigator.plugins.length, langs: navigator.languages, chrome: typeof window.chrome })"
                    .into(),
            ),
            ..Default::default()
        };
        let html = r.render_page(&url, &opts).await.unwrap().html;
        assert!(html.contains("&quot;wd&quot;:false"), "{html}");
        assert!(!html.contains("HeadlessChrome"), "{html}");
        assert!(!html.contains("&quot;plugins&quot;:0"), "{html}");
        assert!(html.contains("id-ID"), "{html}");
        assert!(html.contains("&quot;chrome&quot;:&quot;object&quot;"), "{html}");
    }

    #[tokio::test]
    #[ignore]
    async fn missing_selector_errors_instead_of_hanging() {
        let r = ChromeRenderer::new(ChromeRendererConfig::default());
        let url = Url::parse("data:text/html,<p>static</p>").unwrap();
        let opts = RenderOptions {
            timeout: Duration::from_secs(3),
            wait_for_selector: Some("#never".into()),
            ..Default::default()
        };
        assert!(r.render_page(&url, &opts).await.is_err());
    }
}
