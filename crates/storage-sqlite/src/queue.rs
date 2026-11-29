use async_trait::async_trait;
use eay_scraper_core::error::{Result, ScraperError};
use eay_scraper_core::queue::{DeadJob, Job, JobKind, QueueBackend, QueueStats};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const QUEUE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS queue_jobs (
    id TEXT PRIMARY KEY,
    kind_json TEXT NOT NULL,
    dedupe_key TEXT NOT NULL,
    status TEXT NOT NULL,              -- pending | leased | done | dead
    attempts INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL,
    run_at INTEGER NOT NULL,           -- unix ms, job siap diklaim setelah waktu ini
    lease_until INTEGER,
    worker_id TEXT,
    last_error TEXT,
    updated_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_queue_active_dedupe
    ON queue_jobs(dedupe_key) WHERE status IN ('pending', 'leased');
CREATE INDEX IF NOT EXISTS idx_queue_ready ON queue_jobs(status, run_at);
"#;

/// Antrean job di atas SQLite. Aman untuk banyak worker dalam satu proses maupun
/// banyak proses pada mesin yang sama (file DB yang sama, WAL + busy_timeout).
#[derive(Clone)]
pub struct SqliteQueue {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteQueue {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        Self::init(Connection::open(path).map_err(storage_err)?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory().map_err(storage_err)?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(5)).map_err(storage_err)?;
        conn.execute_batch("PRAGMA journal_mode = WAL;").map_err(storage_err)?;
        conn.execute_batch(QUEUE_SQL).map_err(storage_err)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    async fn with_conn<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut c = conn
                .lock()
                .map_err(|_| ScraperError::Storage("Mutex poison error on queue connection".into()))?;
            f(&mut c).map_err(storage_err)
        })
        .await
        .map_err(|e| ScraperError::Internal(format!("Join error: {e}")))?
    }
}

