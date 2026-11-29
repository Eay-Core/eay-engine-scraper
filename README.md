# EAY Engine Scraper (`eay-engine-scraper`)

Engine scraping modular berbasis **Rust & Tokio** untuk mengumpulkan, menormalisasi, dan menyimpan berita serta konten web: portal berita lokal (detik, CNBC Indonesia, Liputan6, …), media global (BBC, The Guardian, …), dan channel sosial (YouTube, Mastodon, Bluesky, Telegram, Threads, Instagram).

---

## 🚀 Fitur Utama

- **Recipe YAML hot-reload**: tambah atau ubah Provider cukup dengan file `.yaml` di `recipes/`, tanpa compile ulang.
- **Dua mode ingest**:
  - `article` (default): Feed → buka halaman → Extractor (CSS selector, fallback Readability).
  - `feed_only`: item Feed langsung disimpan. Untuk sosial media, Feed topik, dan situs yang memblokir halaman artikel.
- **Headless rendering**: Recipe `requires_js: true` dirender lewat Chrome (CDP) dengan stealth (masking `navigator.webdriver`, UA, WebGL, viewport jitter). Fallback ke HTTP bila gagal.
- **Antrean job + worker pool**: scheduler mengantrekan job, N worker mengeksekusi dengan lease, retry backoff, dan dead-letter queue. Backend dipilih via config (default SQLite, tanpa service tambahan).
- **Crawler**: robots.txt (RFC 9309) → sitemap (index, gzip, Google News, teks) → link following, dengan politeness adaptif per host.
- **Proxy pool**: HTTP/HTTPS/SOCKS5, health scoring, karantina otomatis, tidak pernah jatuh ke IP asli.
- **Telemetry**: Prometheus `/metrics`, probe Kubernetes `/healthz` & `/readyz`.
- **Deduplikasi 2 lapis**: Canonical URL (buang `utm_*`, `fbclid`, …) + hash SHA256 unik di SQLite.

### Struktur workspace

```
crates/
├── core/            # domain model, trait (Fetcher, Extractor, StorageSink, PageRenderer, QueueBackend), URL normalizer, Readability
├── fetcher/         # HTTP fetcher, proxy pool, rate limiter, Feed parser (RSS/Atom/Telegram/Meta), crawler, ChromeRenderer (feature `headless`)
├── storage-sqlite/  # Sink SQLite + SqliteQueue
├── daemon/          # engine runtime, worker, scheduler, REST API (axum)
└── cli/             # binary `eay-scraper`
```

---

## 🛠️ Cara Menjalankan

```bash
cargo build --release                         # dengan Chrome rendering (default)
cargo build --release --no-default-features   # tanpa chromiumoxide
```

Binary: `./target/release/eay-scraper`.

| Perintah | Fungsi |
|---|---|
| `list-recipes` | Daftar Recipe yang termuat |
| `scrape-provider <id>` | Satu putaran scraping untuk satu Provider |
| `scrape-url <url> [-r <recipe>]` | Scrape satu URL (debugging) |
| `crawl <domain> [--depth N] [--max-pages N] [-r <recipe>] [--enqueue]` | Temukan URL via robots.txt, sitemap, link |
| `list-articles [-p <provider>] [-l N]` | Artikel tersimpan |
| `add-recipe -i <id> -n <nama> -b <base_url> [-f <feed>]` | Buat Recipe dari CLI |
| `daemon [-H host] [-p port] [-i detik]` | Scheduler + worker + REST API |

### Opsi global

| Flag | Env | Default | Keterangan |
|---|---|---|---|
| `-d, --db` | | `scraper.sqlite` | File SQLite (artikel + antrean) |
| `-r, --recipes` | | `recipes` | Folder Recipe |
| `--queue-url` | `EAY_QUEUE_URL` | SQLite di `--db` | `sqlite://<path>` atau `memory://` |
| `--workers` | `EAY_QUEUE_WORKERS` | `2` | Worker antrean per proses |
| `--proxy` | `EAY_PROXIES` | direct | Bisa diulang / dipisah koma; `http://`, `socks5://`, `user:pass@` |
| | `EAY_THREADS_TOKEN` | | Token Threads API ([setup](docs/meta-setup.md)) |
| | `EAY_INSTAGRAM_TOKEN` | | Token Instagram API ([setup](docs/meta-setup.md)) |

Contoh daemon dengan 4 worker lewat proxy:

```bash
EAY_PROXIES=socks5://10.0.0.2:1080 ./target/release/eay-scraper --workers 4 daemon --port 8089 --interval 300
```

---

## 🌐 REST API

