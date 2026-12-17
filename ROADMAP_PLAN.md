# Astro Timelapse Stacker — Uzun Vadeli Geliştirme Planı (`v0.3.0` – `v0.7.0`)

**Kaynak:** [GitHub Issue #2 (`improvements`)](https://github.com/Batu-98/astro-timelapse-stacker/issues/2) + teknik değerlendirme + [Fable inceleme geri bildirimleri](https://github.com/Batu-98/astro-timelapse-stacker/issues/2#issuecomment-7763170553)  
**Mevcut Baz:** `v0.2.0` (Sliding-Window Ring Buffer, Pre-Demosaic Calibration, Wide-Angle Local Mesh, Freeze Ground, Direct FFmpeg Export, Photoshop-uyumlu Meteor Layered TIFF `Lr16`) + `main` üzerinde merge edilmiş **PR #1 (`gui-revision`)** modüler 6-kartlı GUI.  
**Çalışma Biçimi:** Yerel çalışma ve hızlı iterasyon için ana yol haritasıdır. Her sürüm küçük, doğrulanabilir ve geriye uyumlu adımlar halinde teslim edilir.

---

## 1. Ürün Kimliği ve Mimari İlkeler

**Astro Timelapse Stacker**'ın temel farkı:
- **Tek, hafif, kurulumsuz saf Rust ikilisi (~10 MB)** — ağır C kütüphanesi veya harici runtime gerektirmez.
- **Sınırlı RAM (Streaming Ring Buffer)** — 500–1000 karelik 24–60 MP RAW sekanslarında her kareyi en fazla 1 kez decode eder.
- **Gece Timelapse Uzmanı** — Sequator'ın astro stacking gücü + LRTimelapse'ın Holy Grail / deflicker akışı tek bir açık kaynak araçta.

### Temel Mimari Kararlar (Revize)

| Alan | Karar | Gerekçe |
| :--- | :--- | :--- |
| **Arayüz Yerleşimi** | `Program Settings` sol iş akışı kartı değil, **üst menü çubuğundan açılan Settings penceresi**; `Watermark` ise `Output & Video` kartı içinde yer alır. `GPU` seçeneği GPU backend hazır olana kadar gizlenir. | Sol menü sadece kare işleme akışına odaklanır ve sade kalır; etkisiz/boş seçenek gösterilmez. |
| **Tek Çalıştırma Butonu** | Mevcut `Start Batch Stack` / `Start Meteor Scan` korunur; yeni özellikler ayrı çalıştırma butonu eklemez, bu akışların ayarı olarak gelir. | Kullanıcı tek bir yerden çalıştırır; iş akışı sade ve öngörülebilir kalır. |
| **Önbellek vs RAM** | `StageCache` **yalnızca Proxy önizleme (`<= 1600 px`, ~6–10 MB/kare)** için kullanılır. Toplu export kesinlikle **akış (streaming)** halinde çalışır, tam çözünürlüklü ara kopyalar tutulmaz. | 24 MP 16-bit RGB tek kare ~144 MB'tır; tam çözünürlükte aşama önbelleği sınırlı RAM garantisiyle çelişir. |
| **Proxy ≡ Export Tutarlılığı** | `Feather`, `Clarity`, `Texture`, `Star Reduction`, `Denoise` gibi tüm uzamsal yarıçaplar **sabit piksel yerine görüntü boyutuna oranlı** (`r_norm` / referans genişliğe ölçekli) tanımlanır. | 1600 px proxy önizleme ile 6000 px final çıktının birebir aynı görünmesini sağlar. |
| **Yıldız Kataloğu & Plate Solving** | 6 farklı format okuyucu yerine **tek gömülü katalog bileşeni**: AstroMosaic R8'de üretilip doğrulanan **Gaia DR4 `G < 10` + Hipparcos parlak yıldız eki** (~475k yıldız, dörtlü desen indeksiyle ~12.5 MB). Çözüm, kamera modeliyle **birim ışın vektörleri** üzerinden desen eşleştirme + log-odds doğrulama; ASTAP yalnızca dar alanlar için opsiyonel yedek. | AstroMosaic R8 gerçek geniş açı verisinde 7/7 panel çözdü (ASTAP 0/7), panel başına 0.2–0.4 s, 1000 rastgele alanda sıfır yanlış eşleşme. BP−RP rengi fotometrik kalibrasyona yeter; ESA arşivi tek kaynak olduğu için lisans izi nettir. |
| **XMP Stratejisi** | Önce **yalnızca `.XMP` okuma** (`WB`, `Tint`, `Exposure`, `ToneCurve`) + kendi non-destructive `.tlstack.xml` formatımız. `.XMP` yazma ayrı/ileri aşamaya ertelenir. | Adobe'nin `crs:*2012` kaydırıcıları görüntüye uyarlanır ve `.xmp` sidecar'ı ham RAW'a aittir; stack çıktısına doğrudan yazmak uyumsuzluk üretir. |
| **Yerel Maske Sadeliği** | Her yerel maske katmanında yalnızca **4–5 temel ayar** (`Exposure`, `Contrast`, `WB/Tint`, `Saturation`) + `Feather`/`Invert`/`Opacity` bulunur. | Arayüzü ve geliştirme motorunu sade, hızlı ve tutarlı tutar. |
| **GPU & Ölçüm Odaklılık** | GPU geçişi önce gerçek 24 MP NEF profiliyle doğrulanır; GPU'ya ilk olarak tek-karelik **`develop` / önizleme** aşaması taşınır. Stacking ancak profil darboğazı gösterirse şeritli (tiled) olarak eklenir. GPU → CPU düşüşü **uyarı Toast'ı** ile bildirilir. | Darboğaz RAW decode/disk ise stack shader az kazandırır; 15 kare 24 MP f32 ~5–6 GB VRAM gerektirir. |
| **AI Modülleri** | `AI Star Shape` kapsam dışı (yalnızca klasik deterministik PSF). `AI Auto Sky` ve yıldız korumalı `AI Denoise` en son fazda **harici indirilebilir ONNX eklentisi** (`ort` feature flag'i) olarak eklenir. | Sahte yıldız uydurma riskini sıfırlar ve çekirdek ikiliyi şişirmez. |

---

## 2. Hedef Arayüz ve İşlem Hattı Mimarisi

### Arayüz Yerleşimi (`crates/tlstack-gui`)
- **Üst Menü Çubuğu (`panels/top_bar.rs`):** `File` · `View` · **`Settings`** *(Program Settings modal penceresi: Performans profili `Eco/Balanced/Max`, RAM/Thread limitleri, Proxy boyutu; Faz 5+ GPU seçimi; Faz 7+ AI modelleri)* · `Help`
- **Önizleme Üst Çubuğu (`panels/viewport_toolbar.rs`):** `Auto` (debounced proxy toggle) · `Refresh` (tam çözünürlük anlık yenileme) · `90° CCW` · `90° CW` · `Flip H` · `Flip V`
- **Sol Panel Accordion Kartları (`panels/sidebar/model.rs`):**
  1. `Sequence & Calibration` *(mevcut)*
  2. `Sliding Window` *(mevcut)*
  3. `Star Alignment & Stacking` *(mevcut)*
  4. **`Astro Settings`** *(yeni — her seçenek bağımsız ON/OFF anahtarlı)*
  5. `Freeze Ground & Sky Mask` *(mevcut)*
  6. **`Photo Adjustments & Masks`** *(yeni — Faz 3 & Faz 4)*
  7. `Output & Video` *(mevcut + Meteor Layered TIFF + **Watermark** bloğu)*
  8. `Batch Queue` *(mevcut)*
- **Tek Ana Çalıştırma Butonu:** Mevcut `Start Batch Stack` / `Start Meteor Scan` korunur; ikinci bir "Start Process" butonu eklenmez.

### Proxy Önbellekli Önizleme vs Streaming Export Mimarisi

```mermaid
flowchart LR
    subgraph Streaming["Batch Export (Tam Cozunurluk · Sifir Ara Kopya)"]
        E0["RAW/TIFF Decode + Calibration"] --> E1["Ring Buffer: Star Detect / Align / Stack (veya Yildizsiz Passthrough)"]
        E1 --> E2["Astro Stage (Anti-Flicker, Star Tools, Color)"]
        E2 --> E3["Develop Stage (Tone, Curves, Masks, Keyframes)"]
        E3 --> E4["Orientation (Rotate/Flip) + Output Gamma + Watermark"]
        E4 --> E5["TIFF / PNG / JPEG / FFmpeg / Meteor Layered TIFF"]
    end

    subgraph Proxy["Interaktif Onizleme (<= 1600px · LRU StageCache)"]
        P1["Proxy Frame / Stacked Proxy"] --> C1[("Proxy StageCache (Param Hash)")]
        C1 --> P2["Astro -> Develop -> Orientation -> Watermark"]
    end
```

---

## 3. Faz 0 — Baz Doğrulama ve PR #1 İnceleme Kapanışı

**Amaç:** `main` üzerindeki PR #1 (`gui-revision`) + `v0.2.0` birleşiminin eksiksizliğini ve önceki PR review bulgularını doğrudan kod üzerinde doğrulamak.

### Kontrol Listesi
1. `v0.2.0` **Meteor Layered TIFF** kontrollerinin yeni modüler `crates/tlstack-gui/src/panels/sidebar/output.rs`, `state/mod.rs`, `actions.rs`, `worker.rs` dosyalarında eksiksiz çalıştığını doğrula.
2. PR #1 review maddelerini güncel `main` kodu üzerinde tek tek kontrol et ve açık kalanları kapat:
   - Toast taşması / yineleme birleştirme ve çalışma sonuçlarının temizlenmesi
   - Scrubber knob ve dışlanan kare işaretçilerinin merkez hizalaması
   - `Rescan` işleminin mevcut `SkyMask`'i yanlışlıkla sıfırlamaması
   - Batch çalışırken drag-and-drop koruması
   - Yeniden başlatma sonrası preset *modified* göstergesi
   - Ölü `preview_stats` dalının temizlenmesi ve `frames.rs` filtre temizleme (`×`) butonu
3. Kalite kapısını kur: `rustup component add clippy` ve tüm workspace üzerinde `cargo clippy --workspace --all-targets -- -D warnings` + `cargo test --release --workspace` yeşil.

---

## 4. Faz 1 (`v0.3.0`) — Aşamalı Hat, Proxy Önizleme, Yönlendirme, Watermark ve Kaynak Kontrolü

**Odak:** Temiz işlem hattı omurgası, hızlı etkileşimli önizleme ve bitmiş video/görsel teslimatı.

### Kapsam
1. **`Settings` Penceresi & Kaynak Kontrolü (`crates/tlstack-core/src/compute.rs`, `crates/tlstack-gui/src/panels/settings_window.rs`):**
   - `PerformanceProfile`: `Eco` (%40 çekirdek), `Balanced` (%75 çekirdek), `Max` (%100 çekirdek) + isteğe bağlı manuel thread sayısı ve proxy cache bellek bütçesi (`cache_budget_mb`).
   - `rayon::ThreadPoolBuilder` ile sınırlı worker havuzu (UI thread'i donmaz).
   - `ComputeMode` soyutlaması arka planda hazır (`Cpu` / `Gpu` / `AutoFastest`), fakat UI'da `GPU` seçeneği gerçek GPU backend gelene kadar **gizli** tutulur.
2. **Proxy StageCache & `Auto` / `Refresh` (`crates/tlstack-core/src/cache.rs`, `panels/viewport_toolbar.rs`):**
   - **Yalnızca Proxy (`<= 1600 px`)** üzerinde parametre-hash anahtarlı LRU `StageCache` (ör. Watermark veya Rotate değişince stack/astro aşamaları tekrar hesaplanmaz).
   - `Auto` toggle (~180 ms debounced proxy güncelleme) + `Refresh` butonu (aktif tüm ayarlarla tam çözünürlük anlık yenileme).
   - Tüm uzamsal yarıçaplar için ortak normalize yardımcı (`ScaledRadius`: görüntü genişliğine/kısa kenara oranlı hesap) — proxy ve export görsel olarak tutarlı kalır.
3. **Önizleme & Export Yönlendirme (`crates/tlstack-core/src/transform.rs`):**
   - 4 buton: `Rotate 90° CW`, `Rotate 90° CCW`, `Flip Horizontal`, `Flip Vertical`.
   - Diskteki orijinal RAW/TIFF dosyasına **asla** dokunmaz; önizleme, maske koordinat eşlemesi ve export aşamasına entegre çalışır.
4. **Watermark (`crates/tlstack-core/src/watermark.rs`, `panels/sidebar/output.rs` içine entegre):**
   - ON/OFF toggle, görsel seçici (`.png`, `.jpg`, `.webp`), `Scale (%)`, `Anchor` (9 konum) + `Offset X/Y (%)`, `Opacity`.
   - **Net Renk Uzayı:** Çıktı gamma/sRGB uzayında (export'un son adımı, `OutputGamma` sonrası) straight-alpha bileşimi — PNG watermark renkleri ve opaklığı bozulmaz.
   - **Preset Saklama:** `<exe_dir>` yerine doğrudan **kullanıcı config klasörü** (`%APPDATA%\AstroTimelapseStacker\watermarks\` / XDG config) altında `.toml` + görsel yolu/kopyası saklama ve açılır menüden seçme.
   - CLI bayrakları: `--watermark <IMG>`, `--watermark-preset <NAME>`, `--watermark-scale`, `--watermark-opacity`.

### Kabul Kriterleri
- Proxy cache hit testi (Watermark / Orientation değişiminde upstream yeniden çalışmaz).
- 4× `Rotate 90° CW` ve 2× `Flip H/V` bit-düzeyinde orijinale döner; kaynak dosya `mtime`/hash değişmez.
- Proxy (1200 px) ve Export (6000 px) üzerinde aynı Watermark boyutu ve boyuta oranlı yarıçap görsel olarak örtüşür.
- `cargo clippy --workspace --all-targets -- -D warnings` ve `cargo test --release --workspace` → 0 uyarı.

---

## 5. Faz 2 (`v0.3.5`) — EXIF, Yıldızsız Kare Geçişi, Anti-Flicker ve İlk Astro Paketi

**Odak:** Gece timelapse'in en kritik astro ve zamansal sorunlarını çözmek (Holy Grail ön hazırlığı dahil).

### Kapsam
1. **EXIF Okuyucu & Sensör Tablosu (`crates/tlstack-core/src/exif.rs`, `data/camera_sensors.json`):**
   - RAW dosyalarında `rawler` metadata + TIFF/JPEG için saf Rust `kamadak-exif` ile `FocalLength`, `Make`, `Model`, `ExposureTime`, `ISOSpeedRatings`, `FNumber` okunur.
   - Gömülü `camera_sensors.json` (~10 KB) ile sensör `pixel_pitch_um` → plate scale (`arcsec/px`) ve FOV hesabı + eksik/manuel lensler için **Manuel Override** alanları.
   - Kare başına rölatif pozlama (`EV_meta`) hesabı — Faz 3 Holy Grail için doğrudan veri sağlar.
2. **Yıldızsız / Gündüz Kareler İçin Stack'siz Passthrough (`pipeline.rs`):**
   - Gün batımı / gün doğumu veya yoğun bulutlu karelerde tespit edilen yıldız sayısı veya hizalama inlier sayısı eşik altındaysa kareyi hata/bozuk çıktı olarak bırakmak yerine, yapılandırılabilir **Graceful Passthrough** (referans kareyi temizce geçir veya yalnızca zemin/unaligned yumuşak karışım) yolu eklenir.
3. **Anti-Flicker (`ON/OFF` + `Strength 0.0..1.0` — `crates/tlstack-core/src/flicker.rs`):**
   - **Doğru Çok-Kare Mimarisi:** Tek geçişte gelecek kare bilinemeyeceği için iki moddan biri (varsayılan: `R` kare gecikmeli skaler/küçük-önizleme istatistik penceresi veya hızlı 1. geçiş luma ölçümü) kullanılır; bellek 24 MP tam kare biriktirmez.
   - **Rampa Koruması:** Stack edilmiş çıktı karesi üzerinde çalışır; gün batımı/ay doğumu genel parlaklık rampasını Savitzky-Golay / düşük-geçişli eğri ile korur, yalnızca **yüksek frekanslı kare-kare titremeyi (flicker)** ve EXIF kaynaklı ani basamakları yumuşatır.
4. **`Astro Settings` Kartı (Konum 4 — Her Seçenek Bağımsız ON/OFF, `crates/tlstack-core/src/astro.rs`):**
   - **Star Masking & Star Saturation (`ON/OFF` + `Saturation` + oranlı `Feather`):** `detect_stars` üzerinden yumuşak yıldız maskesi + arka planı bozmadan yıldız renk doygunluğu.
   - **Star Reduction (`ON/OFF` + `Strength`, oranlı yarıçap):** Çekirdek merkezini koruyarak yalnızca dış yıldız halelerini yumuşakça daraltır (kara halka olmadan).
   - **Katalogsuz Yıldız Renk Kalibrasyonu (`ON/OFF`):** Plate solving beklemeden yıldız topluluğu beyaz noktası / Planckian locus fiti ile atmosferik ve ışık kirliliği kaynaklı genel renk kaymasını dengeler.
   - **Klasik Chroma Denoise (`ON/OFF` + `Strength`, oranlı yarıçap):** Yıldız maskesi korumalı renk kanalı (chroma) gürültü temizliği.

### Kabul Kriterleri
- Yapay ±%15 flicker + doğrusal gün batımı rampası testi → yüksek frekanslı titreşim `> 70%` azalırken genel gün batımı eğimi korunmalı.
- Gündüz (0 yıldızlı) + gece (yıldızlı) karışık sentetik sekans testi → gündüz kareleri passthrough ile hatasız geçmeli, gece kareleri normal stacklenmeli.
- Gerçek `tests/TL01` Nikon D5300 `.NEF` dosyalarında EXIF (`Make`, `Model`, `FocalLength`, `ISO`, `ExposureTime`) doğru okunmalı.
- Star Reduction sonrası FWHM düşerken çekirdek korunmalı ve karanlık halka (undershoot) oluşmamalı.

---

## 6. Faz 3 (`v0.4.0`) — Standalone Develop Motoru, RGB Curves, Holy Grail Keyframes, `.xml` ve `.XMP` Okuma

**Odak:** Harici düzenleyici gerektirmeden ton/renk geliştirme, EXIF destekli Holy Grail geçişi ve non-destructive sidecar okuma/kaydetme.

### Kapsam
1. **Standalone Global Geliştirme Motoru (`crates/tlstack-core/src/develop.rs`):**
   - Master **ON/OFF** + tek tık Reset.
   - `White Balance` (Temp), `Tint`, `Exposure`, `Contrast`, `Highlights`, `Shadows`, `Whites`, `Blacks`, `Texture` (boyuta oranlı), `Clarity` (boyuta oranlı), `Deblur` (hafif kenar-koruyucu unsharp), `Vibrance`, `Saturation`.
   - **RGB / Kanal Tone Curve (`ui/curve_editor.rs`):** Monotone cubic Hermite spline + 16-bit 65536-girişli LUT (anlık uygulama).
2. **Holy Grail Keyframe + EXIF Sıçrama Dengeleme (`crates/tlstack-core/src/keyframes.rs`):**
   - Faz 2'deki EXIF (`ISO`, `ExposureTime`, `FNumber`) sıçramalarını otomatik tespit edip basamakları telafi eden temel eğri + kullanıcının seçtiği keyframe'lerde (Exposure/WB/Tint/Curve) pürüzsüz kübik interpolasyon.
   - Scrubber üzerinde keyframe işaretçileri.
3. **Non-Destructive `.tlstack.xml` & Yalnızca `.XMP` Okuma (`crates/tlstack-core/src/sidecar.rs`, `quick-xml`):**
   - **`.tlstack.xml` (Okuma + Yazma):** Tüm global ayarları, Curve noktalarını ve keyframe'leri orijinal fotoğrafın yanına (veya proje klasörüne) ham dosyaya hiç dokunmadan kaydeder; klasör ilk yüklendiğinde eşleşen `.tlstack.xml` otomatik okunup önizlemeye uygulanır.
   - **`.XMP` (Yalnızca Okuma — Güvenli İçe Aktarma):** Lightroom / ACR `.xmp` sidecar'larından temel taşınabilir değerleri (`crs:Temperature`, `crs:Tint`, `crs:Exposure2012`, `crs:ToneCurvePV2012*`) okur ve keyframe/önizlemeye aktarır. *(Kaynak RAW'a ait `.xmp` dosyasının üzerine yazmaz.)*

### Kabul Kriterleri
- `.tlstack.xml` tam round-trip testi + başlangıçta otomatik yükleme testi.
- Gerçek örnek Lightroom `.xmp` dosyasından WB/Exposure/Curve okuma testi + kaynak dosya salt-okunur doğrulaması.
- EXIF'te 1 EV ISO sıçraması olan sentetik Holy Grail sekansında kareler arası parlaklık basamağının kaybolması.
- Proxy (1600 px) üzerinde Curve + slider sürükleme `< 40 ms`.

---

## 7. Faz 4 (`v0.4.5`) — Sade Katmanlı Maskeler & Klasik PSF Star Shape Correction

**Odak:** Arayüzü şişirmeden yüksek etkili bölgesel maskeleme ve klasik yıldız şekli düzeltmesi.

### Kapsam
1. **Sade Katmanlı Maskeleme (`crates/tlstack-core/src/masks.rs`):**
   - Master **ON/OFF** + katman listesi (Ekle, Sırala, Çoğalt, Sil, Yeniden Adlandır, `Invert`, `ON/OFF`, `Opacity`, boyuta oranlı `Feather`).
   - **Katman Başına 4–5 Temel Yerel Ayar:** `Exposure`, `Contrast`, `WB / Tint`, `Saturation` *(Tablo B ile tam tutarlı — katman başına 14 slider/Curve karmaşası yok)*.
   - **4 Maske Türü:**
     1. `Radial Gradient` (tuval üzerinde sürüklenebilir merkez/yarıçap/açı tutamaçları, oranlı feather, invert)
     2. `Brush Mask` (boyuta oranlı fırça, akış, silgi, Undo/Redo, sıkıştırılmış RLE/PNG saklama)
     3. `Auto Sky Mask` (mevcut horizon/sky mask + oranlı feather/invert)
     4. `Foreground Mask` (ters sky mask + bağımsız oranlı feather/invert)
   - Tüm maskeler `.tlstack.xml` içine kaydedilir.
2. **Klasik Star Shape Correction (`crates/tlstack-core/src/star_shape.rs`):**
   - `Astro Settings` içinde `Star Reduction`'ın hemen üstünde **ON/OFF** + `Strength` + `Elongation Threshold`.
   - Tespit edilen yıldız yamalarında 2. moment eliptikliği ölçülüp yalnızca eşik üstü uzamış/komalı yıldızlarda yönlü PSF simetrizasyonu uygulanır; sahte yıldız üretmez ve yıldız maskesi dışına taşmaz.

### Kabul Kriterleri
- Proxy vs Export maske karşılaştırması: oranlı feather sayesinde 1600 px ve 6000 px çıktılarda yumuşaklık görsel olarak tutarlı.
- Sentetik eliptik/koma yıldız testinde ortalama eliptiklik belirgin düşer, yeni sahte nokta oluşmaz.

---

## 8. Faz 5 (`v0.5.0`) — Ölçüm Odaklı `wgpu` GPU Hızlandırma

**Odak:** Tahmine değil gerçek 24 MP profil ölçümüne dayalı, şeritli (düşük VRAM) ve güvenli fallback'li `wgpu` GPU hızlandırma.

### Adım 0 — Gerçek 24 MP Nikon D5300 `.NEF` Profil Bulguları (`tests/TL01`, 20 kare, `window=5`, 16 çıktı, `--profile max`)
| Aşama | Süre (16 çıktı) | Kare Başına | Pay (Astro açık · 46.0 s) | Pay (Astro kapalı · 26.0 s) | GPU Kararı |
| :--- | :---: | :---: | :---: | :---: | :--- |
| `astro` *(5 araç açık)* | 20.51 s | 1282 ms | %44.6 | — | Yıldız yamaları CPU'da; `chroma_denoise` ve CPU paralelleştirme ayrı değerlendirilir |
| `stack` *(N=5 bicubic + LocalMesh + Kappa-Sigma)* | 9.60 – 9.87 s | ~610 ms | %20.9 | **%38.0** | **GPU Şeritli (`warp_and_stack.wgsl`)** — en büyük saf paralel darboğaz |
| `decode+cal` *(RAW)* | 5.38 – 6.33 s | ~290 ms / girdi | %12.5 | %20.7 | CPU'da kalır (sıralı bitstream) |
| `develop` *(Texture+Clarity+Deblur + LUT + Vibrance)* | 4.46 – 4.56 s | ~282 ms | %9.6 | **%17.5** | **GPU Birleşik (`develop_and_mask.wgsl`)** |
| `align` *(RANSAC + LocalMesh)* | 1.83 – 1.88 s | ~115 ms | %4.0 | %7.2 | CPU'da kalır |
| `masks` *(2 katman: Radial + Sky)* | 1.00 s | ~62 ms | %2.1 | **%3.8** | **`develop` ile tek GPU geçişinde birleşir** (ekstra PCIe = 0 ms) |
| `stars` + `write` + `demosaic` | 2.37 s | ~148 ms | %5.0 | %9.1 | CPU'da zaten hızlı |

### Mimari Kararlar & Kapsam (`crates/tlstack-core/src/gpu.rs`, opsiyonel `gpu` feature)
1. **Headless `wgpu` Compute (`gpu` feature, varsayılan açık; `--no-default-features` ile hafif CPU derlemesi korunur):**
   - GUI `eframe`/`glow` render hattına dokunmadan bağımsız headless `wgpu` cihazı (`adapter.limits()` talep edilerek 128 MB varsayılan storage buffer sınırı aşılır).
   - **Packed `u16` (`array<u32>`) düzeni:** `LinearImage.data` (`&[u16]`) sıfır kopyayla 2 piksel = 3 `u32` (144 MB @ 24 MP; 384 MB RGBA f32 dönüşümü yok) olarak transfer edilir; her WGSL thread'i 1 piksel çifti yazar (sıfır race condition).
   - **`AutoFastest` çözünürlük eşiği (`> 2 MP`):** İnteraktif Proxy (`<= 1600 px`, CPU'da 10–17 ms) CPU'da kalarak PCIe gecikmesinden kaçınır; tam çözünürlüklü `Refresh` ve `Batch Export` GPU'yu kullanır.
   - `Settings` penceresinde `Compute Mode` (`CPU` / `GPU` / `Auto (Fastest)`) + tespit edilen GPU adı/backend bilgisi görünür hale gelir; CLI'ya `--compute <cpu|gpu|auto>` eklenir.
2. **Birleşik Şeritli `Develop + Masks` Shader'ı (`develop_and_mask.wgsl` + `box_blur.wgsl`):**
   - `STRIP_H = 512` satır (+ blur için `3 × radius` satır halo); `DetailBase` bulanık düzlemleri VRAM'de kalır, `develop` ve tüm aktif `masks` katmanları **tek GPU upload/readback** ile işlenir.
3. **Şeritli `Warp + Stack` Shader'ı (`warp_and_stack.wgsl`):**
   - `STRIP_H = 128` satır; her girdi karesinin yalnızca şeride gerekli kaynak satır aralığı (+ 4 px Catmull-Rom marjı) yüklenir (`< 250 MB` VRAM). `Mean`, `Median`, `KappaSigma`, `LocalMesh`, `SkyMask`, `GroundMode`, `normalize_sky_brightness` ve `N=2` streak guard desteklenir.
4. **Görünür Fallback:** GPU adaptörü bulunamazsa veya VRAM/shader hatası oluşursa sistem güvenli biçimde CPU'ya geçer ve kullanıcıya **uyarı Toast'ı** (`"GPU unavailable — running on CPU"`) gösterir.

### Kabul Kriterleri
- Develop + Masks CPU vs GPU farkı `<= 2 / 65535` (Point+Colour+Masks ve DetailBase alt aşamalarında `%100`; tüm aşamalar birlikte `>= %99.8` `<= 2/65535`, `RMSE = 3e-6`).
- Stack (Kappa-Sigma/Median/Mean) CPU vs GPU farkı: eşik sınırındaki 1 ULP yuvarlamaları gözetilerek **piksellerin `%99.9`'unda `<= 2 / 65535` ve toplam RMSE `< 1e-4`**.
- Zorla tetiklenen GPU hatasında CPU fallback + Toast bildirimi otomatik test edilir (`tlstack-core` birim + entegrasyon ve `tlstack-gui` Toast testleri).
- Gerçek 24 MP Nikon D5300 `.NEF` (`tests/TL01`, 20 kare, `window=5`, 16 çıktı, `--horizon 0.8`, `--profile max`, Develop + 2 Maske katmanı, **NVIDIA GeForce RTX 4070 / Vulkan**) CPU vs GPU karşılaştırması:

| Aşama (16 × 24 MP `.NEF`) | CPU (`--compute cpu`) | GPU (`--compute gpu`, RTX 4070) | Hızlanma |
| :--- | :---: | :---: | :---: |
| `stack` *(Kappa-Sigma + LocalMesh + SkyMask)* | 34.95 s | **16.36 s** | **2.14×** (-%53.2) |
| `develop + masks` *(Birleşik GPU geçişi)* | 14.43 s *(11.06 + 3.37)* | **5.79 s** *(5.72 + 0.07)* | **2.49×** (-%59.9) |
| **GPU hızlandırılan toplam (`stack+dev+masks`)** | **49.38 s** | **22.15 s** | **2.23×** (-%55.1) |
| **Uçtan uca toplam (RAW decode + write dahil)** | **82.49 s** *(0.19 fps)* | **57.75 s** *(0.28 fps)* | **1.43×** (-%30.0) |
| **Peak RAM** | 1402 MB | 1692 MB | Sınırlı VRAM/RAM |

---

## 9. Faz 6 (`v0.6.0`) — Gömülü Gaia Kataloğu, Işın Tabanlı Plate Solving ve Fotometrik Yıldız Rengi

**Odak:** AstroMosaic R8'de (`C:\Software\AstroMosaic_v1`, ADR-0043, `docs/superpowers/specs/2026-12-12-r8-wide-field-catalog-design.md`) gerçek veriyle doğrulanan geniş açı çözücüyü Rust'a taşıyıp tek referans karede çözüm + homografi ile WCS yayılımı ve fotometrik yıldız rengi sağlamak.

### Neden Hipparcos/Tycho-2 + TAN quad-hash yerine R8 yaklaşımı (karşılaştırma özeti, 2026-12-16)
| Konu | Eski Faz 6 planı | AstroMosaic R8 (v0.3.0'da yayınlandı) |
| :--- | :--- | :--- |
| Katalog | Hipparcos/Tycho-2 `mag <= 9`, ~100k, ~2–4 MB | Gaia DR4 `G < 10` + 51 Hipparcos yıldızı, 474,790 yıldız, 12.5 MB (86k desen dahil), manifest + SHA-256, tekrar üretilebilir builder |
| Renk | `B-V` | Gaia `BP−RP` (0.05 mag adım; eksik değer işaretli) |
| Yöntem | Görüntü düzleminde TAN/TAN-SIP, EXIF ölçeği ±%15, quad-hash | Kamera ışınları ("lost-in-space"), ölçekten bağımsız desen kodu, Kabsch dönüşü, log-odds `>= ln(1e9)` doğrulama |
| Odak toleransı | ±%15 | Pratikte ±%5 (yalnız-dönüş doğrulaması; R8 Q-071 madde 4) |
| Doğrulama | Yalnızca sentetik | Gerçek veri 5/5, 23/23, 7/7 panel; P95 1.35–1.57 px; 1000 rastgele alanda 0 kabul |

Timelapse lens aralığında (14–50 mm; en dar durum D5300 + 50 mm ≈ 26° uzun kenar) her kare R8'in `>= 8°` kapsamına girer; ASTAP köprüsü bu yüzden yedek önceliğe iner.

### Kapsam
1. **Gömülü Katalog Bileşeni (`crates/tlstack-core/src/catalog.rs`):**
   - AstroMosaic'in `tools/build_star_catalog.py` builder'ının ürettiği bileşen (`stars` yıldız başına 20 bayt: birim vektör, G, BP−RP, özdevinim, kaynak bayrağı; 1° hücreli koni sorgusu; A-B yay bantlarına ayrılmış dörtlü desen tabloları; `manifest.json`, `LICENSE-DATA.txt`).
   - Rust tarafı: `.npy` okuyucusu veya builder'a tek `.bin` çıktısı ekleyip memory-map ile salt-okunur erişim; manifest hash doğrulaması, bozuk/eksik bileşende temiz uyarı ve astro araçlarının katalogsuz moda dönmesi.
   - Konum sırası: yapılandırılmış yol → ortam değişkeni → çalıştırılabilir dosyanın yanındaki `catalog/` → kullanıcı veri klasörü. `Astro Settings` katalog sürümünü, konumunu ve doğrulama durumunu gösterir (R8'de hâlâ açık olan Q-071 madde 2'yi burada baştan çöz).
   - **Lisans:** Gaia verisi CC BY-NC 3.0 IGO ("ESA, Gaia DPAC"; 2026-12-17'de ESA sayfalarından teyit edildi — mali kazanç sağlayan her kullanım için önceden ESA izni gerekir, bkz. `docs/hardening-plan.md` §2). Kod MIT kalır; katalog kendi lisans metniyle ayrı veri bileşeni olarak dağıtılır, `THIRD_PARTY_NOTICES` ve sürüm notları bunu belirtir (AstroMosaic Q-070 kararıyla aynı model).
2. **Işın Tabanlı Plate Solving (`crates/tlstack-core/src/platesolve.rs`):**
   - Faz 2 `resolve_optics` (EXIF odak + sensör piksel boyutu) ile tespit edilen yıldızlar kamera çerçevesinde birim ışınlara çevrilir (başlangıçta `k1 = k2 = 0`).
   - Desen yıldızları SkyMask içinden, ana noktaya göre yarım köşegenin `%60`'ı içinden ve zemin sınırına ~5°'den uzak bölgeden seçilir (kırılma ve bilinmeyen distorsiyon).
   - Desen kodu eşleştirme → aday dönüş (Kabsch, ayna desenler reddedilir) → tüm alanda katalog projeksiyonu ile doğrulama; log-odds `>= ln(1e9)` (dörtlü desen yıldızları kanıt sayılmaz). Kabulden sonra eşleşen yıldızlarla dönüş + odak (40+ eşleşmede `k1`) yeniden fit edilir.
   - Odak toleransı ±%5; EXIF odağı daha fazla sapabilen zoom lensler için **odak taraması** (R8'de açık kalan Q-071 madde 4).
   - Kör arama bütçesi kare başına en fazla 10 s; çözülemezse sonraki uygun referans kare denenir.
   - Opsiyonel **ASTAP CLI köprüsü** yalnızca `< 8°` alanlar veya kullanıcı tercihi için yedek.
   - **Kod taşıma notu:** AstroMosaic GPL-3.0-only, bu proje MIT. Kendi yazdığımız kod yeniden lisanslanabilir; SetiAstro (GPL-3) kaynaklı doğrudan kopya parça varsa MIT tarafına alınmaz — taşımadan önce dosya dosya kontrol edilir. tetra3 (Apache-2.0) yöntemi bildirimiyle kullanılabilir.
3. **WCS Yayılımı ve Timelapse'e Özgü Avantajlar:**
   - Referans karede çözülen poz, mevcut yıldız homografisi (+ `16×12 LocalMesh`) ile kalan karelere anında yayılır; çözülemeyen karelerde temiz fallback.
   - EXIF `DateTimeOriginal` her karede mevcut: özdevinim çekim epoğuna taşınır, Ay ve parlak gezegenler (Venüs, Mars, Jüpiter, Satürn) refit öncesinde ayıklanır (R8'de açık kalan Q-071 madde 3).
4. **Fotometrik Star Color Calibration (`ON/OFF`):**
   - Faz 2'deki katalogsuz Planckian modun üzerine, WCS çözüldüğünde eşleşen yıldızların Gaia `BP−RP` rengi (sıcaklığa çevrilerek) ile RANSAC/medyan fotometrik renk kalibrasyonu ekler; rengi eksik yıldızlar atlanır.

### Kabul Kriterleri
- **Gerçek veri:** `tests/TL01` (24 MP D5300 `.NEF`) ve en az bir 14–24 mm geniş açı dizisinde referans kare kör çözülmeli; katalog eşleşme P95 `< 2 px`; kare başına kör çözüm medyanı `< 3 s`, en fazla 10 s.
- **Yanlış eşleşme yok:** 1000 rastgele/karıştırılmış yıldız alanında hiçbir aday kabul edilmemeli.
- **Sentetik:** Bilinen RA/Dec + geniş açı radial distorsiyonlu 10 karelik sahnede plate solve + homografi WCS yayılımı `< 1.0 px` RMS; ±%5 odak hatasında çözüm, odak taramasıyla daha büyük hatada çözüm.
- **Katalog:** Manifest hash'leri doğrulanır; bozuk dosya reddedilir; katalog yokken pipeline katalogsuz modda çalışmaya devam eder.
- **Renk:** Yapay renk kaymalı yıldızlar katalog `BP−RP` sıcaklığına yakınsamalı.
- **Kayıtlar:** Sürüm paketinde katalog lisans metni ve "ESA, Gaia DPAC" kredisi yer almalı.

---

## 10. Faz 7 (`v0.7.0`) — Opsiyonel İndirilebilir ONNX AI Modülleri

**Odak:** Ana binary'yi şişirmeden, yalnızca yüksek değerli iki modül için isteğe bağlı ONNX Runtime (`ort` feature).

### Kapsam (`Settings -> AI Models`)
- Modeller binary'ye gömülmez; kullanıcı config klasörü altında (`models/`) SHA-256 doğrulamalı harici `.onnx` dosyaları olarak yönetilir. Model yoksa klasik deterministik algoritmaya otomatik düşülür (Toast ile bilgilendirme).
1. **AI Auto Sky & Foreground Segmentation (`ON/OFF`):** Karmaşık ağaç/şehir/dağ ufuklarında otomatik maske + ardışık karelerde zamansal maske yumuşatma (statik tripod kilidi opsiyonlu).
2. **AI Denoise (`ON/OFF` + `Strength`):** Yalnızca yıldız maskesi korumasıyla (yıldız çekirdeklerine dokunmadan arka planı temizleyen) astro-testli model.

---

## 11. Harici Kütüphane ve Veri Dosyası Matrisi

| Faz | Crate / Veri | Amaç | Not |
| :---: | :--- | :--- | :--- |
| Faz 1 | `image` (`webp` feature) | `.PNG`/`.JPG`/`.WEBP` watermark okuma | Workspace'te mevcut |
| Faz 1 | `directories` (veya `eframe` storage dizini) | Kullanıcı config klasörü (watermark/model/ayarlar) | `<exe_dir>` yazma izni sorununu çözer |
| Faz 2 | `kamadak-exif` | TIFF/JPEG EXIF okuma (RAW'da `rawler`) | Hafif, saf Rust |
| Faz 2 | `data/camera_sensors.json` | Sensör `pixel_pitch_um` tablosu | Gömülü (~10 KB) |
| Faz 3 | `quick-xml` | `.tlstack.xml` okuma/yazma + `.XMP` okuma | Hafif, saf Rust |
| Faz 5 | `wgpu` + `pollster` + `bytemuck` | Compute shaders (Vulkan/DX12/Metal) | Opsiyonel `gpu` feature |
| Faz 6 | `catalog/` (Gaia DR4 `G < 10` + Hipparcos eki; AstroMosaic R8 builder'ı) | Gömülü geniş açı yıldız kataloğu + dörtlü desen indeksi | ~12.5 MB ayrı lisanslı veri bileşeni (CC BY-NC 3.0 IGO), manifest + SHA-256 |
| Faz 7 | `ort` (ONNX Runtime) | Opsiyonel `AI Auto Sky` & `AI Denoise` | Opsiyonel `ai-onnx` feature + harici `.onnx` |

---

## 12. Açık Konular (İleride Netleştirilecek)

1. **Sky-Map-Aware Nebulosity, Dust & H-Alpha Boost:**
   - *Tartışma noktası:* Filtresiz standart DSLR/aynasız kameralarda H-alpha (656 nm) sinyali IR-cut filtresiyle büyük ölçüde kesilir; bu durumda gökyüzü koordinatına bakarak kırmızı kanalı yükseltmek **"sahte veri üretmeme"** ilkesiyle çelişebilir.
   - *Seçenekler:*
     - (A) Plandan tamamen çıkarıp yalnızca gerçek görüntü verisinden çalışan klasik kontrast/bulutsu araçları sunmak,
     - (B) Faz 6 sonrasında yalnızca astro-modlu / H-alpha duyarlı kameralar için **varsayılan kapalı ve açıkça etiketli ("Astro-Modded Cameras")** opsiyonel mod olarak (yerleşik hafif Messier/Sharpless/Barnard bölge kataloğuyla) eklemek.
2. **Adobe `.XMP` Yazma Desteği:**
   - Faz 3'te yalnızca güvenli `.XMP` **okuma** uygulanacak. Stack çıktısına ait ayarları Adobe `.XMP` olarak dışa aktarma ihtiyacı (ör. ayrı bir export klasörüne yeni `.xmp` üretme, asla kaynak RAW `.xmp`'sinin üzerine yazmama şartıyla) kullanıcı talebine göre Faz 4+ sonrası tekrar değerlendirilecek.
3. **Faz 5 GPU Backend — PR #12 Code Review Maddeleri (Tümü Kapatıldı):**
   - GPU hatasında CPU fallback'in bozuk veri üzerinde çalışmaması (`img.data` yalnızca error scope temiz dönünce güncelleniyor).
   - Stack şeritlerinde LocalMesh tepe noktası örnek sütunlar arasına düşünce kaynak satır sınırının eksik hesaplanmaması (homografi köşeleri + mesh düğümlerinin `dy` aralığı; `gpu_stack_mesh_peak_between_sample_columns_matches_cpu_across_strips` testi).
   - **#1 Stack şerit tampon limiti (`gpu.rs`):** `packed_u16_total * 2` ve çıktı şeridi `max_storage_buffer_binding_size` / `max_buffer_size` sınırına göre dinamik yarılanır (`strip_h >= 1`), yine sığmıyorsa temiz CPU fallback döner.
   - **#2 Settings ilk açılışında UI donması (`gpu.rs`, `settings_window.rs`, `worker.rs`):** `gpu_device_info()` artık shader derlemeden yalnızca `adapter.get_info()` sorgular ve GUI `Program Settings` açılışında arka plan iş parçacığında `"Detecting GPU…"` ile asenkron çalışır.
   - **#3 Proxy `DetailBase` önbelleği (`actions.rs`):** İnteraktif proxy önizlemeleri (`<= 1600 px`) `ComputeMode::Gpu` modunda da önbellekli CPU `DetailBase` yolunda kalır; tam çözünürlüklü `Refresh` ve `Batch Export` GPU'yu kullanır.
   - **#4 Kısmi fallback raporu (`pipeline.rs`):** `RunReport.compute_backend_used` artık çalışma ortasında CPU'ya düşen aşama sayısını (`"GPU (...) (N stage(s) fell back to CPU)"`) açıkça raporlar.
   - **#5 `AutoFastest` migrasyonu (`state/mod.rs`, `app.rs`, `actions.rs`):** `PersistedGuiState.settings_version` (`0 -> 1`) ile v0.5.0 öncesi kayıtlı gizli `Cpu` değeri bir defaya mahsus `AutoFastest`'e yükseltilir; `v1` sonrası kullanıcının açık `Cpu` tercihi korunur (otomatik testli).
   - **#6 `FORCE_GPU_FAILURE` paralel test yarışı (`gpu.rs`, `integration_tests.rs`, `actions.rs`):** Paylaşımlı `lock_gpu_test()` ve panic-safe `with_forced_gpu_failure_for_test(...)` ile tüm GPU testleri süreç genelinde senkronize edilir.

---

## 13. GitHub Issue Bölünme Taslağı

[Issue #2](https://github.com/Batu-98/astro-timelapse-stacker/issues/2) ana **Epic / Tracker** olarak kalıp şu alt issue'lara bölünebilir:

1. `[v0.3.0] Settings window (resource/thread limits), Proxy StageCache (Auto/Refresh + proportional radii), Rotate/Flip & Output Watermark`
2. `[v0.3.5] EXIF/Sensor resolver, Starless/Daytime Passthrough, Ramp-Preserving Anti-Flicker & Astro Basics (Star Mask/Saturation/Reduction, Catalogless Color, Chroma Denoise)`
3. `[v0.4.0] Standalone Develop Engine, RGB Curves, EXIF-Aware Holy Grail Keyframes, .tlstack.xml & Read-Only .XMP Import`
4. `[v0.4.5] Streamlined Layered Masks (4–5 local controls, Radial/Brush/Sky/Foreground) & Classical PSF Star Shape Correction`
5. `[v0.5.0] Profile-Guided wgpu GPU Acceleration (Develop/Preview first, tiled stack if bottleneck) with Toast Fallback`
6. `[v0.6.0] Bundled Gaia DR4 Catalog, Ray-Based Wide-Field Plate Solving (port of AstroMosaic R8) + WCS Propagation & Photometric Star Color`
7. `[v0.7.0] Optional Downloadable ONNX AI Modules (AI Auto Sky & Star-Protected AI Denoise)`

---

## 14. Hedeflenen Kalite Kapıları ve Mühendislik Kuralları

- **Sıfır Kaynak Dosya Mutasyonu:** Hiçbir önizleme, yönlendirme, maske, sidecar veya watermark adımı diskteki orijinal RAW/TIFF dosyalarını değiştirmez.
- **Sınırlı RAM ve VRAM Garantisi:** Batch export akış (streaming) modunda kalır; `StageCache` yalnızca proxy önizleme içindir. GPU yolları şeritli çalışır; her tampon, oluşturulmadan önce adaptörün `max_buffer_size` / `max_storage_buffer_binding_size` limitine göre boyutlandırılır, limit aşılacaksa şerit küçültülür veya iş baştan CPU'ya verilir.
- **Geriye Dönük Uyumluluk (Okuma ve Davranış):** Eski `.toml` presetleri ve kayıtlı GUI durumları (`#[serde(default)]`) kırılmaz. Varsayılan davranışı değiştiren her değişiklik (ör. yeni varsayılan backend) kayıtlı ayarlar için bir migrasyon ve sürüm notuyla gelir. CPU yolunun çıktısı sürümler arasında bit-düzeyinde aynı kalır; kalmıyorsa fark ve nedeni sürüm notunda yazılır.
- **CPU Referans Yolu ve Güvenli Fallback:** CPU yolu kanonik referanstır. Her alternatif backend (GPU, ileride ONNX) CPU'ya karşı tanımlı toleranslarla parity testine sahiptir. Fallback her zaman dokunulmamış girdi üzerinde çalışır: alternatif backend sonucunu yalnızca tüm hata kontrolleri temiz döndükten sonra yazar.
- **İsteğe Bağlı Bileşenlerde Zarif Geri Çekilme:** GPU, yıldız kataloğu, ASTAP, FFmpeg veya AI modeli eksik ya da bozuksa kullanıcı görünür bir uyarı (Toast / CLI satırı) alır ve iş akışı çökmeden çalışmaya devam eder.
- **UI İş Parçacığında Bloklayan İş Yok:** GPU cihaz başlatma, katalog yükleme, klasör tarama ve benzeri işler arka planda yapılır; arayüz bir kare süresinden uzun bloklanmaz.
- **Gerçek Veriyle Kabul:** Sentetik testler doğruluk kurallarını, gerçek veri (ör. `tests/TL01`) kabulü kanıtlar. Eşleştirici ve çözücüler (plate solve, yıldız eşleme) ayrıca rastgele/karıştırılmış girdilerle yanlış pozitif testinden geçer.
- **Veri ve Lisans Hijyeni:** Kod MIT lisanslıdır. MIT ile uyumsuz kod (ör. GPL kaynaklı) kopyalanmaz; yalnızca kendi yazdığımız kod veya MIT/Apache/BSD uyumlu kod alınır ve bildirimi korunur. LGPL bağımlılıklar (`rawler`, LGPL-2.1) için kaynak erişimi ve yeniden bağlama koşulu karşılanır. Gömülü her veri bileşeni (ör. Faz 6 Gaia kataloğu, CC BY-NC 3.0 IGO) kendi lisans metni, kredisi, manifesti ve SHA-256 değerleriyle ayrı olarak dağıtılır ve `THIRD_PARTY_NOTICES` içinde anılır.
- **Test İzolasyonu:** Süreç genelinde durum değiştiren test kancaları (ör. `set_force_gpu_failure_for_test`) yalnızca ortak bir kilitle veya iş parçacığına özel olarak kullanılır; paralel testler birbirini etkilemez.
- **Zorunlu Derleme, Lint ve Performans Kapısı:** Her faz sonunda `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo clippy -p tlstack-core --no-default-features --all-targets --locked -- -D warnings`, `cargo test --release --workspace --locked` ve `cargo build --release --workspace --locked` 0 hata, 0 uyarı ile geçer; aynı komutlar her PR'da CI'da (`.github/workflows/ci.yml`) koşar. Bağımlılık değişince `python tools/third_party_notices.py` ile `THIRD_PARTY_NOTICES.md` yenilenir. `tests/TL01` CPU uçtan uca süresi bir önceki fazın ölçümüne göre `%10`'dan fazla gerilemez.
