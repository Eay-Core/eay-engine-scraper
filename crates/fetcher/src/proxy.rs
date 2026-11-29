use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Gagal berturut-turut sebelum proxy dikarantina
const QUARANTINE_AFTER: u32 = 3;
/// Karantina pertama; berlipat tiap kali dikarantina lagi, maks 30 menit
const BASE_QUARANTINE: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct ProxyState {
    url: String,
    consecutive_failures: AtomicU32,
    quarantine_count: AtomicU32,
    quarantined_until_ms: AtomicI64,
    successes: AtomicU64,
    failures: AtomicU64,
}

/// Snapshot kesehatan satu proxy (untuk metrics / API)
#[derive(Debug, Clone, PartialEq)]
pub struct ProxyHealth {
    /// URL tanpa kredensial, aman untuk log & label metrics
    pub label: String,
    pub healthy: bool,
    pub successes: u64,
    pub failures: u64,
    /// Rasio sukses 0..1 (1.0 bila belum pernah dipakai)
    pub score: f64,
}

/// Proxy pool rotator (HTTP/HTTPS/SOCKS5) dengan health scoring:
/// proxy yang gagal `QUARANTINE_AFTER` kali berturut-turut dikeluarkan dari rotasi sementara.
#[derive(Debug, Clone, Default)]
pub struct ProxyPool {
    proxies: Arc<Vec<ProxyState>>,
    counter: Arc<AtomicUsize>,
}

impl ProxyPool {
    /// Membuat pool kosong (koneksi direct)
    pub fn new() -> Self {
        Self::default()
    }

    /// Membuat pool dari daftar URL proxy
    pub fn from_proxies(proxies: Vec<String>) -> Self {
        let states = proxies
            .into_iter()
            .map(|url| ProxyState {
                url,
                consecutive_failures: AtomicU32::new(0),
                quarantine_count: AtomicU32::new(0),
                quarantined_until_ms: AtomicI64::new(0),
                successes: AtomicU64::new(0),
                failures: AtomicU64::new(0),
            })
            .collect();
        Self {
            proxies: Arc::new(states),
            counter: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Proxy sehat berikutnya secara round-robin. Bila semua dikarantina, kembalikan yang
    /// paling cepat bebas — jangan diam-diam jatuh ke koneksi direct (membocorkan IP asli).
    pub fn next_proxy(&self) -> Option<String> {
        if self.proxies.is_empty() {
            return None;
        }
        let now = now_ms();
        let n = self.proxies.len();
        let start = self.counter.fetch_add(1, Ordering::Relaxed);
        (0..n)
            .map(|i| &self.proxies[(start + i) % n])
            .find(|p| p.quarantined_until_ms.load(Ordering::Relaxed) <= now)
            .or_else(|| self.proxies.iter().min_by_key(|p| p.quarantined_until_ms.load(Ordering::Relaxed)))
            .map(|p| p.url.clone())
    }

    pub fn report_success(&self, url: &str) {
        if let Some(p) = self.find(url) {
            p.successes.fetch_add(1, Ordering::Relaxed);
            p.consecutive_failures.store(0, Ordering::Relaxed);
            p.quarantine_count.store(0, Ordering::Relaxed);
        }
    }

    pub fn report_failure(&self, url: &str) {
        let Some(p) = self.find(url) else { return };
        p.failures.fetch_add(1, Ordering::Relaxed);
        if p.consecutive_failures.fetch_add(1, Ordering::Relaxed) + 1 >= QUARANTINE_AFTER {
            p.consecutive_failures.store(0, Ordering::Relaxed);
            let times = p.quarantine_count.fetch_add(1, Ordering::Relaxed).min(5);
            let dur = (BASE_QUARANTINE * 2u32.pow(times)).min(Duration::from_secs(1800));
            p.quarantined_until_ms.store(now_ms() + dur.as_millis() as i64, Ordering::Relaxed);
            tracing::warn!("Proxy {} quarantined for {:?}", redact(&p.url), dur);
        }
    }

    pub fn health(&self) -> Vec<ProxyHealth> {
        let now = now_ms();
        self.proxies
            .iter()
            .map(|p| {
                let (ok, err) = (p.successes.load(Ordering::Relaxed), p.failures.load(Ordering::Relaxed));
                ProxyHealth {
                    label: redact(&p.url),
                    healthy: p.quarantined_until_ms.load(Ordering::Relaxed) <= now,
                    successes: ok,
                    failures: err,
                    score: if ok + err == 0 { 1.0 } else { ok as f64 / (ok + err) as f64 },
                }
            })
            .collect()
    }

    /// Semua URL proxy (dipakai fetcher untuk membangun client per proxy)
    pub fn urls(&self) -> impl Iterator<Item = &str> {
        self.proxies.iter().map(|p| p.url.as_str())
    }

    /// Jumlah proxy terdaftar
    pub fn len(&self) -> usize {
        self.proxies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.proxies.is_empty()
    }

    fn find(&self, url: &str) -> Option<&ProxyState> {
        self.proxies.iter().find(|p| p.url == url)
    }
}

/// Buang `user:pass@` dari URL proxy agar kredensial tidak bocor ke log / metrics
pub fn redact(proxy_url: &str) -> String {
    match url::Url::parse(proxy_url) {
        Ok(u) => format!("{}://{}:{}", u.scheme(), u.host_str().unwrap_or("?"), u.port_or_known_default().unwrap_or(0)),
        Err(_) => "<invalid-proxy>".into(),
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "http://1.1.1.1:8080";
    const B: &str = "http://user:secret@2.2.2.2:8080";

    #[test]
    fn test_proxy_pool_round_robin() {
        let pool = ProxyPool::from_proxies(vec![A.into(), B.into()]);
        assert_eq!(pool.next_proxy().as_deref(), Some(A));
        assert_eq!(pool.next_proxy().as_deref(), Some(B));
        assert_eq!(pool.next_proxy().as_deref(), Some(A));
    }

    #[test]
    fn quarantines_after_consecutive_failures_and_skips_it() {
        let pool = ProxyPool::from_proxies(vec![A.into(), B.into()]);
        pool.report_failure(B);
        pool.report_success(B); // sukses mereset hitungan berturut-turut
        for _ in 0..QUARANTINE_AFTER {
            pool.report_failure(B);
        }
        for _ in 0..4 {
            assert_eq!(pool.next_proxy().as_deref(), Some(A));
        }
        let h = pool.health();
        assert!(h[0].healthy && !h[1].healthy);
        assert_eq!(h[1].label, "http://2.2.2.2:8080", "credentials redacted");
        assert_eq!((h[1].successes, h[1].failures), (1, 4));
        assert!((h[1].score - 0.2).abs() < 1e-9);
    }

    #[test]
    fn all_quarantined_still_uses_a_proxy_never_direct() {
        let pool = ProxyPool::from_proxies(vec![A.into()]);
        for _ in 0..QUARANTINE_AFTER {
            pool.report_failure(A);
        }
        assert_eq!(pool.next_proxy().as_deref(), Some(A));
    }
}
