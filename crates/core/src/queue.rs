use crate::error::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Jenis pekerjaan scraping yang bisa diantrekan
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JobKind {
    /// Sweep satu provider (feed discovery -> fetch -> simpan)
    Provider { provider_id: String },
    /// Scrape satu URL
    Url { url: String, recipe_id: Option<String> },
    /// Crawl satu domain lalu antrekan URL baru sebagai job `Url`
    Crawl { target: String, max_depth: u32, max_pages: usize, recipe_id: Option<String> },
}

impl JobKind {
    /// Kunci dedup: job identik yang masih pending/leased tidak diantrekan dua kali
    pub fn dedupe_key(&self) -> String {
        match self {
            JobKind::Provider { provider_id } => format!("provider:{provider_id}"),
            JobKind::Url { url, .. } => format!("url:{url}"),
            JobKind::Crawl { target, .. } => format!("crawl:{target}"),
        }
    }

    /// Label pendek untuk metrics / log
    pub fn label(&self) -> &'static str {
        match self {
            JobKind::Provider { .. } => "provider",
            JobKind::Url { .. } => "url",
            JobKind::Crawl { .. } => "crawl",
        }
    }
}

/// Job yang sedang di-lease oleh worker
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub kind: JobKind,
    /// Percobaan ke berapa (termasuk lease saat ini)
    pub attempts: u32,
    pub max_attempts: u32,
}

/// Job yang menyerah setelah `max_attempts` dan dipindah ke dead-letter queue
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadJob {
    pub id: String,
    pub kind: JobKind,
    pub attempts: u32,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct QueueStats {
    pub pending: usize,
    pub leased: usize,
    pub done: usize,
    pub dead: usize,
}

/// Abstraksi antrean job. Implementasi: SQLite (default). Backend lain (Redis, NATS, ...)
/// cukup implement trait ini lalu didaftarkan di factory `open_queue` milik daemon.
#[async_trait]
pub trait QueueBackend: Send + Sync {
    /// Antrekan job. `None` jika job identik masih pending/leased (dedup).
    async fn enqueue(&self, kind: JobKind, max_attempts: u32) -> Result<Option<String>>;

    /// Klaim satu job siap jalan secara eksklusif. Jika tidak di-ack/nack sebelum
    /// `visibility` habis (misal worker crash), job otomatis bisa diklaim worker lain.
    async fn lease(&self, worker_id: &str, visibility: Duration) -> Result<Option<Job>>;

    /// Tandai job selesai. No-op bila lease sudah berpindah ke worker lain.
    async fn ack(&self, job_id: &str, worker_id: &str) -> Result<()>;

    /// Tandai job gagal: dijadwalkan ulang dengan backoff, atau masuk DLQ jika percobaan habis.
    /// No-op bila lease sudah berpindah ke worker lain.
    async fn nack(&self, job_id: &str, worker_id: &str, error: &str) -> Result<()>;

    async fn stats(&self) -> Result<QueueStats>;

    async fn dead_letters(&self, limit: usize) -> Result<Vec<DeadJob>>;
}
