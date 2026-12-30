# metastrip — TODO & Roadmap

## 1. Yeni Formatlar

### Ses Dosyaları (MP3, FLAC, OGG, WAV, M4A)
- [ ] `lofty` crate'i ile harici bağımlılıksız ses metadata işleyicisi (`src/handlers/audio.rs`)
- [ ] ID3v1/v2, Vorbis Comments, APE ve MP4 ses etiketlerini inceleme ve temizleme
- [ ] Encoder yazılımı, yorum alanları ve gömülü albüm kapağı (picture) tespiti/temizliği
- [ ] Sentetik test dosyalarıyla entegrasyon testleri

### Video Dosyaları (MP4, MOV, M4V)
- [ ] Saf Rust ISOBMFF (box/atom) tabanlı kayıpsız video metadata işleyicisi (`src/handlers/video.rs`)
- [ ] `udta`, `meta`, `©xyz` (GPS), cihaz modeli ve oluşturma zamanı atomlarını inceleme ve temizleme
- [ ] Büyük video dosyalarında bellek dostu atom işleme ve bütünlük doğrulaması

### HEIC / AVIF & SVG
- [ ] **SVG (`src/handlers/svg.rs`):** `quick-xml` ile `<metadata>`, `rdf:RDF`, `dc:*`, Inkscape/Illustrator (`inkscape:*`, `sodipodi:*`) ve XML yorumlarını inceleme/temizleme
- [ ] **HEIC / AVIF:** ISOBMFF `meta` / `iinf` / `Exif` / `XMP` kutularının tespiti ve kayıpsız temizliği

---

## 2. Alan Bazlı Seçici Temizlik (Field-Level Selective Cleaning)
- [x] `CleanOptions` içine korunacak/hariç tutulacak alan anahtarları (`keep_keys: HashSet<String>`) eklenmesi
- [x] TUI sağ panelde (**Metadata Inspector**) seçili metadata satırında `Space` ile `REMOVE (-)` / `KEEP (=)` geçişi
- [x] Format işleyicilerinin (`image`, `pdf`, `office` ve yeni formatlar) seçilen tekil alanları koruyarak geri kalanını temizlemesi
- [x] CLI için `--keep <KEY>` (tekrarlanabilir) bayrağı

---

## 3. GitHub Actions CI & Hazır Release Binary'leri
- [ ] `.github/workflows/ci.yml`: Her push ve PR'da `cargo test`, `cargo clippy --all-targets -- -D warnings` ve `cargo fmt --check`
- [ ] `.github/workflows/release.yml`: `v*` tag'i atıldığında Linux (`x86_64-unknown-linux-gnu`, opsiyonel `musl`) ve macOS (`aarch64-apple-darwin`, `x86_64-apple-darwin`) için otomatik release derlemesi
- [ ] SHA-256 checksum dosyaları ile birlikte GitHub Releases'a otomatik yükleme
