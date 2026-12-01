# ADR 0004: Pluggable Job Queue with SQLite Default

- **Status**: Accepted
- **Date**: 2026-11-29
- **Context**: Issue #3 asks for a distributed job queue (Redis / NATS / RabbitMQ) for horizontal scaling. The engine currently runs on one host, and adding an external service just for the queue raises operational load (deploy, monitoring, backup) with no real need yet.
- **Decision**:
  1. Define a `QueueBackend` trait in `crates/core`: enqueue with dedup, lease with visibility timeout, ack/nack with backoff, dead-letter queue, stats.
  2. Ship `SqliteQueue` in `crates/storage-sqlite` as the default, using the same SQLite file as articles. Leases are atomic via an `IMMEDIATE` transaction plus `UPDATE … RETURNING`; ack/nack require the leasing `worker_id`.
  3. Pick the backend from the `queue_url` scheme (`sqlite://`, `memory://`) in the daemon's `open_queue`. A new backend is one trait impl plus one branch in `open_queue`.
  4. Every trigger (scheduler, `POST /scrape/provider/:id`, `POST /crawl`) enqueues a Job; only workers execute them.
- **Consequences**:
  - Positive: no extra service; many workers and processes on one host safely share the queue.
  - Positive: engine, API and worker code don't depend on a specific backend.
  - Negative: the queue cannot be shared across hosts yet. A network backend (e.g. Redis) is needed once multi-node scaling is actually required.
