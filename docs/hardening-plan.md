# Sağlamlaştırma Planı (v0.5.0 → Faz 6 öncesi)

Faz 0–5 tamamlandı. Faz 6'ya (katalog + plate solving) başlamadan önce doğrulama
tarafındaki açıkları kapatmak için kısa bir tur. Durum sütunu her adım bittiğinde
güncellenir.

| # | Adım | Kime bağlı | Durum |
| :-: | :--- | :--- | :--- |
| 1 | CI iş akışı | — | Yazıldı; ilk koşum push sonrası |
| 2 | Lisans hijyeni (`THIRD_PARTY_NOTICES`, Gaia teyidi) | — | Tamamlandı |
| 3 | Elle arayüz denemesi | Kullanıcı + gerçek sekans | Bekliyor |
| 4 | Gerçek veri (`tests/TL01`, Lightroom `.xmp`) | Kullanıcının dosyaları | Bekliyor |
| 5 | Astro aşaması CPU paralelleştirme (isteğe bağlı) | Adım 4 | Bekliyor |
| 6 | `actions.rs` bölme | — | Tamamlandı |

## 1. CI

`.github/workflows/ci.yml`, `windows-latest`, her PR'da ve `main`'e her push'ta:

- `cargo clippy --workspace --all-targets --locked -- -D warnings`
- `cargo clippy -p tlstack-core --no-default-features --all-targets --locked -- -D warnings`
- `cargo test --release --workspace --locked`
- `cargo build --release --workspace --locked`
- `python tools/third_party_notices.py --check`

### CI'da ne çalışır, ne çalışmaz

| Grup | CI'da | Neden |
| :--- | :--- | :--- |
| Clippy (iki biçim) ve release build | Evet | Hızlı, deterministik |
| Birim, entegrasyon ve arayüz testleri | Evet | Sentetik veri, ekran gerektirmez |
| `tests/TL01` gerçek NEF testleri (3 adet) | Hayır | ~596 MB veri depoda yok; `#[ignore]` |
| Etkileşim süresi bütçeleri (ör. slider < 40 ms) | Ölçülür, zorlanmaz | Paylaşımlı makinelerde süre oynak; `CI` ortam değişkeni varken yalnızca yazdırılır |
| GPU parity testleri | Koşar, GPU'yu kanıtlamaz | Koşucuda gerçek GPU yok; CPU'ya düşer veya yazılım adaptörü kullanır |
| TL01 hız karşılaştırması, elle arayüz denemesi | Hayır | Donanıma ve insana bağlı; faz sonunda yerelde |

CI "kod bozulmadı" sorusunu yanıtlar. "Gerçek veride doğru ve hızlı" sorusu faz sonu
yerel kontrolünde kalır.

Rust sürümü iş akışında sabitlenmiştir (1.100.1); yeni bir kararlı sürüm yeni clippy
uyarıları getirebildiği için sürüm, gerekiyorsa lint düzeltmeleriyle birlikte bilinçli
olarak yükseltilir.

**Açık nokta:** GPU testlerinin koşucuda hangi yola girdiği (CPU fallback mı, yazılım
adaptörü mü) ilk koşumda görülecek ve buraya yazılacak.

**Bitti sayılır:** `main`'e açılan her PR'da yeşil/kırmızı işaret görünüyor.

## 2. Lisans hijyeni

- `THIRD_PARTY_NOTICES.md`, `tools/third_party_notices.py` ile `Cargo.lock`'tan üretilir;
  CI güncelliğini denetler. Bağımlılık değişince betik yeniden çalıştırılır.
- Dökümün özeti (477 crate): tamamı MIT / Apache-2.0 / BSD / Zlib / Unicode-3.0 türü
  izin verici lisanslar; tek istisna `rawler` (LGPL-2.1). Yeniden bağlama koşulu için
  yaklaşım: uygulamanın tüm kaynağı açık ve `cargo build` ile yeniden derlenebiliyor.
  **Yapılacak:** İkili sürüm paketlerine LGPL-2.1 metni ve `THIRD_PARTY_NOTICES.md`
  eklenmeli (henüz bir sürüm paketleme adımı yok).
