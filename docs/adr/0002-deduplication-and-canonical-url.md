# ADR 0002: Deduplication via Canonical URL Normalization and SQLite Fingerprint Store

- **Status**: Accepted
- **Date**: 2026-11-26
- **Context**: News portals add analytics query parameters (`utm_source`, `utm_medium`, `fbclid`, `ref`, etc.), and RSS feeds republish the same URLs every few hours. The engine must avoid redundant fetches and duplicate storage.
- **Decision**: Deduplicate on two levels:
  1. **Canonical URL normalization**: every discovered URL (from RSS or the crawler) is normalized deterministically:
     - Scheme and hostname are lowercased.
     - Blacklisted analytics parameters (`utm_*`, `fbclid`, `gclid`, `ref`, `_ga`, `ocid`, etc.) are removed.
     - Trailing slashes are standardized and fragments (`#...`) are dropped.
  2. **SHA256 fingerprint in SQLite**:
     - The SHA256 hash of the canonical URL is stored with a unique index (`articles.url_hash`).
     - Before a deep fetch (downloading the full article body), the engine checks whether the `url_hash` already exists. If it does, the download is skipped (*short-circuit*).
- **Consequences**:
  - Saves bandwidth and avoids throttling / rate limits from media sites.
  - O(1) lookups through SQLite's B-Tree index.
