# ADR 0005: Social Channels via feed_only and Official APIs

- **Status**: Accepted
- **Date**: 2026-11-29
- **Context**: Users want to extend sources to social media. Social posts are usually complete inside the Feed, so opening each item's page (`article` mode) is wasteful and extracts poorly. Some platforms offer public Feeds (YouTube, Mastodon, Bluesky, Telegram channel web previews). Meta platforms (Threads, Instagram), X, TikTok and Facebook put content behind login and forbid scraping in their ToS.
- **Decision**:
  1. Add the `feed_only` Ingest Mode to Recipes: Feed items are stored directly as Articles.
  2. Treat `t.me/s/<channel>` pages as a third Feed format after RSS and Atom.
  3. Support Threads and Instagram only through Meta's official APIs, via the `meta-threads://` and `meta-instagram://` Feed schemes. Tokens come from env (`EAY_THREADS_TOKEN`, `EAY_INSTAGRAM_TOKEN`), never from Recipe files, and are never logged.
  4. Do not build scrapers for content behind login (X, TikTok, Facebook, other people's Meta accounts).
- **Consequences**:
  - Positive: a new Channel is just a YAML Recipe, with no risk of accounts or IPs being banned for ToS violations.
  - Negative: Threads and Instagram are limited to the token holder's account, and tokens must be refreshed every 60 days.
  - Negative: Telegram channels without web preview enabled cannot be read.
