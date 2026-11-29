use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonConfig {
    pub http_host: String,
    pub http_port: u16,
    pub db_path: String,
    pub recipes_dir: String,
    pub scrape_interval_secs: u64,
    pub max_concurrent_tasks: usize,
    /// Backend antrean job, dipilih dari skema URL: `sqlite://<path>` atau `memory://`.
    /// `None` = SQLite di `db_path`. Backend baru didaftarkan di `queue::open_queue`.
    pub queue_url: Option<String>,
    /// Jumlah worker yang menarik job dari antrean per proses
    pub queue_workers: usize,
    /// Percobaan maksimum sebelum job masuk dead-letter queue
    pub job_max_attempts: u32,
    /// Lama job "dipegang" worker sebelum dianggap hilang dan diklaim ulang
    pub job_visibility_secs: u64,
    /// Proxy upstream (`http://`, `https://`, `socks5://`, boleh dengan `user:pass@`). Kosong = direct.
    pub proxies: Vec<String>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            http_host: "127.0.0.1".to_string(),
            http_port: 8089,
            db_path: "scraper.sqlite".to_string(),
            recipes_dir: "recipes".to_string(),
            scrape_interval_secs: 300, // 5 menit per siklus
            max_concurrent_tasks: 4,
            queue_url: None,
            queue_workers: 2,
            job_max_attempts: 3,
            job_visibility_secs: 600,
            proxies: Vec::new(),
        }
    }
}