fn storage_err(e: rusqlite::Error) -> ScraperError {
    ScraperError::Storage(e.to_string())
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Backoff eksponensial: 2^attempts detik, maks 5 menit
fn backoff_ms(attempts: u32) -> i64 {
    1000 * 2i64.pow(attempts.min(8)).min(300)
}

fn parse_kind(json: String) -> rusqlite::Result<JobKind> {
    serde_json::from_str(&json)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
}

#[async_trait]
impl QueueBackend for SqliteQueue {
    async fn enqueue(&self, kind: JobKind, max_attempts: u32) -> Result<Option<String>> {
        let id = uuid::Uuid::new_v4().to_string();
        let kind_json = serde_json::to_string(&kind).map_err(|e| ScraperError::Internal(e.to_string()))?;
        let key = kind.dedupe_key();
        self.with_conn(move |c| {
            let now = now_ms();
            let inserted = c.execute(
                "INSERT OR IGNORE INTO queue_jobs (id, kind_json, dedupe_key, status, max_attempts, run_at, updated_at)
                 VALUES (?1, ?2, ?3, 'pending', ?4, ?5, ?5)",
                params![id, kind_json, key, max_attempts.max(1), now],
            )?;
            Ok((inserted == 1).then_some(id))
        })
        .await
    }

    async fn lease(&self, worker_id: &str, visibility: Duration) -> Result<Option<Job>> {
        let worker = worker_id.to_string();
        let vis = visibility.as_millis() as i64;
        self.with_conn(move |c| {
            let now = now_ms();
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            // Lease kadaluarsa yang sudah kehabisan percobaan -> DLQ, bukan diklaim ulang
            tx.execute(
                "UPDATE queue_jobs SET status = 'dead', updated_at = ?1,
                     last_error = COALESCE(last_error, 'lease expired (worker lost)')
                 WHERE status = 'leased' AND lease_until <= ?1 AND attempts >= max_attempts",
                params![now],
            )?;
            let job = tx
                .query_row(
                    "UPDATE queue_jobs
                     SET status = 'leased', attempts = attempts + 1, lease_until = ?1 + ?2,
                         worker_id = ?3, updated_at = ?1
                     WHERE id = (
                         SELECT id FROM queue_jobs
                         WHERE (status = 'pending' AND run_at <= ?1)
                            OR (status = 'leased' AND lease_until <= ?1)
                         ORDER BY run_at LIMIT 1
                     )
                     RETURNING id, kind_json, attempts, max_attempts",
                    params![now, vis, worker],
                    |r| {
                        Ok(Job {
                            id: r.get(0)?,
                            kind: parse_kind(r.get(1)?)?,
                            attempts: r.get(2)?,
                            max_attempts: r.get(3)?,
                        })
                    },
                )
                .optional()?;
            tx.commit()?;
            Ok(job)
        })
        .await
    }

    async fn ack(&self, job_id: &str, worker_id: &str) -> Result<()> {
        let id = job_id.to_string();
        let worker = worker_id.to_string();
        self.with_conn(move |c| {
            c.execute(
                "UPDATE queue_jobs SET status = 'done', lease_until = NULL, updated_at = ?2
                 WHERE id = ?1 AND status = 'leased' AND worker_id = ?3",
                params![id, now_ms(), worker],
            )?;
            Ok(())
        })
        .await
    }

    async fn nack(&self, job_id: &str, worker_id: &str, error: &str) -> Result<()> {
        let id = job_id.to_string();
        let worker = worker_id.to_string();
        let err = error.to_string();
        self.with_conn(move |c| {
            let now = now_ms();
            let attempts: Option<(u32, u32)> = c
                .query_row(
                    "SELECT attempts, max_attempts FROM queue_jobs WHERE id = ?1 AND status = 'leased' AND worker_id = ?2",
                    params![id, worker],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((attempts, max)) = attempts else { return Ok(()) };
            if attempts >= max {
                c.execute(
                    "UPDATE queue_jobs SET status = 'dead', last_error = ?2, lease_until = NULL, updated_at = ?3
                     WHERE id = ?1",
                    params![id, err, now],
                )?;
            } else {
                c.execute(
                    "UPDATE queue_jobs SET status = 'pending', last_error = ?2, lease_until = NULL,
                         run_at = ?3, updated_at = ?4
                     WHERE id = ?1",
                    params![id, err, now + backoff_ms(attempts), now],
                )?;
            }
            Ok(())
        })
        .await
    }

    async fn stats(&self) -> Result<QueueStats> {
        self.with_conn(|c| {
            let mut s = QueueStats::default();
            let mut stmt = c.prepare("SELECT status, COUNT(*) FROM queue_jobs GROUP BY status")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?)))?;
            for row in rows {
                let (status, n) = row?;
                match status.as_str() {
                    "pending" => s.pending = n,
                    "leased" => s.leased = n,
                    "done" => s.done = n,
                    "dead" => s.dead = n,
                    _ => {}
                }
            }
            Ok(s)
        })
        .await
    }

    async fn dead_letters(&self, limit: usize) -> Result<Vec<DeadJob>> {
        self.with_conn(move |c| {
            let mut stmt = c.prepare(
                "SELECT id, kind_json, attempts, last_error FROM queue_jobs
                 WHERE status = 'dead' ORDER BY updated_at DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], |r| {
                Ok(DeadJob {
                    id: r.get(0)?,
                    kind: parse_kind(r.get(1)?)?,
                    attempts: r.get(2)?,
                    last_error: r.get(3)?,
                })
            })?;
            rows.collect()
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(id: &str) -> JobKind {
        JobKind::Provider { provider_id: id.into() }
    }

    #[tokio::test]
    async fn dedupes_active_jobs_only() {
        let q = SqliteQueue::in_memory().unwrap();
        assert!(q.enqueue(provider("a"), 3).await.unwrap().is_some());
        assert!(q.enqueue(provider("a"), 3).await.unwrap().is_none());
        let job = q.lease("w1", Duration::from_secs(30)).await.unwrap().unwrap();
        q.ack(&job.id, "w1").await.unwrap();
        // Setelah selesai, job yang sama boleh diantrekan lagi
        assert!(q.enqueue(provider("a"), 3).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn lease_is_exclusive_until_visibility_expires() {
        let q = SqliteQueue::in_memory().unwrap();
        q.enqueue(provider("a"), 3).await.unwrap();
        let j1 = q.lease("w1", Duration::from_millis(50)).await.unwrap().unwrap();
        assert!(q.lease("w2", Duration::from_secs(30)).await.unwrap().is_none());
        tokio::time::sleep(Duration::from_millis(80)).await;
        // w1 dianggap mati -> w2 mengambil alih
        let j2 = q.lease("w2", Duration::from_secs(30)).await.unwrap().unwrap();
        assert_eq!(j1.id, j2.id);
        assert_eq!(j2.attempts, 2);
    }

    #[tokio::test]
    async fn nack_retries_with_backoff_then_dead_letters() {
        let q = SqliteQueue::in_memory().unwrap();
        q.enqueue(provider("a"), 2).await.unwrap();
        let j = q.lease("w", Duration::from_secs(30)).await.unwrap().unwrap();
        q.nack(&j.id, "w", "boom 1").await.unwrap();
        // Masih dalam backoff -> belum bisa diklaim
        assert!(q.lease("w", Duration::from_secs(30)).await.unwrap().is_none());
        assert_eq!(q.stats().await.unwrap().pending, 1);

        // Percepat backoff untuk test
        q.with_conn(|c| c.execute("UPDATE queue_jobs SET run_at = 0", [])).await.unwrap();
        let j = q.lease("w", Duration::from_secs(30)).await.unwrap().unwrap();
        q.nack(&j.id, "w", "boom 2").await.unwrap();

        let dead = q.dead_letters(10).await.unwrap();
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].last_error.as_deref(), Some("boom 2"));
        assert_eq!(q.stats().await.unwrap(), QueueStats { dead: 1, ..Default::default() });
    }

    #[tokio::test]
    async fn stale_worker_cannot_ack_or_nack_after_lease_moved() {
        let q = SqliteQueue::in_memory().unwrap();
        q.enqueue(provider("a"), 3).await.unwrap();
        let j = q.lease("w1", Duration::from_millis(20)).await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        q.lease("w2", Duration::from_secs(30)).await.unwrap().unwrap();

        // w1 bangun terlambat: hasilnya tidak boleh menimpa lease milik w2
        q.ack(&j.id, "w1").await.unwrap();
        q.nack(&j.id, "w1", "late").await.unwrap();
        assert_eq!(q.stats().await.unwrap(), QueueStats { leased: 1, ..Default::default() });

        q.ack(&j.id, "w2").await.unwrap();
        assert_eq!(q.stats().await.unwrap(), QueueStats { done: 1, ..Default::default() });
    }

    #[tokio::test]
    async fn expired_lease_with_no_attempts_left_goes_to_dlq() {
        let q = SqliteQueue::in_memory().unwrap();
        q.enqueue(provider("a"), 1).await.unwrap();
        q.lease("w1", Duration::from_millis(10)).await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(q.lease("w2", Duration::from_secs(30)).await.unwrap().is_none());
        assert_eq!(q.stats().await.unwrap().dead, 1);
    }

    #[tokio::test]
    async fn concurrent_workers_never_claim_same_job() {
        let dir = std::env::temp_dir().join(format!("eay-queue-test-{}.sqlite", uuid::Uuid::new_v4()));
        let seed = SqliteQueue::open(&dir).unwrap();
        for i in 0..50 {
            seed.enqueue(provider(&i.to_string()), 3).await.unwrap();
        }
        // Tiap worker punya koneksi sendiri, meniru proses terpisah
        let handles: Vec<_> = (0..5)
            .map(|w| {
                let q = SqliteQueue::open(&dir).unwrap();
                tokio::spawn(async move {
                    let mut got = Vec::new();
                    while let Some(j) = q.lease(&format!("w{w}"), Duration::from_secs(30)).await.unwrap() {
                        q.ack(&j.id, &format!("w{w}")).await.unwrap();
                        got.push(j.id);
                    }
                    got
                })
            })
            .collect();
        let mut all = Vec::new();
        for h in handles {
            all.extend(h.await.unwrap());
        }
        let total = all.len();
        all.sort();
        all.dedup();
        assert_eq!((total, all.len()), (50, 50));
        let _ = std::fs::remove_file(&dir);
    }
}
