use eay_scraper_core::error::{Result, ScraperError};
use eay_scraper_core::queue::QueueBackend;
use eay_scraper_storage_sqlite::SqliteQueue;
use std::sync::Arc;

/// Pilih backend antrean dari URL config. Untuk menambah backend (misal Redis):
/// implement `QueueBackend` di crate baru, lalu tambahkan satu arm di sini.
pub fn open_queue(queue_url: Option<&str>, default_db_path: &str) -> Result<Arc<dyn QueueBackend>> {
    let url = queue_url.unwrap_or("");
    let (scheme, rest) = url.split_once("://").unwrap_or(("sqlite", url));
    match scheme {
        "sqlite" => {
            let path = if rest.is_empty() { default_db_path } else { rest };
            Ok(Arc::new(SqliteQueue::open(path)?))
        }
        "memory" => Ok(Arc::new(SqliteQueue::in_memory()?)),
        other => Err(ScraperError::Internal(format!(
            "unsupported queue backend '{other}' (available: sqlite, memory)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_backend_from_scheme() {
        assert!(open_queue(Some("memory://"), "x").is_ok());
        assert!(open_queue(Some("redis://localhost"), "x").is_err());
        let p = std::env::temp_dir().join(format!("eay-q-{}.sqlite", std::process::id()));
        assert!(open_queue(Some(&format!("sqlite://{}", p.display())), "x").is_ok());
        let _ = std::fs::remove_file(p);
    }
}
