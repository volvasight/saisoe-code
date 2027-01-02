<p align="center">
  <img src="docs/assets/logo.png" alt="SaIsoE Code" width="160" />
</p>

# SaIsoE Code

[![CI](https://github.com/volvasight/saisoe-code/actions/workflows/ci.yml/badge.svg)](https://github.com/volvasight/saisoe-code/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/volvasight/saisoe-code)](https://github.com/volvasight/saisoe-code/releases/latest)
[![Platform](https://img.shields.io/badge/platform-Android%20ARM64-2ea44f)](https://github.com/volvasight/saisoe-code/releases/latest)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](LICENSE-MIT)

**SaIsoE Code** adalah lingkungan pengembangan multi-agen untuk Android
ARM64 yang menjalankan CLI coding agent resmi langsung di ponsel atau
tablet — tanpa PRoot, tanpa emulasi container, dan tanpa bergantung pada
Termux.

Empat engine dapat dipasang dan dijalankan dari satu aplikasi: **Claude
Code**, **Codex CLI**, **AGY CLI**, dan **OpenCode**.
Engine dapat diarahkan ke **9router** melalui preset satu kali isi, dengan
**NVIDIA NIM** sebagai cadangan multi-key. Tersedia pula mode tim
multi-engine, browser agent bawaan, konektor GitHub dan Cloudflare, MCP dan
skill bersama, serta pembaruan OTA dari GitHub Releases.

> SaIsoE Code adalah fork dari **Prabu Code** v1.3.1
> ([suhendararyadi/prabu-code](https://github.com/suhendararyadi/prabu-code))
> yang diganti nama dan dikembangkan lebih lanjut (package
> `id.volvasight.saisoecode`, ikon sendiri, context board `.saisoe`, MCP
> `saisoe-ctl`, environment `SAISOE_*`, OTA dari fork ini). Kredit Prabu
> Code serta teks lisensi MIT/Apache-2.0 asli dipertahankan; lihat
> [Lisensi](#lisensi).

---

## Unduh dan pasang

1. Unduh APK ARM64 terbaru dari
   [**GitHub Releases**](https://github.com/volvasight/saisoe-code/releases/latest)
   (`SaIsoECode-vX.Y.Z-arm64.apk`).
2. Syarat: **Android 9.0+ (API 28+)** pada perangkat **ARM64
   (`arm64-v8a`)**. APK dipasang secara sideload; izinkan pemasangan dari
   sumber tersebut bila Android memintanya.
3. Buka **Settings → Engines** untuk memasang engine yang ingin dipakai.
   Binary engine diunduh dari sumber resminya dan tidak dibundel di dalam
   APK.
4. Pembaruan berikutnya tersedia dari dalam aplikasi (OTA, lihat
   [Pembaruan](#pembaruan-ota)) dan menimpa instalasi lama tanpa
   menghilangkan sesi, engine, atau pengaturan.

Agar sesi latar tetap berjalan saat berpindah aplikasi, atur baterai
SaIsoE Code ke **Tidak dibatasi** (Unrestricted) di pengaturan Android.

---

## Engine

| Engine | Runtime | Protokol chat | Perintah TUI |
| --- | --- | --- | --- |
| **Claude Code** | Native `glibc` | `stream-json` | `claude` |
| **Codex CLI** | Static musl | `exec --json` | `codex` |
| **AGY CLI** | Standalone Bionic | ACP v1 | `agy` |
| **OpenCode** | Bionic pkg | ACP v1 | `opencode` |

Selain engine CLI, tersedia provider **Direct API** dan host **Remote SSH**
dari tab Engines yang sama.

### Tim multi-engine

Satu proyek dapat digarap beberapa engine sekaligus. Pada **New Session →
Team**, pilih engine yang ikut, isi brief satu kali, dan tentukan wilayah
kerja tiap engine bila perlu. Setiap engine mendapat sesi terhubung serta
worktree dan branch Git sendiri (`saisoe/team-<id>-<engine>`), menerima
brief, daftar pembagian wilayah, dan aturan untuk tidak mengedit wilayah
engine lain. Papan bersama `TEAM.md` di context board memuat brief,
pembagian, dan session/branch tiap anggota. Tombol **Stop team**
menghentikan semua sesi anggota; sesi dan worktree tetap tersimpan untuk
ditinjau. Batas worker paralel yang diatur di aplikasi tetap dihormati, dan
memilih lebih dari dua engine memunculkan peringatan RAM.

---

## Models: 9router, NVIDIA NIM, dan Offline GGUF

Tab **Settings → Models** menampung pengaturan model:

- **9router bawaan** — di paling atas tab Models: pasang 9router (paket
  npm dipin) ke prefix aplikasi, Start/Stop/Restart, status, auto-start
  opsional, dan buka dashboard di browser bawaan. Hanya bind
  `127.0.0.1:20128`, data di `~/.9router`, password/JWT digenerate acak
  (bukan bawaan upstream); password dashboard bisa dilihat/disalin lewat
  tombol Show/Copy di tab Models. Pindah dari Termux: matikan 9router di
  Termux, jalankan
  `mkdir -p ~/storage/shared/9router-pindah && cp -r ~/.9router/. ~/storage/shared/9router-pindah/`
  di Termux, lalu ketuk **Import** di tab Models (tanpa Terminal di
  aplikasi ini; data lama dibackup dulu, salinan sumber bisa dihapus
  otomatis). Start yang bawaan, lalu arahkan preset di bawahnya ke
  `http://localhost:20128`. Port yang masih dipakai instance Termux
  dilaporkan sebagai error jelas.

- **Scan models** — setelah alamat dan key diisi, daftar model yang
  tersedia dapat dipindai dari server dan dipilih dari daftar yang bisa
  dicari, tanpa mengetik nama model manual. Mengetik manual tetap bisa.
- **Preset 9router** — isi alamat 9router (localhost atau host Tailscale,
  dengan atau tanpa `/v1`; akhiran endpoint seperti `/v1/messages`
  dinormalkan, awalan reverse-proxy dipertahankan), API key 9router milik
  sendiri, dan model/combo bawaan yang mendukung tool calling. Preset
  mengarahkan Claude Code, Codex, OpenCode, AGY, dan Direct API ke
  9router tersebut.
- **Offline (GGUF)** — model AI jalan lokal di HP tanpa internet.
  Pasang llama.cpp sekali (preset paket `llama-cpp`), lalu download
  model kecil dari katalog Hugging Face (Qwen2.5-Coder 1.5B, Qwen2.5
  1.5B, Qwen2.5-Coder 3B — Q4_K_M, download bisa resume dan
  diverifikasi SHA-256), paste URL file `.gguf` Hugging Face lain,
  atau daftarkan file GGUF yang sudah ada di storage HP. Daemon
  menjalankan `llama-server` di `127.0.0.1:18080`; tombol **Pakai di
  engine** mengarahkan semua engine ke model lokal lewat proxy daemon
  (preset 9router/Buddy tidak berubah, satu ketuk kembali). Jujur:
  model 1.5-3B di HP 6 GB lambat dan tool-calling-nya lemah — ini
  cadangan saat offline, bukan pengganti Buddy. Catatan jujur
  v1.4.33: di HP Kyra paket `llama-cpp` sudah terpasang,
  `llama-server` jalan, dan request sampai ke model lokal, tetapi
  gagal di batas konteks 4096 (Codex butuh 8507 token, Claude Code
  14782). Perilaku tahap 1-5 build ini (routing offline per engine,
  konteks yang bisa diatur, sumber model AGY, diagnostik browser
  AGY) belum terbukti di HP; browser AGY tidak diklaim beres.
- **NVIDIA NIM (backup 9router)** — menerima banyak key `nvapi-` (satu per
  baris) dan satu model NIM hosted. Bila terisi, engine preset (Claude
  Code, Codex, OpenCode, Direct API) melewati proxy daemon
  yang mencoba 9router lebih dulu, lalu beralih ke NVIDIA NIM saat 429/5xx
  atau koneksi gagal, dengan rotasi key round-robin dan cooldown 60 detik
  untuk key yang terkena rate limit. Format Anthropic Messages dan OpenAI
  Responses diterjemahkan ke Chat Completions dan sebaliknya, termasuk
  streaming dan tool call. AGY tidak melewati proxy ini.

Key disimpan di AndroidKeyStore dan hanya diberikan ke proses engine yang
bersangkutan; berkas konfigurasi engine mereferensikan nama environment
variable, bukan berisi key. Konfigurasi yang sudah ada digabungkan, bukan
ditimpa membabi buta; berkas yang tidak dapat diurai dibiarkan dan
dilaporkan. Mengosongkan preset hanya menghapus entri milik preset itu.

Catatan kejujuran: jalur AGY melalui 9router dan cadangan NVIDIA NIM belum
terbukti ujung ke ujung di perangkat nyata; keduanya ditandai apa adanya di
aplikasi.

---

## MCP dan Skills

**Settings → MCP** — tambahkan server MCP satu kali, stdio
(command/args/env) atau HTTP/SSE (URL/headers), uji koneksinya dari daemon
(initialize + tools/list), lalu server tersebut digabungkan ke konfigurasi
Claude Code, Codex, OpenCode, dan AGY dengan mempertahankan entri milik
pengguna. Nilai env/header rahasia disimpan di AndroidKeyStore dan
direferensikan dengan nama. Preset satu klik tersedia untuk Context7,
GitHub, Tavily, Fetch, Sequential Thinking, Memory, SQLite, dan browser
bawaan SaIsoE. Fetch dan SQLite adalah server MCP Node bawaan daemon
(tanpa build native); Memory dan Sequential Thinking dipasang sekali ke
prefix dan dijalankan via `node` langsung. Untuk AGY, server ditulis ke
`~/.gemini/config/mcp_config.json` (file yang benar-benar dibaca AGY)
termasuk entri bawaan `saisoe` untuk tool browser; buat sesi AGY baru
setelah update agar daftar tool-nya termuat.

**Settings → Skills** — pasang skill satu kali dari URL GitHub, berkas zip,
atau folder di ponsel, termasuk repositori yang berisi banyak skill
sekaligus. Skill disimpan terpusat (`~/.saisoe/skills`), divalidasi
(`SKILL.md` wajib; symlink keluar, path traversal, dan pohon berkas
kelewat besar ditolak; script skill tidak pernah dijalankan), lalu disebar
ke folder skill Claude Code, Codex, dan OpenCode. Folder skill AGY
belum terbukti. Menonaktifkan atau menghapus skill memperbarui semua
engine, dan folder yang diletakkan sendiri tidak pernah ditimpa.

Skill **ponytail** dan **caveman** (29 skill) sudah termasuk sebagai
bawaan: terpasang aktif sejak pertama kali, dapat dinonaktifkan, dan dapat
dipulihkan dari tombol **Restore bundled skills**. Sumber, commit, dan
lisensinya tercatat di [`third_party/NOTICE.md`](third_party/NOTICE.md).

---

## Packages

**Settings → Packages** menyediakan preset perkakas yang dipasang ke prefix
aplikasi, antara lain clang, npm, jq, make, sqlite, wget, ffmpeg,
**cloudflared**, dan **wrangler**. Versi dan ukuran ditampilkan dari index
paket. Unduhan yang kosong, terpotong, atau tidak cocok ukurannya menjadi
error yang jelas, bukan tercatat terpasang; paket yang tercatat tetapi
binary-nya hilang atau nol byte akan dipasang ulang.

Wrangler dipasang melalui npm dengan wrapper yang menjalankan binary glibc
pendampingnya (workerd/esbuild) melalui loader prefix, dan token dari
konektor Cloudflare membuatnya dapat dipakai tanpa login browser.
`wrangler deploy` adalah jalur yang didukung; `wrangler dev` bersifat
best-effort karena workerd bawaan dapat crash pada sebagian kernel
Android.

---

## Browser agent

Browser bawaan memakai WebView Android dengan profil dan cookie sendiri.
Engine dapat membuka situs, membaca teks dan tautan, mengeklik, mengisi
formulir, menjalankan JavaScript, dan mengambil screenshot PNG ke workspace
melalui tool `browser_*` pada MCP `saisoe-ctl`, yang tersedia untuk semua
engine. Engine diinstruksikan memakai browser bawaan lebih dulu; browser
eksternal hanya bila diminta pengguna atau browser bawaan gagal.

Ikon Globe di header dan tab **Settings → Browser** membuka halaman agent
yang sama, lengkap dengan kolom URL, Go, dan Stop untuk pengambilalihan
manual. Tombol **Back** dan **Minimize** kembali ke aplikasi utama tanpa
menutup halaman; membuka lagi menampilkan halaman yang sama persis. Hanya
Stop yang benar-benar menutup. Hanya URL http/https yang diterima;
`file://`, URL berisi kredensial, dan port daemon lokal ditolak. Karena
berbasis WebView, situs yang memblokir WebView dapat gagal dibuka.

---

## Connectors

Tab **Settings → Connectors** menampung token layanan yang dimasukkan satu
kali dan dipakai bersama:

- **GitHub** — personal access token, dengan tombol tes koneksi yang
  menampilkan username. Token disuntikkan ke sesi sebagai
  `GH_TOKEN`/`GITHUB_TOKEN` dan dibaca git credential helper, sehingga
  clone/push HTTPS berjalan tanpa mengetik ulang.
- **Cloudflare** — API token dan Account ID, dengan tes koneksi yang
  menampilkan nama akun. Token disuntikkan sebagai
  `CLOUDFLARE_API_TOKEN`/`CLOUDFLARE_ACCOUNT_ID` agar wrangler langsung
  dapat dipakai.

Setiap konektor memiliki **toggle akses per engine** (Claude, Codex, AGY,
OpenCode) dan Terminal; bawaan semua menyala. Engine yang dimatikan
tidak menerima token sama sekali. Perubahan toggle berlaku untuk sesi baru;
sesi yang sudah berjalan tetap memegang token yang diterimanya saat mulai,
jadi tutup dan buka sesi baru untuk menerapkan perubahan atau pencabutan.

Token disimpan di vault AndroidKeyStore, tidak pernah ditampilkan lagi
setelah disimpan, dan tidak ditulis ke berkas konfigurasi, `.gitconfig`,
atau log. Menghapus konektor membersihkan vault-nya.

---

## Fitur lain

- **Runtime native ARM64** — binary Rust langsung di Android Bionic
  (penyelarasan halaman 16 KB untuk Android 15/16), binary musl statis,
  Node.js 24 LTS dan Python 3.14 + `uv` native Bionic, serta loader
  `glibc` untuk CLI Linux ARM64 tanpa modifikasi. Tanpa overhead PRoot.
- **Sesi terhubung dan context board** — serah terima konteks, keputusan,
  dan diff Git antar-engine, worker paralel di worktree Git terisolasi,
  context board Markdown bersama
  (`.saisoe/context/{PLAN,DECISIONS,BOARD}.md`), dan koordinasi melalui
  MCP `saisoe-ctl` bawaan.
- **UI mobile-first** — tema Dark/Light/System, drawer geser tepi, header
  satu baris, linimasa aktivitas tool yang dikelompokkan, mention `@file`,
  slash command `/`, lampiran gambar, dikte suara, tombol Back Android,
  Command Palette `Ctrl/Cmd+K`, dan terminal `@xterm/xterm` interaktif
  dengan tombol modifier lunak.
- **Git, PR, Issues, dan Live Preview** — inspector worktree (stage/
  unstage, discard, ganti/buat branch, pull/push/merge, draf commit
  Conventional secara offline, pembuatan PR, tinjauan diff batch, tab
  GitHub Issues dengan **Work on Issue**), serta proxy Live Preview
  loopback dengan penemuan dev server otomatis dan Design Mode.

## Pembaruan OTA

Instalasi memeriksa
[`volvasight/saisoe-code`](https://github.com/volvasight/saisoe-code/releases/latest)
secara otomatis dalam dua tingkat:

- **Web Hot-OTA** (`.tar.gz` sekitar 250 KB): terverifikasi SHA-256,
  ditukar secara atomik dengan cadangan rollback otomatis, tanpa prompt
  pemasangan Android.
- **Pembaruan APK dalam aplikasi**: unduhan terverifikasi SHA-256 yang
  memicu pembaruan di tempat satu ketukan tanpa menghilangkan sesi atau
  engine terpasang.

Feed dapat diganti (fork sendiri atau `manifest.json` self-hosted) atau
pemeriksaan otomatis dimatikan di **Settings → System → Updates**.

---

## Keamanan

Baca bagian ini sebelum memasang:

- **SaIsoE Code bukan sandbox.** Engine berjalan dengan izin aplikasi yang
  sama dan dapat mengakses berkas yang dapat diakses aplikasi. Profil izin
  bawaan dan mode Full Auto menentukan seberapa bebas engine bertindak;
  perlakukan kode asing dan prompt dari sumber tak dikenal dengan
  hati-hati.
- **Izin aplikasi luas**, termasuk akses berkas dan pemasangan paket,
  karena aplikasi memasang engine dan perkakas. Pasang hanya APK dari
  rilis resmi repositori ini.
- **Token dan key** (9router, NVIDIA, MCP, konektor) disimpan di vault
  AndroidKeyStore, tidak ditampilkan lagi setelah disimpan, dan hanya
  disuntikkan ke proses engine yang diizinkan. Jangan membagikan token
  kepada siapa pun; setiap pengguna memasukkan tokennya sendiri.
- Daemon lokal hanya mendengarkan loopback (`127.0.0.1:45207`) dengan
  penjagaan auth/CSRF. Browser agent menolak URL `file://`, kredensial di
  URL, dan port daemon.

Lihat [`SECURITY.md`](SECURITY.md) untuk pelaporan kerentanan dan model
keamanan selengkapnya.

## Lapor bug

Buat issue di
[github.com/volvasight/saisoe-code/issues](https://github.com/volvasight/saisoe-code/issues)
dengan menyertakan:

- Versi aplikasi (Settings → System) dan model perangkat serta versi
  Android.
- Engine dan langkah persis untuk mengulang masalah.
- Screenshot atau teks error apa adanya. Sembunyikan token/key sebelum
  membagikan tangkapan layar atau log.

---

## Arsitektur

| Komponen | Path | Kegunaan |
| --- | --- | --- |
| Core DB, Git & Board | [`crates/saisoe-core`](crates/saisoe-core) | Penyimpanan SQLite WAL, siklus worktree Git (`diff`, `commit`, `merge`), context board bersama |
| PTY aman Bionic | [`crates/saisoe-pty`](crates/saisoe-pty) | Manajer PTY POSIX murni (`posix_openpt`), scrollback 2 MiB, deteksi status OSC 7501 |
| Driver agen | [`crates/saisoe-agents`](crates/saisoe-agents) | Klien ACP v1 stdio, driver Claude stream-json, driver Codex JSONL, loop tool Direct LLM, peluncur SSH/TUI |
| Manajer paket & binary | [`crates/saisoe-box`](crates/saisoe-box) | Penulis ulang prefix Termux, pemasang `.deb` dua repositori, pengunduh CLI terverifikasi |
| Orkestrator MCP | [`crates/saisoe-mcp`](crates/saisoe-mcp) | Server dan CLI MCP JSON-RPC 2.0 `saisoe-ctl` untuk orkestrasi antar-agen dan browser |
| Daemon lokal & OTA | [`crates/saisoe-daemon`](crates/saisoe-daemon) | Daemon REST/WS Axum loopback (`127.0.0.1:45207`), penjagaan auth/CSRF, mesin OTA dua tingkat |
| Web UI mobile-first | [`web/`](web) | React 18, TypeScript, Vite, Vanilla CSS, `@xterm/xterm`, `react-markdown` |
| Shell Android tipis | [`android/`](android) | Java platform murni (tanpa AndroidX), ForegroundService, vault `AndroidKeyStore`, sinkronisasi DNS, `ApkFileProvider` |

Lihat [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) untuk pembahasan
desain selengkapnya.

> **Catatan package ID:** paket Termux menanam path
> `/data/data/com.termux/...`. Package ID `id.volvasight.saisoecode` lebih
> panjang daripada ID upstream, sehingga berkas teks dan symlink ditulis
> ulang dengan ID penuh, sedangkan binary mempertahankan string tertanamnya
> dan menemukan library prefix melalui `LD_LIBRARY_PATH` atau loader
> wrapper. Jalur startup shell yang tertanam dinetralkan agar tidak
> menimbulkan error izin.

## Membangun dari sumber

### Prasyarat

- **Rust** (stable) + target `aarch64-linux-android`
  (`rustup target add aarch64-linux-android`)
- **Node.js 22+** dan `npm`
- **JDK 17** (kompilasi menargetkan bytecode Java 11)
- **Android SDK** (`platforms;android-35`, `build-tools;35.0.0`) dan
  **Android NDK** (atur `ANDROID_HOME` dan bila perlu `ANDROID_NDK_HOME`)

### Perintah

```bash
# Jalankan semua tes workspace Rust
cargo test --workspace

# Typecheck dan bangun Web UI
bash scripts/build-web.sh

# Bangun APK ARM64 bertanda tangan (package: id.volvasight.saisoecode)
bash scripts/build-apk.sh

# Bangun APK dev berdampingan (package: id.volvasight.saisoecode.dev)
bash scripts/build-apk.sh --dev

# Bangun bundel rilis OTA penuh (APK + web tar.gz + manifest.json)
bash scripts/build-ota.sh --repo <owner/repo>

# Bangun bundel Web Hot-OTA saja (tanpa membangun ulang APK)
bash scripts/build-ota.sh --repo <owner/repo> --skip-apk
```

Hasil build ditulis ke `dist/` (diabaikan Git).

---

## Rilis dan self-hosting OTA

Setiap push tag `v*` memicu
[`.github/workflows/release.yml`](.github/workflows/release.yml), yang
membangun `SaIsoECode-vX.Y.Z-arm64.apk`, `saisoe-web-vX.Y.Z.tar.gz`, dan
`manifest.json`, lalu menerbitkannya ke **GitHub Releases**.

Agar pembaruan di tempat tetap bekerja untuk semua pengguna, atur **4
secret repositori** berikut di **Settings → Secrets and variables →
Actions** sebelum push tag rilis:

- `SAISOE_KEYSTORE_BASE64` — keystore penandatanganan RSA (`.jks`) dalam
  base64
- `SAISOE_KEY_ALIAS` — alias key di dalam keystore
- `SAISOE_KEYSTORE_PASS` — kata sandi keystore
- `SAISOE_KEY_PASS` — kata sandi key

> Workflow rilis menolak membangun APK bila `SAISOE_KEYSTORE_BASE64` tidak
> ada, untuk mencegah ketidakcocokan tanda tangan yang tidak disengaja.

Untuk meng-host OTA dari fork atau server sendiri, masukkan `owner/repo`
atau URL `https://.../manifest.json` penuh di **Settings → System →
Updates**.

---

## Kontribusi

Kontribusi, laporan bug, dan pull request diterima. Silakan baca:

- [`CONTRIBUTING.md`](CONTRIBUTING.md) — alur kerja, konvensi kode, dan
  daftar periksa PR
- [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md) — pedoman komunitas
- [`CHANGELOG.md`](CHANGELOG.md) — riwayat rilis

## Lisensi

Berlisensi ganda di bawah salah satu dari:

- **MIT License** ([`LICENSE-MIT`](LICENSE-MIT))
- **Apache License, Version 2.0** ([`LICENSE-APACHE`](LICENSE-APACHE))

sesuai pilihan pengguna. SaIsoE Code berbasis Prabu Code; pemberitahuan hak
cipta asli di [`LICENSE-MIT`](LICENSE-MIT) dan teks Apache-2.0 di
[`LICENSE-APACHE`](LICENSE-APACHE) dipertahankan apa adanya.
