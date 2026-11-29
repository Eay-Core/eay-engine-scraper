# ADR 0004: Pluggable Job Queue with SQLite Default

- **Status**: Accepted
- **Date**: 2026-11-29
- **Context**: Issue #3 meminta antrean job terdistribusi (Redis / NATS / RabbitMQ) untuk horizontal scaling. Saat ini engine berjalan di satu host, dan menambah service eksternal hanya untuk antrean menaikkan beban operasional (deploy, monitoring, backup) tanpa kebutuhan nyata.
- **Decision**:
  1. Definisikan trait `QueueBackend` di `crates/core` (enqueue dengan dedup, lease dengan visibility timeout, ack/nack dengan backoff, dead-letter queue, stats).
  2. Implementasi default `SqliteQueue` di `crates/storage-sqlite`, memakai file SQLite yang sama dengan artikel. Lease atomik lewat transaksi `IMMEDIATE` + `UPDATE … RETURNING`; ack/nack mensyaratkan `worker_id` pemegang lease.
  3. Backend dipilih dari skema `queue_url` (`sqlite://`, `memory://`) di `open_queue` milik daemon. Backend baru = satu implementasi trait + satu cabang di `open_queue`.
  4. Semua pemicu (scheduler, `POST /scrape/provider/:id`, `POST /crawl`) mengantrekan Job; eksekusi hanya oleh worker.
- **Consequences**:
  - Positif: tanpa service tambahan; banyak worker dan banyak proses di satu host aman berbagi antrean.
  - Positif: kode engine, API, dan worker tidak bergantung pada backend tertentu.
  - Negatif: belum bisa berbagi antrean antar host. Butuh backend jaringan (misalnya Redis) saat scaling multi-node benar-benar diperlukan.
