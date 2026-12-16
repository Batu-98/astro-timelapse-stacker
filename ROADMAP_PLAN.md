# Astro Timelapse Stacker — Uzun Vadeli Geliştirme Planı (`v0.3.0` – `v0.7.0`)

**Kaynak:** [GitHub Issue #2 (`improvements`)](https://github.com/Batu-98/astro-timelapse-stacker/issues/2) + mimari rafinasyon önerileri  
**Mevcut Baz:** `v0.2.0` (Sliding-Window Ring Buffer, Pre-Demosaic Calibration, Wide-Angle Local Mesh, Freeze Ground, Direct FFmpeg Export, Photoshop-uyumlu Meteor Layered TIFF `Lr16`) + `origin/main` üzerinde merge edilmiş **PR #1 (`gui-revision`)** modüler 6-kartlı GUI.  
**Çalışma Biçimi:** Bu dosya yerel çalışma ve hızlı iterasyon için ana yol haritasıdır. Her faz bağımsız, test edilmiş ve geriye uyumlu bir sürüm olarak teslim edilir.

---

## 1. Ürün Kimliği ve Stratejik Tasarım İlkeleri

**Astro Timelapse Stacker**'ı pazarda benzersiz kılan temel değer önerisi:
- **Tek, hafif, kurulumsuz saf Rust ikilisi (~10 MB)** — ağır runtime veya C kurulumu gerektirmez.
- **Sınırlı RAM (Ring Buffer)** — 500–1000 karelik 24–60 MP RAW sekanslarında her kareyi en fazla 1 kez decode eder.
- **Gece Timelapse Uzmanı** — Sequator'ın astro stacking gücü + LRTimelapse'ın zamansal tutarlılık/geçiş akışı tek bir açık kaynak araçta.

### Issue #2 Üzerinde Yapılan 5 Stratejik İyileştirme

| Konu | Issue #2 İlk Taslak | Önerilen Rafine Tasarım | Neden? |
| :--- | :--- | :--- | :--- |
| **A. Gaia & Plate Solving** | 8–9 bilimsel format (`HDF5`, `Parquet`, `NPY`, `FITS`...) + sıfırdan blind plate solver | Kompakt format adaptörleri (`CSV`, `TSV`, `SQLite`, `FITS`) + **parlak yıldız kataloğu (`mag < 11`, ~15–30 MB)** + opsiyonel **ASTAP CLI köprüsü** + ilk kare WCS çözüp kalan 500 kareye homografiyle WCS yayılımı + katalogsuz **Planckian yıldız renk kalibrasyonu** | `hdf5-sys`/`arrow` gibi ağır C/derleme bağımlılıklarıyla 10 MB'lık hafif binary kimliğini bozmamak; geniş açı timelapse'te `mag < 11` fazlasıyla yeterli ve 1. kare WCS yayılımı 100× daha hızlı. |
| **B. Lightroom Motoru & Maskeler** | Her maskeye ayrı 14 slider + ayrı Curve + tam Adobe maske XMP şeması | Global Adjustments + RGB Curve + otomatik **Sky / Foreground** + hafif katmanlı **Radial / Brush** maskeler + **Keyframe (Holy Grail) İnterpolasyonu** + `.xml` sidecar & ACR/Lightroom `crs:` `.XMP` okuma/yazma | Bakım yükü aşırı bir Lightroom klonu yerine gece timelapse'in asıl ihtiyacı olan **gün batımı→gece Holy Grail keyframe geçişini** ve Lightroom `.XMP` entegrasyonunu çözmek. |
| **C. AI Modülleri** | `AI Denoise`, `AI Auto Sky`, `AI Star Shape Refinement` | **AI Star Shape çıkarıldı** (klasik deterministik PSF); **Klasik Chroma/Wavelet Denoise** önce; `AI Auto Sky` ve opsiyonel `AI Denoise` en son fazda **harici indirilebilir ONNX eklentisi** (`ort` feature flag'i) | Astro camiasında "AI yıldız uydurdu" riskini sıfırlamak, çekirdek ikiliyi 200 MB ONNX ağırlığıyla şişirmemek, model yoksa klasik fallback garantisi vermek. |
| **D. Menü & UX Sadeliği** | Sol menüde 1–9 eski yapı | PR #1'in modüler accordion mimarisi korunur: `Program Settings` en üstte kapalı/kompakt kart (+ üst bar `⚙` kısayolu), `Astro Settings` **konum 4**'te (her seçenek bağımsız ON/OFF), tek ana çalıştırma butonu (`Start Batch Stack` / `Start Meteor Scan`) korunur | Arayüzün yeni kullanıcıyı boğmadan temiz, tutarlı ve genişleyebilir kalması. |
| **E. Gökyüzü Bölgesi / H-Alpha** | Genel "sky-map-aware nebulosity/H-alpha" | Yerleşik hafif **Derin Uzay / H-Alpha Bölge Kataloğu** (Messier, Sharpless H-II, Barnard karanlık bulutsuları, Samanyolu/Orion/Cygnus poligonları — birkaç KB JSON) | Koordinat bazlı ağırlık haritasının rastgele kırmızı filtreye dönüşmemesi; gerçekten bulutsu olan bölgede yıldız maskesi korumasıyla çalışması. |

---

## 2. Hedef Sol Menü ve İşlem Hattı Mimarisi

### Sol Panel Accordion Sıralaması (`crates/tlstack-gui/src/panels/sidebar/model.rs`)
PR #1 ile gelen 6 mevcut kart korunarak yeni bölümler eklenir (tüm yeni kartlar varsayılan kapalı + tek satır özet + durum noktası ile):

| Sıra | Kart (`Section`) | Durum / Rol | Faz |
| :---: | :--- | :--- | :---: |
| **0** | **`Program Settings`** | **Yeni (En Üstte)** — CPU/GPU/Auto, Eco/Balanced/Max, RAM/Thread limitleri, AI model durumu (+ üst bar `⚙` kısayolu) | Faz 1 |
| 1 | `Sequence & Calibration` | Mevcut (PR #1) | Baz |
| 2 | `Sliding Window` | Mevcut (PR #1) | Baz |
| 3 | `Star Alignment & Stacking` | Mevcut (PR #1) | Baz |
| **4** | **`Astro Settings`** | **Yeni (Konum 4)** — Her alt özellik bağımsız **ON/OFF** anahtarlı | Faz 1–4 |
| 5 | `Freeze Ground & Sky Mask` | Mevcut (PR #1) | Baz |
| **6** | **`Photo Adjustments & Masks`** | **Yeni** — Global Ton/Renk, RGB Curve, Katmanlı Maskeler, Keyframe, `.xml` / `.XMP` | Faz 2 |
| **7** | **`Watermark`** | **Yeni** — ON/OFF, görsel seçimi, Boyut/Konum/Opaklık, kök klasör presetleri | Faz 1 |
| 8 | `Output & Video` | Mevcut (PR #1 + Meteor Layered TIFF `v0.2.0`) | Baz |
| 9 | `Batch Queue` | Mevcut (PR #1) | Baz |

### Aşama Önbellekli (Stage-Cached) Proxy & Tam Çözünürlük İşlem Hattı

```mermaid
flowchart LR
    S0["RAW / TIFF Decode + Calibration"] --> S1["Star Detect + Align + Stack (Ring Buffer)"]
    S1 --> S2["Astro Stage (EXIF/WCS, Color, Shape, Reduction, Nebulosity, Anti-Flicker)"]
    S2 --> S3["Develop Stage (Global Tone, Curves, Layered Masks, Keyframes)"]
    S3 --> S4["Orientation (Rotate/Flip) + Watermark"]
    S4 --> S5["Export (TIFF/PNG/JPEG, FFmpeg Video, Meteor Layered TIFF)"]

    C1[("Stage Cache (Frame/Window + Param Hash)")] -.-> S1
    C1 -.-> S2
    C1 -.-> S3
    P1["Proxy Path (<=1600px, Auto Debounced)"] -.-> S2
    P1 -.-> S3
    P1 -.-> S4
```

- **Önbellek Geçersizleştirme Kuralı:** Alt aşamadaki bir ayar değiştiğinde (ör. `Curves`, `Saturation`, `Watermark`, `Rotate/Flip`), üst aşama çıktıları (`S1` stack, `S2` star mask / WCS) yeniden hesaplanmaz; sadece etkilenen alt aşamalar anında çalışır.
- **Proxy vs Tam Çözünürlük:** `Auto` önizleme açıkken slider/maske sürüklemeleri `<= 1600px` proxy tampon üzerinde ~50–150 ms debounced çalışır; `Refresh` butonu veya toplu `Start Batch Stack` tam çözünürlükte çalışır.

---

## 3. Ön Adım — Faz 0: `origin/main` Senkronizasyonu ve Baz Doğrulama

**Amaç:** Lokal çalışma dalını GitHub `origin/main` (merge edilmiş PR #1 `gui-revision`) ile birleştirip tüm mevcut özelliklerin (özellikle `v0.2.0` Meteor Layered TIFF kontrollerinin yeni `panels/sidebar/output.rs` içinde) eksiksiz çalıştığını doğrulamak.

### Yapılacaklar
1. `git fetch origin` ve `git pull --rebase` (veya temiz merge) ile `PR #1` modüler GUI kodunu yerele almak.
2. `v0.2.0` Meteor Layered TIFF GUI kontrollerinin yeni modüler `crates/tlstack-gui/src/panels/sidebar/output.rs`, `state/mod.rs`, `actions.rs` ve `worker.rs` dosyalarında eksiksiz olduğunu doğrulamak / taşımak.
3. PR #1'deki hızlı kazanım küçük iyileştirmeleri (ör. `frames.rs` filtre temizleme `×`, yeniden başlatma sonrası preset *modified* göstergesi, ölü `preview_stats` dalı temizliği) isteğe bağlı olarak kapatmak.
4. `cargo test --release --workspace` ve `cargo build --release --workspace` → 0 uyarı, tüm core + 32 GUI testi yeşil.

---

## 4. Faz 1 (`v0.3.0`) — Altyapı, Performans, Önizleme, Watermark ve İlk Astro Paketi

**Odak:** En yüksek günlük kullanım değeri + sonraki tüm fazların üzerine oturacağı temiz mimari omurga.

### 4.1. `Program Settings` ve Hesaplama/Kaynak Yönetimi
- **Yeni modül:** `crates/tlstack-core/src/compute.rs`
  - `ComputeMode`: `Cpu`, `Gpu`, `AutoFastest` (Faz 1'de donanım algılama + güvenli CPU yürütme soyutlaması hazır; gerçek `wgpu` shader'ları Faz 3'te tak-çalıştır olarak bağlanır).
  - `PerformanceProfile`: `Eco` (%40 çekirdek, düşük RAM bütçesi), `Balanced` (%75 çekirdek, varsayılan), `Max` (%100 çekirdek).
  - `ResourceConfig`: `compute_mode`, `profile`, `max_threads: Option<usize>`, `ram_budget_mb: usize`, `cache_budget_mb: usize`.
  - **Bounded Worker & Rayon Pool:** `rayon::ThreadPoolBuilder` ile iş parçacığı sayısını `ResourceConfig`'e göre sınırlandırma (sistemin donmasını engeller).
  - **Kalıcı Config:** `PersistedGuiState` + TOML config altında doğrulamalı kaydetme/yükleme.
- **GUI:** `crates/tlstack-gui/src/panels/sidebar/program.rs` (`Section::ProgramSettings`, en üstte, kapalı özet ör. `Auto · Balanced · 8T`) + üst bar sağ köşede `⚙` kısayolu.

### 4.2. Proxy Önizleme (`Auto` / `Refresh`), Aşama Önbelleği ve Yönlendirme
- **Yeni modül:** `crates/tlstack-core/src/cache.rs` & `crates/tlstack-core/src/transform.rs`
  - `StageCache`: LRU + `cache_budget_mb` sınırı; anahtar = `(frame_or_window_id, upstream_param_hash)`.
  - `Orientation`: `rotation_quarter_turns: u8` (`0, 1, 2, 3`), `flip_h: bool`, `flip_v: bool` (orijinal RAW/TIFF dosyasına diskte **asla** dokunmadan bellekte/export'ta uygulanır).
- **GUI (`panels/viewport_toolbar.rs`, `panels/canvas.rs`, `worker.rs`):**
  - Önizleme üst çubuğuna **`Auto`** toggle (slider/ayar değişince ~180 ms debounce ile proxy güncelleme) ve **`Refresh`** butonu (aktif tüm ayarları isteğe bağlı tam çözünürlükle uygula).
  - **4 Yönlendirme Butonu:** `Rotate 90° CW`, `Rotate 90° CCW`, `Flip Horizontal`, `Flip Vertical`.
  - Mevcut tek ana buton (`Start Batch Stack` / `Start Meteor Scan`) korunur; ikinci bir "Start Process" butonu eklenmez.

### 4.3. `Watermark` Modülü ve Kök Klasör Presetleri
- **Yeni modül:** `crates/tlstack-core/src/watermark.rs`
  - `WatermarkConfig`: `enabled: bool`, `image_path: Option<PathBuf>`, `scale_pct: f32` (görüntü genişliğine oranlı `%2..%50`), `anchor: WatermarkAnchor` (9 bölge: Sol-Üst .. Sağ-Alt), `offset_x_pct: f32`, `offset_y_pct: f32`, `opacity: f32` (`0.0..1.0`).
  - Desteklenen formatlar: `.png` (alfa kanallı), `.jpg`/`.jpeg`, `.webp` (`image` crate `webp` özelliği ile).
  - `WatermarkPresetStore`: Uygulama kök dizininde (`<exe_dir>/presets/watermarks/`, yazma izni yoksa kullanıcı config klasörüne güvenli fallback + bilgi mesajı) `<preset_name>.toml` + göreceli/kopyalanmış görsel varlığını saklar ve listeler.
  - Linear/gamma uzayında temiz straight-alpha bileşimi (proxy önizlemede ve export'ta birebir aynı oran).
- **GUI:** `crates/tlstack-gui/src/panels/sidebar/watermark.rs` (`Section::Watermark`).
- **CLI:** `--watermark <IMG>`, `--watermark-preset <NAME>`, `--watermark-opacity`, `--watermark-scale`.

### 4.4. `Astro Settings` (Konum 4) — İlk Deterministik Paket
Her seçenek kendi **ON/OFF** anahtarına sahip olacak şekilde `crates/tlstack-core/src/astro.rs` + `crates/tlstack-gui/src/panels/sidebar/astro.rs`:
1. **Anti-Flicker (`ON/OFF` + `Strength 0.0..1.0` + pencere yarıçapı):**
   - İki aşamalı zamansal yumuşatma: önce hafif geçişle her karenin gökyüzü medyan RGB + luminans eğrisi (veya ring buffer'daki `k-R..k+R` komşuların hareketli medyan/Savitzky-Golay filtresi) çıkarılır; her kare yumuşatılmış hedef eğriye göre çarpan/offset ile dengelenir.
   - Hem parlaklık titremesini hem de renk sıcaklığı / ay doğumu dalgalanmalarını yumuşatır.
2. **Star Masking & Star Saturation (`ON/OFF` + `Saturation -1.0..+2.0` + `Mask Feather`):**
   - Mevcut `detect_stars` + yerel PSF yarıçapından yumuşak kenarlı 0..1 `StarMask` üretir.
   - Yıldız maskesi üzerinden yıldız renk doygunluğunu artırıp azaltır (arka plan gürültüsünü renklendirmeden!).
3. **Star Reduction (`ON/OFF` + `Strength 0.0..1.0`):**
   - `Star Shape Correction` yuvasının hemen altında yer alır.
   - Yıldız çekirdek merkezini koruyarak yalnızca dış hale/kanatları yerel morfolojik erozyon + radyal yumuşak harmanlama ile daraltır (kara halka / ringing oluşturmadan!).
4. **Klasik Chroma / Wavelet Denoise (`ON/OFF` + `Strength 0.0..1.0`):**
   - YCbCr/Lab benzeri renk kanallarında yıldız maskesi korumalı kenar-koruyucu (bilateral) renk gürültüsü temizliği — sönük yıldızları silmeden renk beneklerini yok eder.

### Faz 1 Doğrulama & Kabul Kriterleri
- Sentetik testler:
  - Yapay ±%15 kare-kare titreme (flicker) eklenmiş 15 karelik sekans → Anti-Flicker sonrası kareler arası medyan sapma `> 70%` azalmalı.
  - Star Reduction → yıldız FWHM yarıçapı belirgin küçülürken çekirdek tepe parlaklığı korunmalı ve karanlık halka (undershoot) olmamalı.
  - Watermark preset kaydet/yükle + Rotate/Flip round-trip (4× `90° CW` orijinale bit-düzeyinde dönmeli; diskteki kaynak dosya `mtime`/hash değişmemeli).
  - StageCache birim testi: Watermark veya Orientation değişince upstream stack cache hit oranı `%100`.
- Gerçek `tests/TL01` testi: Proxy preview < 200 ms, `Balanced` profilde UI tepkili, 0 uyarı.

---

## 5. Faz 2 (`v0.4.0`) — Standalone Photo Adjustments, Curves, Katmanlı Maskeler, Keyframe (Holy Grail) & `.xml` / `.XMP`

**Odak:** Harici Photoshop/Lightroom gerektirmeden renk/ton düzenleme, bölgesel maskeleme, Holy Grail keyframe geçişi ve çift yönlü non-destructive `.xml` / `.XMP` uyumluluğu.

### 5.1. Standalone Geliştirme Motoru (`crates/tlstack-core/src/develop.rs`)
- **Master ON/OFF** + tek tık Reset:
  - **Renk:** `White Balance` (Kelvin `2000..12000K` veya göreceli Temperature `-100..+100`), `Tint` (`-100..+100`), `Vibrance`, `Saturation`
  - **Ton:** `Exposure` (EV), `Contrast`, `Highlights`, `Shadows`, `Whites`, `Blacks` (yumuşak roll-off spline tabanlı — sert kırpma yapmaz)
  - **Detay:** `Texture` (ince ölçek yerel kontrast), `Clarity` (orta ölçek yerel kontrast — hızlı ayrılabilir Gaussian piramit), `Deblur` (klasik kenar-koruyucu unsharp / hafif Richardson-Lucy)
  - **Tone Curve (`ToneCurve`):** `Master (RGB)` + `R`, `G`, `B` kanalları için monotone cubic Hermite (Fritsch-Carlson) spline kontrol noktaları + 16-bit LUT (`65536` giriş → mikrosaniyeler içinde uygulanır!).
- **GUI:** İnteraktif sürüklenebilir eğri editörü (`crates/tlstack-gui/src/ui/curve_editor.rs`) — nokta ekleme, sürükleme, sağ tıkla silme, sıfırlama.

### 5.2. Katmanlı Maskeleme Sistemi (`crates/tlstack-core/src/masks.rs`)
- **Maske Yığını (`MaskStack`):**
  - Master ON/OFF + her katman için: `id`, `name`, `enabled`, `inverted`, `feather_px`, `opacity`, `kind`, ve o katmana özel yerel `LocalAdjustments` (WB/Tint, Exposure, Contrast, Highlights, Shadows, Whites, Blacks, Texture, Clarity, Deblur, Vibrance, Saturation, opsiyonel Curve).
  - Katman yönetimi: Ekle, Sırala (yukarı/aşağı), Çoğalt, Sil, Yeniden Adlandır, Alt-maske Ekle/Çıkar (Add/Subtract kombinasyonu).
- **4 Maske Türü:**
  1. **Radial Gradient Mask:** Merkez `(cx, cy)`, `(rx, ry)`, döndürme açısı `angle`, `feather`, `invert` — önizleme tuvali üzerinde doğrudan sürüklenebilir tutamaçlar.
  2. **Brush Mask:** Mevcut `SkyMask` boyama altyapısının genişletilmiş hali — fırça boyutu, akış/opaklık, silgi, `feather`, Undo/Redo; sıkıştırılmış PNG/RLE maske tamponu olarak saklanır.
  3. **Auto Sky Mask:** Mevcut horizon/gökyüzü maskesi (+ Faz 5'te AI Auto Sky açıldığında otomatik AI segmentasyon + zamansal yumuşatma; kapalıysa klasik ufuk/kontrast tabanlı otomatik gökyüzü maskesi).
  4. **Foreground Mask:** `Auto Sky Mask`'in tersi (+ bağımsız `feather` & `invert` + Faz 5'te AI Foreground desteği).

### 5.3. Keyframe (Holy Grail) İnterpolasyonu (`crates/tlstack-core/src/keyframes.rs`) *(Öneri B)*
- Kullanıcı sekans içinde istediği kareleri **Keyframe** olarak işaretleyebilir (ör. kare 1, kare 120, kare 350).
- Ara karelerin global ton/WB/Exposure/Curve parametreleri smoothstep / monotone kübik eğriyle otomatik interpolate edilir; Anti-Flicker ile birleşince kusursuz gün batımı → Samanyolu → gün doğumu ("Holy Grail") timelapse üretir.
- Timeline scrubber üzerinde keyframe elmas işaretleri ve `Add/Remove Keyframe` kısayolu.

### 5.4. Non-Destructive `.xml` ve ACR/Lightroom `.XMP` Sidecar (`crates/tlstack-core/src/sidecar.rs`)
- **Native `.xml` Sidecar (`quick-xml` crate):**
  - Kaynak fotoğrafın yanına `<stem>.tlstack.xml` (veya klasör düzeyinde `project_adjustments.xml`) olarak tüm global ayarları, Curve noktalarını, tüm katmanlı maskeleri (şekiller, brush RLE/base64, feather, invert, yerel ayarlar) ve keyframe'leri kaydeder.
  - **Otomatik İlk Yükleme:** Klasör/fotoğraf ilk açıldığında eşleşen `.xml` (yoksa ve ayar açıksa `.xmp`) otomatik okunur ve önizleme doğrudan bu ayarlarla gösterilir.
- **Adobe Camera Raw / Lightroom `.XMP` Okuma & Yazma:**
  - Standart RDF/XML zarfı içinde `crs:` niteliklerini (`crs:Temperature`, `crs:Tint`, `crs:Exposure2012`, `crs:Contrast2012`, `crs:Highlights2012`, `crs:Shadows2012`, `crs:Whites2012`, `crs:Blacks2012`, `crs:Texture`, `crs:Clarity2012`, `crs:Vibrance`, `crs:Saturation`, `crs:ToneCurvePV2012*`) okur ve yazar.
  - **Bilinmeyen Metadata Koruması:** Mevcut bir `.xmp` dosyası güncellenirken bilinmeyen tüm `exif:`, `xmp:`, `dc:`, `lr:`, `photoshop:` ve özel `crs:` düğümleri korunur; yalnızca eşlenen alanlar güncellenir.
  - **Ham Dosya Dokunulmazlığı:** RAW/kaynak görseller diskte yalnızca salt-okunur açılır; hiçbir işlem orijinal dosyayı değiştirmez.

### Faz 2 Doğrulama & Kabul Kriterleri
- `.xml` round-trip testi (global + RGB curves + 4 maske türü + keyframe'ler).
- `.XMP` round-trip + bilinmeyen tag koruma testi (Lightroom'dan çıkmış gerçek örnek `.xmp` üzerindeki bilinmeyen `xmp:Rating`, `dc:subject`, `crs:LensProfile*` alanlarının yazma sonrası bozulmadığını doğrula).
- Keyframe interpolasyon testi: Kare 0 (`EV=0.0`) ve Kare 10 (`EV=2.0`) arası kare 5'te `EV ≈ 1.0`, pürüzsüz eğri.
- Proxy önizleme hız testi: 24 MP karede Curve/Exposure sürüklerken proxy güncelleme `< 40 ms`.

---

## 6. Faz 3 (`v0.5.0`) — `wgpu` GPU Hızlandırma, EXIF/Sensör Çözümleyici ve Klasik Star Shape Correction

**Odak:** Gerçek GPU hızlandırma (`CPU / GPU / Auto`) ve kamera geometrisi + klasik yıldız şekli düzeltme.

### 6.1. `wgpu` Compute Shader Backend (`crates/tlstack-core/src/gpu.rs`, opsiyonel `gpu` cargo feature — varsayılan açık)
- **Cihaz Algılama (`ComputeBackendManager`):**
  - Vulkan (Windows/Linux), DX12 (Windows), Metal (macOS) adaptörlerini algılar; VRAM bütçesini `Program Settings`'teki limite göre kontrol eder.
  - `Auto (Fastest)` modu: uyumlu GPU + yeterli VRAM varsa GPU, yoksa veya herhangi bir shader/buffer hatası oluşursa loglayıp **sessizce ve hatasız CPU yoluna düşer**.
- **GPU'ya Taşınacak Ağır Aşamalar (WGSL Compute Shaders):**
  1. `warp_and_stack.wgsl` — StarTransform homografi + 16×12 lokal mesh + Catmull-Rom/bilinear warp + Kappa-Sigma/Median/Mean stacking + Horizon SkyMask harmanlama.
  2. `develop_and_mask.wgsl` — Global ton/renk + 1D Curve LUT + katmanlı maske değerlendirme + Watermark bileşimi (özellikle 24–60 MP toplu export ve anlık önizleme için dev hız artışı!).
- **CPU / GPU Parity Testi:** Aynı sentetik sahnede CPU ve GPU çıktılarının maksimum piksel farkı `<= 2 / 65535` olmalı.

### 6.2. EXIF Okuyucu & Kamera Sensör Pixel-Pitch Tablosu (`crates/tlstack-core/src/exif.rs`)
- **EXIF Çıkarımı:**
  - RAW dosyalarda `rawler`'ın mevcut metadata'sı + TIFF/JPEG/PNG için hafif saf Rust `kamadak-exif` crate'i ile `FocalLength`, `Make`, `Model`, `ExposureTime`, `ISOSpeedRatings`, `FNumber` okunur.
- **Yerleşik Kamera Sensör Tablosu (`data/camera_sensors.json` — `include_str!` ile gömülü):**
  - Yaygın astro kameraları (Nikon D5300/D750/D850/Z6/Z7/Z8, Canon 6D/R5/R6/Ra, Sony A7 III/IV/S III/R IV/V, Fujifilm X-T3/4/5, ZWO ASI serisi vb.) için sensör genişliği (mm) ve piksel aralığı (`pixel_pitch_um`).
  - Otomatik hesaplanan **Plate Scale**:
    $$\text{scale (arcsec/px)} = 206.265 \times \frac{\text{pixel\_pitch\_}\mu\text{m}}{\text{focal\_length\_mm}}$$
  - EXIF eksikse veya manuel lens (Samyang 14mm vb.) kullanılıyorsa `Astro Settings` içinde **Manuel Override** (`Focal Length mm` & `Pixel Pitch µm`).

### 6.3. Klasik Star Shape Correction (`crates/tlstack-core/src/star_shape.rs`)
- `Astro Settings` içinde **ON/OFF** + `Strength` + `Elongation Threshold` + `Corner Weight` slider'ları (Star Reduction'ın hemen üstünde).
- **Deterministik Algoritma (sahte yıldız üretmez):**
  - Tespit edilen her yıldız yaması üzerinde 2. moment kovaryans matrisiyle eliptiklik ($e = 1 - b/a$) ve yönelim açısı ($\theta$) ölçülür.
  - Yalnızca eşik üstü uzamış/komalı yıldız yamalarında (yıldız merkezinden dışa doğru yumuşak pencere içinde) yönlü (anisotropic) PSF daraltma / radyal simetrizasyon uygulanır.
  - Arka plan ve bulutsu pikselleri yıldız maskesi ile tamamen korunur.

### Faz 3 Doğrulama & Kabul Kriterleri
- `wgpu` CPU vs GPU sayısal eşitlik testi + GPU hata simülasyonu CPU fallback testi.
- Gerçek `tests/TL01` Nikon D5300 `.NEF` dosyalarından EXIF (`Make`, `Model`, `FocalLength`) ve sensör tablosu eşleşmesinin doğru plate scale üretmesi.
- Sentetik eliptik/koma bozulmalı yıldız testinde eliptikliğin belirgin düşmesi ve yeni sahte nokta/halka oluşmaması.

---

## 7. Faz 4 (`v0.6.0`) — Plate Solving, Kompakt Gaia Kataloğu, Star Color Calibration ve Sky-Map Nebulosity / H-Alpha

**Odak:** Gerçek astronomik gökyüzü koordinatı (WCS) farkındalığı, fotometrik yıldız rengi ve bilimsel bölge bazlı bulutsu/toz/H-alpha iyileştirmesi.

### 7.1. Tek Seferlik Katalog Kurulumu & Çoklu Format Adaptörü (`crates/tlstack-core/src/catalog.rs`)
- **Desteklenen Hafif/Yaygın Formatlar (temiz `StarCatalogLoader` trait adaptörleri):**
  - `CSV` / `TSV` (Gaia DR3 TAP/VizieR dışa aktarımları — sıfır ekstra C bağımlılığı)
  - `SQLite` (`.db`/`.sqlite` — `rusqlite` bundled; hızlı RA/Dec uzamsal indeks sorgusu için en ideal yerel format!)
  - `FITS` (saf Rust hafif FITS tablo okuyucu veya `fitsio` olmadan kompakt FITS binary-table parser)
  - `JSON` / `NPY` (küçük özel indeksler için hafif saf Rust okuyucu)
  - *(Not: Ağır C/Arrow bağımlılığı getiren `HDF5`/`Parquet` yerine kullanıcıya tek tıkla "Convert/Index to local SQLite" veya CSV/FITS desteği önerilir; istenirse ayrı optional Cargo feature olarak açılabilir.)*
- **GUI (`Astro Settings` üstünde):** Tek seferlik klasör/dosya seçici + kalıcı yol kaydı + doğrulama rozeti (`✓ Gaia SQLite · 1.2M stars (mag ≤ 11.5)`) + `Change` butonu.

### 7.2. Plate Solving + Timelapse WCS Yayılımı (`crates/tlstack-core/src/platesolve.rs`)
- **Çift Çözücü Motoru:**
  1. **Yerleşik Hızlı Quad-Hash Çözücü:** EXIF'ten gelen bilinen FOV/plate scale (±%15 tolerans) ile yerel katalogdan 4-yıldız geometrik asterizm (quad) eşleştirme + TAN projeksiyon WCS (`CRVAL`, `CRPIX`, `CD` matrisi) fiti.
  2. **Opsiyonel ASTAP CLI Köprüsü:** Kullanıcının sisteminde `astap_cli` varsa (veya seçildiyse) ultra-hızlı kör çözüm + `.wcs` okuma.
- **Timelapse Hızlandırması (Prior-Frame WCS Seeding):**
  - Referans karede WCS çözüldükten sonra, sonraki tüm kareler mevcut yıldız homografisi $H_{\text{ref} \to k}$ ile anında WCS tahmini alır ve birkaç milisaniyede rafine edilir (500 kareyi çözmek dakikalar yerine ~2–5 saniye sürer!).
  - Çözülemeyen karelerde (bulutlu vb.) temiz fallback uygulanır, pipeline asla çökmez.

### 7.3. Star Color Calibration (`ON/OFF`)
- **Mod 1 (Plate-Solved / Fotometrik — Gaia `BP-RP` rengi varsa):** Çözülen yıldızların katalogdaki gerçek renk sıcaklığı (`BP-RP` / `B-V`) ile görüntüdeki ölçülen RGB oranları karşılaştırılıp sağlam (RANSAC/medyan) 3×3 veya kanal kazanç beyaz dengesi hesaplanır.
- **Mod 2 (Katalogsuz Fallback):** Yıldız topluluğu beyaz noktası / Planckian locus fiti ile atmosferik ve ışık kirliliği kaynaklı yapay renk kaymaları temizlenir.

### 7.4. Sky-Map-Aware Nebulosity, Dust & H-Alpha Boost (`ON/OFF` + Sliders)
- **Yerleşik Hafif Gökyüzü Bölge Kataloğu (`data/sky_regions.json` — `include_str!` ile gömülü):**
  - Bilinen büyük H-II / H-alpha emisyon bölgeleri (Orion/Barnard's Loop, Cygnus/North America/Sadr, Lagoon/Trifid, Carina, Rosette, California, Heart & Soul vb.), Samanyolu karanlık toz şeritleri (Great Rift, Pipe, Rho Ophiuchi) ve büyük yansıma bulutsularının `(RA, Dec, radius_deg, region_type)` kayıtları.
- **Çalışma Mantığı:**
  - Çözülen WCS ile görüntü FOV'una düşen bölgeler piksel uzayına projekte edilip yumuşak geçişli **bölgesel ağırlık haritası** ($W_{\text{H}\alpha}(x, y)$, $W_{\text{dust}}(x, y)$) oluşturulur.
  - Sadece ilgili bölgelerde (ve **yıldız maskesi korumasıyla**) seçici H-alpha kırmızı-kızıl kontrastı ve toz/bulutsu yerel kontrastı artırılır; bulutsu olmayan gökyüzü bölgeleri yapay biçimde boyanmaz.
  - **Anti-Flicker Entegrasyonu:** Gökyüzü döndükçe bölge sınırlarının kadraja giriş/çıkışında titreme olmaması için bölgesel ağırlıklar kadraj kenarlarında yumuşakça sönümlenir ve Anti-Flicker ile uyumlu çalışır.

### Faz 4 Doğrulama & Kabul Kriterleri
- Sentetik bilinen RA/Dec + TAN WCS yıldız alanı → yerleşik çözücü `< 0.05°` doğrulukla WCS çözmeli ve 10 kareye homografiyle `< 2"` hata ile yaymalı.
- Katalog renk kayması testi → yapay yeşil/mor kaymalı yıldız alanı kalibrasyon sonrası nötr Planckian renklere dönmeli.
- Boş gökyüzü bölgesi testi → bilinen H-alpha bölgesi içermeyen FOV'da `W_Halpha == 0` olmalı (sıfır yapay boyama).

---

## 8. Faz 5 (`v0.7.0`) — Opsiyonel AI Modülleri (İndirilebilir ONNX Runtime)

**Odak:** Çekirdek ikiliyi şişirmeden, yalnızca gerçekten yüksek değer üreten 2 modül için opsiyonel ONNX Runtime desteği (her zaman klasik deterministik fallback ile).

### Kapsam (`Program Settings -> AI Acceleration / Models`)
- Cargo feature: `ai-onnx` (opsiyonel; `ort` crate ile DirectML / CUDA / CoreML / CPU Execution Providers).
- Modeller binary'ye **gömülmez**; `<app_root>/models/` (veya kullanıcı config dizini) altına indirilebilir / seçilebilir olarak yönetilir (SHA-256 doğrulamalı).
1. **AI Auto Sky & Foreground Segmentation (`ON/OFF`):**
   - Karmaşık ağaç dalları, şehir ışıkları ve dağ siluetlerinde yüksek doğruluklu otomatik gökyüzü/ön plan maskesi.
   - **Zamansal Maske Yumuşatma:** Timelapse kareleri arasında ufuk kenarı titremesini önlemek için ardışık kare maskeleri zaman ekseninde yumuşatılır (statik tripod çekiminde ilk kare / medyan maske kilidi seçeneği).
2. **AI Denoise (`ON/OFF` + `Strength` slider):**
   - Yalnızca astro-uyumlu (yıldız koruma testi geçmiş) veya yıldız maskesi ile korunan (`star_mask` üzerinde orijinal/stack pikseli koruyarak sadece arka planı temizleyen) ONNX denoise akışı.
- **Kesinlikle AI Dışında Tutulanlar:** Plate solving (Gaia), Star Color Calibration, Star Shape Correction, Sky-Map Nebulosity/H-Alpha, Photo Adjustments/Curves, Anti-Flicker, Orientation/Flip, Watermark.

---

## 9. Harici Kütüphane ve Veri Dosyası Matrisi

| Faz | Crate / Kütüphane | Amaç | Not / Özellik Bayrağı |
| :---: | :--- | :--- | :--- |
| Faz 1 | `image` (`webp` feature) | `.PNG`/`.JPG`/`.WEBP` watermark okuma | Zaten workspace'te mevcut |
| Faz 1 | `xxhash-rust` (veya `blake3` / `std` SipHash) | StageCache parametre & dosya hash'i | Çok hafif, saf Rust |
| Faz 2 | `quick-xml` | `.xml` sidecar & ACR/Lightroom `.XMP` okuma/yazma | Saf Rust, bilinmeyen XML düğüm koruma dostu |
| Faz 3 | `wgpu` + `pollster` + `bytemuck` | CPU/GPU/Auto compute shaders (Vulkan/DX12/Metal) | Opsiyonel `gpu` feature (varsayılan açık) |
| Faz 3 | `kamadak-exif` | TIFF/JPEG EXIF (`FocalLength`, `Make`, `Model`) | Saf Rust, çok hafif (RAW'da `rawler` kullanılır) |
| Faz 3 | `data/camera_sensors.json` | Kamera sensör pixel-pitch tablosu | Yerleşik (`include_str!`, ~10 KB) |
| Faz 4 | `rusqlite` (`bundled`) | Hızlı yerel Gaia SQLite katalog sorgusu | Opsiyonel `catalog-sqlite` feature |
| Faz 4 | `data/sky_regions.json` | Messier/Sharpless/Barnard/Samanyolu bölge tablosu | Yerleşik (`include_str!`, ~20 KB) |
| Faz 5 | `ort` (ONNX Runtime) | Opsiyonel `AI Auto Sky` & `AI Denoise` | Opsiyonel `ai-onnx` feature + harici indirilebilir `.onnx` |

---

## 10. GitHub Issue Bölünme Taslağı (Issue #2 İçin)

İsterseniz [Issue #2](https://github.com/Batu-98/astro-timelapse-stacker/issues/2) ana **Epic / Tracker** olarak kalıp aşağıdaki 5 alt issue'ya bölünebilir:

1. `[v0.3.0] Program Settings (Compute/Resource), Proxy Preview (Auto/Refresh + Rotate/Flip), Watermark & Astro Basics (Anti-Flicker, Star Mask/Reduction)`
2. `[v0.4.0] Standalone Photo Adjustments, RGB Curves, Layered Masks, Holy Grail Keyframes & Non-Destructive XML/XMP Sidecars`
3. `[v0.5.0] wgpu GPU Compute Backend, EXIF/Sensor Plate Scale Resolver & Classical PSF Star Shape Correction`
4. `[v0.6.0] Compact Gaia Catalog Loader, Plate Solving with Timelapse WCS Propagation, Star Color Calibration & Sky-Map Nebulosity/H-Alpha Boost`
5. `[v0.7.0] Optional Downloadable ONNX AI Modules (AI Auto Sky Segmentation & Star-Protected AI Denoise)`

---

## 11. Değişmez Mühendislik Kuralları

- **Sıfır Kaynak Dosya Mutasyonu:** Önizleme, yönlendirme, maske boyama, `.xml`/`.xmp` kaydı ve watermark işlemleri orijinal RAW/TIFF dosyalarını diskte asla değiştirmez.
- **Tek Çalıştırma Butonu:** Mevcut `Start Batch Stack` / `Start Meteor Scan` akışı korunur; yinelenen "Start Process" butonu eklenmez.
- **Sınırlı RAM Garantisi:** Ring buffer + LRU StageCache tavanı her fazda 24 MP çoklu-kare testleriyle doğrulanır.
- **Geriye Dönük Uyumluluk:** Eski `.toml` preset dosyaları ve mevcut tüm birim/entegrasyon testleri (`serde(default)` ile) kırılmadan çalışmaya devam eder.
- **Sıfır Uyarı Politikası:** Her faz `cargo test --release --workspace` ve `cargo build --release --workspace` üzerinde 0 hata, 0 uyarı ile kapatılır.