| Method & path | Fungsi |
|---|---|
| `GET /healthz` | Liveness |
| `GET /readyz` | Storage + antrean bisa diakses (503 bila tidak) |
| `GET /metrics` | Prometheus |
| `GET /health` | Status, jumlah artikel, jumlah Recipe |
| `GET /api/v1/articles?provider=&limit=&offset=` | Daftar artikel |
| `GET /api/v1/articles/:id` | Detail artikel |
| `GET /api/v1/recipes` · `POST /api/v1/recipes` | Daftar / simpan Recipe |
| `POST /api/v1/recipes/reload` | Muat ulang folder Recipe |
| `POST /api/v1/scrape/url` | Scrape satu URL langsung (`{"url","recipe_id"}`) |
| `POST /api/v1/scrape/provider/:id` | Antrekan job Provider → `202 {status, job_id}` |
| `POST /api/v1/crawl` | Antrekan job crawl (`{"target","max_depth","max_pages","recipe_id"}`) → `202` |
| `GET /api/v1/queue` | Jumlah job per status |
| `GET /api/v1/queue/dead?limit=` | Isi dead-letter queue |
| `GET /api/v1/proxies` | Kesehatan proxy (kredensial disamarkan) |

`status` pada endpoint antrean bernilai `queued`, atau `already_queued` bila job yang sama masih menunggu/berjalan.

---

## 📁 Format Recipe (`recipes/*.yaml`)

### Mode `article` (portal berita)

```yaml
id: "detik"
name: "detikNews"
base_url: "https://news.detik.com"
category: "news"
country: "ID"
rate_limit_ms: 1000
requires_js: false          # true = render via Chrome (feature `headless`)
feeds:
  - "https://news.detik.com/berita/rss"
selectors:
  title: "h1.detail__title, h1"
  content: "div.detail__body-text"
  author: "div.detail__author"
  published_at: "div.detail__date"
  summary: "meta[name='description']"
  top_image: "meta[property='og:image']"
  tags: "div.detail__body-tag a"
  drop_elements: ["script", "style", ".linksisip"]
```

Selector yang tidak cocok jatuh ke Readability heuristic. Maksimal 15 artikel baru di-fetch per putaran per Provider.

### Mode `feed_only` (sosial media & Feed berisi lengkap)

Item Feed langsung disimpan tanpa membuka link-nya:

| Channel | Format `feeds` |
|---|---|
| YouTube | `https://www.youtube.com/feeds/videos.xml?channel_id=<id>` |
| Mastodon | `https://<instance>/@<user>.rss` |
| Bluesky | `https://bsky.app/profile/<handle>/rss` |
| Telegram (channel publik, preview web aktif) | `https://t.me/s/<channel>` |
| Google News (topik) | `https://news.google.com/rss/search?q=<kata>&hl=id&gl=ID&ceid=ID:id` |
| Media yang memblokir halaman artikel | RSS biasa (judul + ringkasan) |
| Threads (akun pemegang token) | `meta-threads://me` + `EAY_THREADS_TOKEN` |
| Instagram (akun Business/Creator pemegang token) | `meta-instagram://me` + `EAY_INSTAGRAM_TOKEN` |

```yaml
id: "telegram-kompascom"
name: "Telegram: Kompas.com"
base_url: "https://t.me"
mode: feed_only
feeds:
  - "https://t.me/s/kompascom"
selectors: {}
```

X, TikTok, Facebook, dan akun Instagram/Threads milik orang lain **tidak didukung**: kontennya di balik login dan ToS melarang scraping. Lihat [ADR 0005](docs/adr/0005-social-channels-feed-only-and-official-apis.md).

### Recipe bawaan

| Kategori | Recipe |
|---|---|
| Berita ID | `antara-news`, `cnbc-indonesia`, `cnn-indonesia`, `detik`, `liputan6`, `okezone`, `republika`, `sindonews`, `tempo` (feed_only), `tribunnews` |
| Berita global | `al-jazeera`, `bbc-news`, `nytimes`, `the-guardian` |
| Teknologi & kripto | `ars-technica`, `coindesk`, `cointelegraph`, `hackernews`, `techcrunch`, `the-verge`, `wired` |
| Channel (feed_only) | `bluesky`, `google-news-ekonomi-id`, `mastodon-social`, `telegram-kompascom`, `youtube-abc-news`, `threads-me`, `instagram-me` |

---

## 🧪 Test

```bash
cargo test --workspace                                   # unit + integrasi (server HTTP lokal)
cargo test -p eay-scraper-fetcher -- --include-ignored   # + test Chrome (butuh Chrome terpasang)
```

---

## 📚 Domain & Architecture Docs
- [GLOSSARY.md](./GLOSSARY.md): istilah domain.
- [ADR 0001: Modular Workspace Architecture](./docs/adr/0001-modular-workspace-architecture.md)
- [ADR 0002: Deduplication and Canonical URL](./docs/adr/0002-deduplication-and-canonical-url.md)
- [ADR 0003: Declarative YAML Recipes and Readability](./docs/adr/0003-declarative-recipes-and-readability.md)
- [ADR 0004: Pluggable Job Queue with SQLite Default](./docs/adr/0004-pluggable-job-queue-sqlite-default.md)
- [ADR 0005: Social Channels via feed_only and Official APIs](./docs/adr/0005-social-channels-feed-only-and-official-apis.md)
- [Setup Threads & Instagram](./docs/meta-setup.md)
