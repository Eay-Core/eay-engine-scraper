# ADR 0005: Social Channels via feed_only and Official APIs

- **Status**: Accepted
- **Date**: 2026-11-29
- **Context**: Pengguna ingin memperluas sumber ke sosial media. Isi post sosial biasanya sudah lengkap di Feed, sehingga membuka halaman tiap item (mode `article`) boros dan hasil ekstraksinya buruk. Sebagian platform menyediakan Feed publik (YouTube, Mastodon, Bluesky, halaman web channel Telegram); platform Meta (Threads, Instagram), X, TikTok, dan Facebook menaruh konten di balik login dan melarang scraping di ToS.
- **Decision**:
  1. Tambah Ingest Mode `feed_only` pada Recipe: item Feed disimpan langsung sebagai Article.
  2. Perlakukan halaman `t.me/s/<channel>` sebagai format Feed ketiga setelah RSS dan Atom.
  3. Threads dan Instagram hanya lewat API resmi Meta, dengan skema Feed `meta-threads://` dan `meta-instagram://`. Token dibaca dari env (`EAY_THREADS_TOKEN`, `EAY_INSTAGRAM_TOKEN`), tidak pernah dari file Recipe, dan tidak pernah ditulis ke log.
  4. Tidak membangun scraper untuk konten di balik login (X, TikTok, Facebook, akun Meta milik orang lain).
- **Consequences**:
  - Positif: channel baru cukup berupa Recipe YAML; tanpa risiko akun atau IP diblokir karena melanggar ToS.
  - Negatif: Threads dan Instagram terbatas pada akun pemegang token; token harus diperbarui tiap 60 hari.
  - Negatif: channel Telegram yang tidak mengaktifkan preview web tidak bisa dibaca.
