# Glossary: eay-engine-scraper

Domain terms for the content discovery, collection and normalization system (news & web scraping engine). This document covers domain concepts only, not implementation details.

---

### Provider
A media outlet, news portal or third-party web source (e.g. CNBC Indonesia, Liputan6, Reuters) that publishes content regularly.

### Feed
A structured, regularly updated list of publication metadata from a Provider (RSS 2.0, Atom, JSON Feed, a public Telegram channel page, or an official platform API) that links to its latest items.

### Recipe
A declarative rule set that maps a Provider's site structure to the canonical data model. A Recipe defines where discovery starts (Feed URLs / crawl targets), CSS selectors for content (title, body, publish date, author, tags), and which elements to strip (ads, "read also" blocks, widgets).

### Article
A normalized news item or post from a Provider: title, clean body text (plain text and clean HTML), canonical source link, publish date, author metadata and tags.

### Canonical URL
The standard, unique form of a URL after removing tracking parameters (`utm_*`, `fbclid`, session and referral tokens) and resolving redirects. It is the primary identity of a document.

### Content Fingerprint
A hash or other unique identifier of an Article's content or Canonical URL, used to detect duplicates across scraping cycles.

### Deduplication
Checking whether an Article has already been fetched and processed, to avoid repeat fetches, save bandwidth and keep storage free of duplicates.

### Ingestion Pipeline
The ordered stages from URL discovery, through raw content fetching, structured extraction, normalization and sanitization, to persistence (storage/sink).

### Fetcher
The component that retrieves raw payloads (bytes / HTML / XML) from target URLs while respecting crawl etiquette (rate limiting) and network resilience (retry, backoff, proxy).

### Extractor
The component that turns a raw payload into an Article using a Provider-specific Recipe, or a readability heuristic when no Recipe applies.

### Sink
The destination for processed, validated Articles (a local database, message queue or plugin API).

### Ingest Mode
How a Recipe obtains content. `article` opens the page of every Feed item and runs the Extractor. `feed_only` stores each Feed item as an Article without opening the page (for Channels, topic Feeds, or Providers that block article pages).

### Channel
A non-news-portal source reached through a Feed or an official API, such as a YouTube, Mastodon or Bluesky account, a public Telegram channel, or the token holder's own Threads/Instagram account. Channels always use the `feed_only` Ingest Mode.

### Renderer
The component that opens a page in a headless browser and returns the HTML after JavaScript has run. Used for Recipes that need client-side rendering; the regular Fetcher is the fallback when rendering fails.

### Job
One unit of queued work: sweeping one Provider, scraping one URL, or crawling one domain. A Job is leased by one worker, then marked done, rescheduled with a delay, or moved to the Dead-Letter Queue once its attempts run out.

### Dead-Letter Queue (DLQ)
Jobs that failed more times than allowed and are no longer retried automatically. The place to inspect broken or blocked Providers and expired tokens.

### Crawler
The URL discovery component for a single domain: it reads robots.txt and sitemaps, then follows links to a set depth while obeying robots rules and adapting its pace per host. New URLs become Jobs.

### Proxy Pool
The upstream proxies the Fetcher and Renderer rotate through. A proxy that fails repeatedly is quarantined for a while; the engine never switches to a direct connection when every proxy is unhealthy.
