# EAY Engine Scraper (`eay-engine-scraper`)

A modular scraping engine in **Rust & Tokio** that collects, normalizes and stores news and web content: local news portals (detik, CNBC Indonesia, Liputan6, …), global media (BBC, The Guardian, …) and social channels (YouTube, Mastodon, Bluesky, Telegram, Threads, Instagram).

---

## 🚀 Features

- **Hot-reloadable YAML Recipes**: add or change a Provider with a `.yaml` file in `recipes/`, no rebuild.
- **Two ingest modes**:
  - `article` (default): Feed → open page → Extractor (CSS selectors, Readability fallback).
  - `feed_only`: store Feed items directly. For social media, topic Feeds and sites that block article pages.
- **Headless rendering**: `requires_js: true` Recipes render through Chrome (CDP) with stealth (masks `navigator.webdriver`, UA, WebGL, viewport jitter). Falls back to HTTP on failure.
- **Job queue + worker pool**: the scheduler enqueues Jobs; N workers run them with leases, retry backoff and a dead-letter queue. The backend is picked from config (SQLite by default, no extra service).
- **Crawler**: robots.txt (RFC 9309) → sitemaps (index, gzip, Google News, text) → link following, with adaptive per-host politeness.
- **Proxy pool**: HTTP/HTTPS/SOCKS5, health scoring, automatic quarantine, never falls back to your real IP.
- **Telemetry**: Prometheus `/metrics`, Kubernetes probes `/healthz` and `/readyz`.
- **Two-level deduplication**: Canonical URL (drops `utm_*`, `fbclid`, …) plus a unique SHA256 hash in SQLite.

### Workspace layout

```
crates/
├── core/            # domain model, traits (Fetcher, Extractor, StorageSink, PageRenderer, QueueBackend), URL normalizer, Readability
├── fetcher/         # HTTP fetcher, proxy pool, rate limiter, Feed parsers (RSS/Atom/Telegram/Meta), crawler, ChromeRenderer (feature `headless`)
├── storage-sqlite/  # SQLite Sink + SqliteQueue
├── daemon/          # engine runtime, workers, scheduler, REST API (axum)
└── cli/             # `eay-scraper` binary
```

---

## 🛠️ Running

```bash
cargo build --release                         # with Chrome rendering (default)
cargo build --release --no-default-features   # without chromiumoxide
```

Binary: `./target/release/eay-scraper`.

| Command | What it does |
|---|---|
| `list-recipes` | List loaded Recipes |
| `scrape-provider <id>` | Run one scraping pass for one Provider |
| `scrape-url <url> [-r <recipe>]` | Scrape a single URL (debugging) |
| `crawl <domain> [--depth N] [--max-pages N] [-r <recipe>] [--enqueue]` | Discover URLs via robots.txt, sitemaps and links |
| `list-articles [-p <provider>] [-l N]` | Show stored Articles |
| `add-recipe -i <id> -n <name> -b <base_url> [-f <feed>]` | Create a Recipe from the CLI |
| `daemon [-H host] [-p port] [-i seconds]` | Scheduler + workers + REST API |

### Global options

| Flag | Env | Default | Notes |
|---|---|---|---|
| `-d, --db` | | `scraper.sqlite` | SQLite file (Articles + queue) |
| `-r, --recipes` | | `recipes` | Recipe folder |
| `--queue-url` | `EAY_QUEUE_URL` | SQLite in `--db` | `sqlite://<path>` or `memory://` |
| `--workers` | `EAY_QUEUE_WORKERS` | `2` | Queue workers per process |
| `--proxy` | `EAY_PROXIES` | direct | Repeat or comma-separate; `http://`, `socks5://`, `user:pass@` |
| | `EAY_THREADS_TOKEN` | | Threads API token ([setup](docs/meta-setup.md)) |
| | `EAY_INSTAGRAM_TOKEN` | | Instagram API token ([setup](docs/meta-setup.md)) |

Daemon with 4 workers behind a proxy:

```bash
EAY_PROXIES=socks5://10.0.0.2:1080 ./target/release/eay-scraper --workers 4 daemon --port 8089 --interval 300
```

---

## 🌐 REST API

