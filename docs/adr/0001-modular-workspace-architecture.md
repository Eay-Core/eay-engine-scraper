# ADR 0001: Modular Workspace Architecture for Multi-Context Scraper Engine

- **Status**: Accepted
- **Date**: 2026-11-26
- **Context**: `eay-engine-scraper` collects news and internet content from local Providers (CNBC Indonesia, Liputan6, Kompas, etc.) and global ones (Reuters, BBC, etc.). It must run as a standalone self-hosted daemon, embed into desktop apps (Tauri / Flutter) as a local library, connect to plugins, and expose a REST API.
- **Decision**: Split the engine into a modular Cargo workspace:
  1. `crates/core`: a dependency-light crate with the domain model (`Article`, `Recipe`, `Feed`), traits (`Fetcher`, `Extractor`, `Sink`, `Scheduler`), URL normalization and a basic Readability heuristic.
  2. `crates/fetcher`: async HTTP fetcher on `reqwest` with connection pooling, a dynamic proxy pool, a per-domain rate limiter, and an optional `headless` feature flag (Chromium CDP). The `headless` feature is on by default; building with `--no-default-features` drops the Chromium dependency.
  3. `crates/storage-sqlite`: the `Sink` and deduplication registry on SQLite (`rusqlite`) with automatic migrations.
  4. `crates/daemon`: engine runtime with a continuous scheduler, config watcher (recipe hot-reload) and a REST API server (`axum`) for control and inspection.
  5. `crates/cli`: command-line binary (`clap`) for manual runs, provider dry-runs and SQLite inspection.
- **Consequences**:
  - Positive: `core` stays light and can be reused by desktop projects (Tauri) or plugins without pulling in a web server or Chromium.
  - Positive: clean separation of concerns and isolated tests per crate.
  - Negative: requires a Cargo workspace with dependencies shared via workspace inheritance.