- **Gaia veri lisansı teyit edildi (2026-12-17, ESA sayfaları):** CC BY-NC 3.0 IGO,
  kredi satırı "ESA, Gaia DPAC". ESA koşulları, doğrudan veya dolaylı mali kazanç
  sağlayan her kullanımdan önce `data.licences@esa.int` adresinden izin istenmesini
  şart koşuyor.
  - Kaynak: <https://www.cosmos.esa.int/web/gaia-users/license>,
    <https://www.cosmos.esa.int/web/esdc/terms-and-conditions>
  - **Karar (2026-12-17):** Projenin ticari hedefi yok; açık kaynak ve ücretsiz
    kalacak. Katalog bu yüzden ESA'dan ayrıca izin istenmeden, ayrı veri bileşeni
    olarak dağıtılabilir.
  - **Dikkat edilecek tek nokta:** Kod MIT olduğu için başkaları onu ticari olarak da
    kullanabilir; katalog ise ticari kullanıma kapalı. İkisi bu yüzden karıştırılmaz:
    katalog kendi lisans metni ve kredisiyle ayrı klasörde durur, MIT lisansının
    kapsamına girmediği `THIRD_PARTY_NOTICES` ve sürüm notlarında açıkça yazılır.
    Bu bir hukuki görüş değildir.

## 3. Elle arayüz denemesi

Gerçek bir sekansla, yazılı kontrol listesi üzerinden (liste bu klasöre
`manual-test-checklist.md` olarak eklenecek ve her faz sonunda tekrar kullanılacak):

- Dört maske tipi; radial tutamaçları; fırça, silgi, geri al / yinele
- Döndürülmüş ve aynalanmış karede maske konumu
- Sidecar kaydet / yükle, başka klasöre geçişte katmanların temizlenmesi
- Star shape correction: tam boy export'ta etki
- Compute modu (CPU / GPU / Auto) ve GPU yokken uyarı
- Video export seçenekleri (çözünürlük, oran, kırpma)

Bulunan hatalar ayrı bir düzeltme PR'ında toplanır.

**Bitti sayılır:** Liste baştan sona işaretlendi; açık hata kalmadı veya issue'ya yazıldı.

## 4. Gerçek veri

- `tests/TL01` (24 MP D5300 NEF, ~596 MB) geliştirme makinesine konur: 3 `#[ignore]`
  testi ve Faz 5 hız tablosu yeniden koşulur.
- Lightroom'dan çıkmış birkaç `.xmp`: Faz 3'ten açık kalan içe aktarma doğrulaması.

## 5. Astro aşaması CPU paralelleştirme (isteğe bağlı)

Faz 5 ölçümünde astro araçları açıkken sürenin ~%45'i bu aşamada ve CPU'da.

- Önce profil: süre hangi araçta gidiyor; yalnızca en pahalısı paralelleştirilir.
- Çıktı bit düzeyinde aynı kalmalı (ROADMAP §14).
- TL01 olmadan anlamlı ölçülemez; adım 4'e bağlı.

## 6. `actions.rs` bölme

Tamamlandı. ~2.850 satırlık dosya, davranış değiştirilmeden `actions/` klasörüne ayrıldı:

| Dosya | İçerik | Satır |
| :--- | :--- | :-: |
| `mod.rs` | Ayarlar, presetler, diyaloglar, bildirimler, oturum, kare gezinme | ~490 |
| `runs.rs` | Klasör yükleme, kalibrasyon master'ları, önizleme ve toplu çalıştırma, kuyruk | ~680 |
| `preview.rs` | Proxy'ler, astro / develop / maske aşamaları, dokular | ~520 |
| `sidecar.rs` | Keyframe'ler, sidecar dosyası, XMP içe aktarma | ~200 |
| `tests.rs` | Bu modülün testleri | ~985 |

Tek kod değişikliği görünürlük: modüller arası çağrılan özel fonksiyonlar `pub(super)` oldu.

## Sıra

1 → 2 → 3 → 4 → 5 → 6. İlk ikisi kimseyi beklemez; 3 ve 4 kullanıcının zamanına ve
dosyalarına bağlıdır.