| Method & path | What it does |
|---|---|
| `GET /healthz` | Liveness |
| `GET /readyz` | Storage and queue reachable (503 otherwise) |
| `GET /metrics` | Prometheus |
| `GET /health` | Status, Article count, Recipe count |
| `GET /api/v1/articles?provider=&limit=&offset=` | List Articles |
| `GET /api/v1/articles/:id` | Article detail |
| `GET /api/v1/recipes` · `POST /api/v1/recipes` | List / save Recipes |
| `POST /api/v1/recipes/reload` | Reload the Recipe folder |
| `POST /api/v1/scrape/url` | Scrape one URL now (`{"url","recipe_id"}`) |
| `POST /api/v1/scrape/provider/:id` | Enqueue a Provider Job → `202 {status, job_id}` |
| `POST /api/v1/crawl` | Enqueue a crawl Job (`{"target","max_depth","max_pages","recipe_id"}`) → `202` |
| `GET /api/v1/queue` | Job count per status |
| `GET /api/v1/queue/dead?limit=` | Dead-letter queue contents |
| `GET /api/v1/proxies` | Proxy health (credentials redacted) |

`status` on queue endpoints is `queued`, or `already_queued` when the same Job is still waiting or running.

---

## 📁 Recipe format (`recipes/*.yaml`)

### `article` mode (news portals)

```yaml
id: "detik"
name: "detikNews"
base_url: "https://news.detik.com"
category: "news"
country: "ID"
rate_limit_ms: 1000
requires_js: false          # true = render through Chrome (feature `headless`)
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

Selectors that don't match fall back to the Readability heuristic. At most 15 new Articles are fetched per pass per Provider.

### `feed_only` mode (social media & complete Feeds)

Feed items are stored directly, without opening their links:

| Channel | `feeds` format |
|---|---|
| YouTube | `https://www.youtube.com/feeds/videos.xml?channel_id=<id>` |
| Mastodon | `https://<instance>/@<user>.rss` |
| Bluesky | `https://bsky.app/profile/<handle>/rss` |
| Telegram (public channel with web preview) | `https://t.me/s/<channel>` |
| Google News (topic) | `https://news.google.com/rss/search?q=<query>&hl=id&gl=ID&ceid=ID:id` |
| Media that block article pages | Regular RSS (title + summary) |
| Threads (token holder's account) | `meta-threads://me` + `EAY_THREADS_TOKEN` |
| Instagram (token holder's Business/Creator account) | `meta-instagram://me` + `EAY_INSTAGRAM_TOKEN` |

```yaml
id: "telegram-kompascom"
name: "Telegram: Kompas.com"
base_url: "https://t.me"
mode: feed_only
feeds:
  - "https://t.me/s/kompascom"
selectors: {}
```

X, TikTok, Facebook, and other people's Instagram/Threads accounts are **not supported**: their content sits behind login and their ToS forbid scraping. See [ADR 0005](docs/adr/0005-social-channels-feed-only-and-official-apis.md).

### Built-in Recipes

| Category | Recipes |
|---|---|
| Indonesian news | `antara-news`, `cnbc-indonesia`, `cnn-indonesia`, `detik`, `liputan6`, `okezone`, `republika`, `sindonews`, `tempo` (feed_only), `tribunnews` |
| Global news | `al-jazeera`, `bbc-news`, `nytimes`, `the-guardian` |
| Tech & crypto | `ars-technica`, `coindesk`, `cointelegraph`, `hackernews`, `techcrunch`, `the-verge`, `wired` |
| Channels (feed_only) | `bluesky`, `google-news-ekonomi-id`, `mastodon-social`, `telegram-kompascom`, `youtube-abc-news`, `threads-me`, `instagram-me` |

---

## 🧪 Tests

```bash
cargo test --workspace                                   # unit + integration (local HTTP server)
cargo test -p eay-scraper-fetcher -- --include-ignored   # + Chrome tests (needs Chrome installed)
```

---

## 📚 Domain & Architecture Docs
- [GLOSSARY.md](./GLOSSARY.md): domain terms.
- [ADR 0001: Modular Workspace Architecture](./docs/adr/0001-modular-workspace-architecture.md)
- [ADR 0002: Deduplication and Canonical URL](./docs/adr/0002-deduplication-and-canonical-url.md)
- [ADR 0003: Declarative YAML Recipes and Readability](./docs/adr/0003-declarative-recipes-and-readability.md)
- [ADR 0004: Pluggable Job Queue with SQLite Default](./docs/adr/0004-pluggable-job-queue-sqlite-default.md)
- [ADR 0005: Social Channels via feed_only and Official APIs](./docs/adr/0005-social-channels-feed-only-and-official-apis.md)
- [Threads & Instagram setup](./docs/meta-setup.md)
