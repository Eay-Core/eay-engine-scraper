# Glossary: eay-engine-scraper

Definisi istilah domain untuk sistem penelusuran, pengumpulan, dan normalisasi konten (news & web scraping engine). Dokumen ini berfokus murni pada konsep domain tanpa detail teknis implementasi tertentu.

---

### Provider
Entitas media, portal berita, atau sumber web pihak ketiga (misalnya CNBC Indonesia, Liputan6, Reuters) yang mempublikasikan konten secara berkala.

### Feed
Koleksi terstruktur metadata publikasi berkala dari sebuah Provider (seperti RSS 2.0, Atom feed, atau JSON Feed) yang memuat daftar tautan artikel terbaru.

### Recipe
Spesifikasi aturan deklaratif yang memetakan struktur situs web Provider ke model data kanonikal. Recipe mendefinisikan titik awal penelusuran (Feed URL / crawl targets), CSS selector untuk konten (judul, badan artikel, tanggal terbit, pengarang, tag), serta aturan sanitasi elemen yang perlu dibuang (iklan, rekomendasi baca juga, widget).

### Article
Representasi data berita atau tulisan yang telah dinormalisasi dari sebuah Provider, mencakup judul, teks isi bersih (plain text & markdown/HTML bersih), tautan sumber kanonikal, tanggal publikasi, metadata penulis, dan daftar tag/topik.

### Canonical URL
Bentuk standar dan unik dari sebuah URL setelah membersihkan parameter pelacak (*query tracking* seperti `utm_*`, `fbclid`, sesi, dan token referral) serta menyelesaikan redirect, yang digunakan sebagai identitas primer dokumen.

### Content Fingerprint
Nilai ringkasan hash atau identifikasi khas dari konten artikel atau URL kanonikal yang digunakan untuk mengenali duplikasi artikel di seluruh siklus scraping.

### Deduplication
Proses verifikasi apakah sebuah artikel sudah pernah diambil dan diproses sebelumnya guna mencegah pengambilan berulang, penghematan bandwidth, serta mencegah redundansi data pada penyimpanan.

### Ingestion Pipeline
Rangkaian tahapan terurut mulai dari penemuan URL (*discovery*), pengunduhan konten mentah (*fetching*), ekstraksi data berstruktur (*extracting*), normalisasi dan sanitasi (*normalizing*), hingga persistensi (*storage/sink*).

### Fetcher
Komponen yang bertugas mengambil muatan mentah (raw bytes / HTML / XML) dari target URL di internet dengan mematuhi etika penelusuran (rate limiting) dan mekanisme ketahanan jaringan (retry, backoff, proxy).

### Extractor
Komponen yang membedah muatan mentah menjadi struktur Article berdasarkan aturan Recipe spesifik atau menggunakan heuristik keterbacaan (*readability algorithm*) ketika Recipe spesifik tidak tersedia.

### Sink
Muara atau saluran tujuan pengiriman data Article yang telah diproses dan tervalidasi (seperti database lokal, message queue, atau plugin API).

### Ingest Mode
Cara sebuah Recipe mengambil isi: `article` membuka halaman setiap item Feed lalu menjalankan Extractor; `feed_only` menyimpan item Feed apa adanya sebagai Article tanpa membuka halaman (untuk channel sosial, Feed topik, atau Provider yang memblokir halaman artikel).

### Channel
Sumber non-portal-berita yang diakses lewat Feed atau API resmi, seperti akun YouTube, Mastodon, Bluesky, channel Telegram publik, atau akun Threads/Instagram milik pemegang token. Channel selalu memakai Ingest Mode `feed_only`.

### Renderer
Komponen yang membuka halaman di headless browser dan mengembalikan HTML setelah JavaScript dijalankan. Dipakai untuk Recipe yang membutuhkan rendering sisi klien; bila gagal, Fetcher biasa menjadi cadangan.

### Job
Satu unit pekerjaan dalam antrean: sweep satu Provider, scrape satu URL, atau crawl satu domain. Job dikunci (*lease*) oleh satu worker, lalu ditandai selesai, dijadwalkan ulang dengan jeda, atau dipindah ke dead-letter queue setelah percobaan habis.

### Dead-Letter Queue (DLQ)
Kumpulan Job yang gagal melebihi batas percobaan dan tidak dicoba lagi secara otomatis. Menjadi titik pemeriksaan manual untuk Provider yang rusak, diblokir, atau token yang kedaluwarsa.

### Crawler
Komponen penemuan URL dalam satu domain: membaca robots.txt, sitemap, lalu mengikuti tautan sampai kedalaman tertentu sambil menghormati aturan robots dan menyesuaikan kecepatan per host. URL baru diteruskan sebagai Job.

### Proxy Pool
Kumpulan proxy upstream yang dipakai bergiliran oleh Fetcher dan Renderer. Proxy yang gagal berturut-turut dikarantina sementara; engine tidak pernah beralih ke koneksi langsung saat semua proxy bermasalah.
