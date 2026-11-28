use async_trait::async_trait;
use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::handler::viewport::Viewport;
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
}

impl Default for ChromeRendererConfig {
    fn default() -> Self {
        Self {
            headless: true,
            viewport: (1366, 900),
            executable: None,
            launch_timeout: Duration::from_secs(20),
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
                let (w, h) = self.config.viewport;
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

        let result = async {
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
        }
        .await;

        if let Err(e) = page.close().await {
            warn!("Failed to close tab for {url}: {e}");
        }
        result
    }
}

fn render_err(e: chromiumoxide::error::CdpError) -> ScraperError {
    ScraperError::Render(e.to_string())
}

#[async_trait]
impl PageRenderer for ChromeRenderer {
    async fn render_page(&self, url: &Url, options: &RenderOptions) -> Result<RenderedPage> {
        tokio::time::timeout(options.timeout, self.render_inner(url, options))
            .await
            .map_err(|_| ScraperError::Render(format!("render timeout after {:?}: {url}", options.timeout)))?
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
