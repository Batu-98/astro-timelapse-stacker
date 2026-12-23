//! Capture metadata: EXIF reading, the embedded sensor table, plate scale / field of view and
//! per-frame relative exposure.
//!
//! RAW files are read through `rawler`'s metadata path (no pixel decode); TIFF and JPEG go
//! through the pure-Rust `kamadak-exif` reader, FITS headers through [`crate::fits`]. Nothing here writes to a source file.

use crate::error::{Result, TlError};
use crate::fits::read_fits_header;
use crate::io::{is_fits_path, is_raw_path};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::OnceLock;

/// Capture metadata of one frame. Every field is optional: manual lenses, scans and exported
/// TIFFs routinely miss some of them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameMeta {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub focal_length_mm: Option<f32>,
    pub exposure_time_s: Option<f32>,
    pub iso: Option<u32>,
    pub f_number: Option<f32>,
    /// `DateTimeOriginal` as written by the camera (`YYYY:MM:DD HH:MM:SS`).
    pub datetime_original: Option<String>,
    /// Pixel pitch derived from `FocalPlaneXResolution`, when the file carries it.
    pub focal_plane_pitch_um: Option<f32>,
    /// The file format has no ISO (FITS): exposure is compared by shutter time alone.
    #[serde(default)]
    pub no_iso: bool,
}

impl FrameMeta {
    /// Exposure in stops relative to 1 s, f/1, ISO 100: `log2(t * ISO/100 / N^2)`.
    /// A frame that gathered twice the light scores exactly one stop higher.
    pub fn exposure_ev(&self) -> Option<f32> {
        let t = self.exposure_time_s.filter(|v| *v > 0.0)?;
        let iso = match self.iso.filter(|v| *v > 0) {
            Some(iso) => iso as f32,
            None if self.no_iso => 100.0,
            None => return None,
        };
        let n = self.f_number.filter(|v| *v > 0.0).unwrap_or(1.0);
        Some((t * iso / 100.0 / (n * n)).log2())
    }
}

/// Exposure of every frame relative to the first frame that has usable metadata (`EV_meta`).
/// `None` where a frame lacks shutter time or ISO (FITS frames need the shutter time only).
pub fn relative_ev(metas: &[FrameMeta]) -> Vec<Option<f32>> {
    let base = metas.iter().find_map(FrameMeta::exposure_ev);
    metas
        .iter()
        .map(|m| Some(m.exposure_ev()? - base?))
        .collect()
}

/// One row of the embedded sensor table.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct SensorInfo {
    pub make: String,
    pub model: String,
    pub sensor_width_mm: f32,
    pub sensor_height_mm: f32,
    pub width_px: u32,
    pub height_px: u32,
}

impl SensorInfo {
    /// Pixel pitch in micrometres (sensor width divided by native pixel width).
    pub fn pixel_pitch_um(&self) -> f32 {
        self.sensor_width_mm * 1000.0 / self.width_px.max(1) as f32
    }
}

/// The embedded camera sensor table.
pub fn sensor_table() -> &'static [SensorInfo] {
    static TABLE: OnceLock<Vec<SensorInfo>> = OnceLock::new();
    TABLE.get_or_init(|| {
        serde_json::from_str(include_str!("../data/camera_sensors.json"))
            .expect("embedded camera_sensors.json is valid")
    })
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Model name without a leading manufacturer, upper-cased, alphanumerics only.
fn model_key(make: &str, model: &str) -> String {
    let model = normalize(model);
    for prefix in [normalize(make), normalize(make.split_whitespace().next().unwrap_or(""))] {
        if !prefix.is_empty() && model.len() > prefix.len() && model.starts_with(&prefix) {
            return model[prefix.len()..].to_string();
        }
    }
    model
}

/// Find a camera in the sensor table. The model must match exactly once the manufacturer
/// prefix is removed, so `D750` never matches `D7500`.
pub fn lookup_sensor(make: &str, model: &str) -> Option<&'static SensorInfo> {
    let make_n = normalize(make);
    let key = model_key(make, model);
    sensor_table().iter().find(|s| {
        let table_make = normalize(&s.make);
        (make_n.is_empty() || make_n.contains(&table_make) || table_make.contains(&make_n))
            && model_key(&s.make, &s.model) == key
    })
}

/// Manual values for lenses and cameras that report nothing (adapted or fully manual glass,
/// cameras missing from the table).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpticsOverride {
    pub focal_length_mm: Option<f32>,
    pub pixel_pitch_um: Option<f32>,
}

/// Where a resolved optical value came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpticsSource {
    Manual,
    Exif,
    SensorTable,
}

/// Resolved optics of a sequence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Optics {
    pub focal_length_mm: f32,
    pub focal_source: OpticsSource,
    pub pixel_pitch_um: f32,
    pub pitch_source: OpticsSource,
    /// Sky angle covered by one pixel at the image centre.
    pub plate_scale_arcsec_px: f32,
    /// Horizontal and vertical field of view in degrees (rectilinear projection).
    pub fov_deg: (f32, f32),
}

/// Arcseconds per radian divided by 1000 (pitch in um, focal length in mm).
const ARCSEC_FACTOR: f32 = 206.264_8;

/// Combine EXIF, the sensor table and manual overrides into plate scale and field of view.
/// `None` when either the focal length or the pixel pitch is unknown.
pub fn resolve_optics(
    meta: &FrameMeta,
    manual: &OpticsOverride,
    image_width: u32,
    image_height: u32,
) -> Option<Optics> {
    let (focal_length_mm, focal_source) = match manual.focal_length_mm.filter(|v| *v > 0.0) {
        Some(f) => (f, OpticsSource::Manual),
        None => (meta.focal_length_mm.filter(|v| *v > 0.0)?, OpticsSource::Exif),
    };
    let table = lookup_sensor(
        meta.make.as_deref().unwrap_or(""),
        meta.model.as_deref().unwrap_or(""),
    )
    .filter(|_| meta.model.is_some());
    let (pixel_pitch_um, pitch_source) = if let Some(p) = manual.pixel_pitch_um.filter(|v| *v > 0.0) {
        (p, OpticsSource::Manual)
    } else if let Some(s) = table {
        (s.pixel_pitch_um(), OpticsSource::SensorTable)
    } else {
        (meta.focal_plane_pitch_um.filter(|v| *v > 0.0)?, OpticsSource::Exif)
    };

    let fov = |pixels: u32| -> f32 {
        let size_mm = pixels as f32 * pixel_pitch_um / 1000.0;
        2.0 * (size_mm / (2.0 * focal_length_mm)).atan().to_degrees()
    };
    Some(Optics {
        focal_length_mm,
        focal_source,
        pixel_pitch_um,
        pitch_source,
        plate_scale_arcsec_px: ARCSEC_FACTOR * pixel_pitch_um / focal_length_mm,
        fov_deg: (fov(image_width), fov(image_height)),
    })
}

fn clean(s: &str) -> Option<String> {
    let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    (!t.is_empty()).then(|| t.to_string())
}

/// Read capture metadata from a RAW, FITS, TIFF or JPEG file without decoding its pixels.
pub fn read_frame_meta(path: &Path) -> Result<FrameMeta> {
    if is_raw_path(path) {
        read_raw_meta(path)
    } else if is_fits_path(path) {
        read_fits_meta(path)
    } else {
        read_container_meta(path)
    }
}

fn read_raw_meta(path: &Path) -> Result<FrameMeta> {
    let err = |message: String| TlError::ImageDecode {
        path: path.to_path_buf(),
        message,
    };
    let source = rawler::rawsource::RawSource::new(path)?;
    let decoder = rawler::get_decoder(&source).map_err(|e| err(e.to_string()))?;
    let md = decoder
        .raw_metadata(&source, &rawler::decoders::RawDecodeParams::default())
        .map_err(|e| err(e.to_string()))?;
    let ratio = |n: u32, d: u32| (d != 0).then(|| n as f32 / d as f32);
    let exif = &md.exif;
    let lens = md
        .lens
        .as_ref()
        .and_then(|l| {
            // Many lens models already start with the maker's name.
            let (make, model) = (l.lens_make.trim(), l.lens_model.trim());
            if make.is_empty() || model.to_ascii_uppercase().starts_with(&make.to_ascii_uppercase()) {
                clean(model)
            } else {
                clean(&format!("{make} {model}"))
            }
        })
        .or_else(|| exif.lens_model.as_deref().and_then(clean));
    Ok(FrameMeta {
        make: clean(&md.make),
        model: clean(&md.model),
        lens,
        focal_length_mm: exif.focal_length.and_then(|r| ratio(r.n, r.d)),
        exposure_time_s: exif.exposure_time.and_then(|r| ratio(r.n, r.d)),
        iso: exif
            .iso_speed
            .or(exif.iso_speed_ratings.map(u32::from))
            .or(exif.recommended_exposure_index)
            .filter(|v| *v > 0),
        f_number: exif.fnumber.and_then(|r| ratio(r.n, r.d)),
        datetime_original: exif.date_time_original.as_deref().and_then(clean),
        focal_plane_pitch_um: None,
        no_iso: false,
    })
}

fn read_fits_meta(path: &Path) -> Result<FrameMeta> {
    let h = read_fits_header(path)?;
    let text = |key: &str| h.get_str(key).and_then(clean);
    // A value too large for f32 becomes infinite and counts as missing.
    let number = |key: &str| h.get_f64(key).map(|v| v as f32).filter(|v| v.is_finite() && *v > 0.0);
    Ok(FrameMeta {
        model: text("INSTRUME"),
        lens: text("TELESCOP"),
        focal_length_mm: number("FOCALLEN"),
        exposure_time_s: number("EXPTIME").or_else(|| number("EXPOSURE")),
        // `2026-12-20T21:00:00.123` in the form EXIF uses.
        datetime_original: text("DATE-OBS").and_then(|s| {
            let (date, time) = s.split_once('T')?;
            Some(format!("{} {}", date.replace('-', ":"), time.get(..8)?))
        }),
        focal_plane_pitch_um: number("XPIXSZ"),
        no_iso: true,
        ..Default::default()
    })
}

fn read_container_meta(path: &Path) -> Result<FrameMeta> {
    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::new(file);
    match kexif::Reader::new().read_from_container(&mut reader) {
        Ok(exif) => Ok(meta_from_kexif(&exif)),
        // A file without an EXIF block is not an error: it simply has no metadata.
        Err(kexif::Error::NotFound(_)) | Err(kexif::Error::BlankValue(_)) => Ok(FrameMeta::default()),
        Err(kexif::Error::Io(e)) => Err(TlError::Io(e)),
        Err(_) => Ok(FrameMeta::default()),
    }
}

fn meta_from_kexif(exif: &kexif::Exif) -> FrameMeta {
    use kexif::{In, Tag, Value};
    let field = |tag: Tag| exif.get_field(tag, In::PRIMARY);
    let text = |tag: Tag| -> Option<String> {
        match &field(tag)?.value {
            Value::Ascii(parts) => clean(&String::from_utf8_lossy(parts.first()?)),
            _ => None,
        }
    };
    let number = |tag: Tag| -> Option<f32> {
        match &field(tag)?.value {
            Value::Rational(v) => v.first().filter(|r| r.denom != 0).map(|r| r.to_f64() as f32),
            Value::SRational(v) => v.first().filter(|r| r.denom != 0).map(|r| r.to_f64() as f32),
            other => other.get_uint(0).map(|v| v as f32),
        }
    };
    // FocalPlaneXResolution is pixels per unit; unit 2 = inch, 3 = centimetre.
    let focal_plane_pitch_um = number(Tag::FocalPlaneXResolution)
        .filter(|v| *v > 0.0)
        .map(|res| {
            let unit_um = match field(Tag::FocalPlaneResolutionUnit).and_then(|f| f.value.get_uint(0)) {
                Some(3) => 10_000.0,
                _ => 25_400.0,
            };
            unit_um / res
        });
    FrameMeta {
        make: text(Tag::Make),
        model: text(Tag::Model),
        lens: text(Tag::LensModel),
        focal_length_mm: number(Tag::FocalLength).filter(|v| *v > 0.0),
        exposure_time_s: number(Tag::ExposureTime).filter(|v| *v > 0.0),
        iso: field(Tag::PhotographicSensitivity)
            .and_then(|f| f.value.get_uint(0))
            .filter(|v| *v > 0),
        f_number: number(Tag::FNumber).filter(|v| *v > 0.0),
        datetime_original: text(Tag::DateTimeOriginal),
        focal_plane_pitch_um,
        no_iso: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensor_table_resolves_models_exactly() {
        let d5300 = lookup_sensor("NIKON CORPORATION", "NIKON D5300").expect("D5300 in table");
        assert!((d5300.pixel_pitch_um() - 3.917).abs() < 0.01);
        // Clean names as rawler reports them resolve to the same row.
        assert_eq!(lookup_sensor("Nikon", "D5300"), Some(d5300));
        // D750 and D7500 are different cameras.
        let d750 = lookup_sensor("NIKON CORPORATION", "NIKON D750").unwrap();
        let d7500 = lookup_sensor("NIKON CORPORATION", "NIKON D7500").unwrap();
        assert_ne!(d750.width_px, d7500.width_px);
        assert_eq!(lookup_sensor("Canon", "Canon EOS 6D").unwrap().width_px, 5472);
        assert_eq!(lookup_sensor("Canon", "Canon EOS 6D Mark II").unwrap().width_px, 6240);
        assert_eq!(lookup_sensor("SONY", "ILCE-7M3").unwrap().width_px, 6000);
        assert!(lookup_sensor("Nikon", "D99999").is_none());
        // Every row is physically plausible.
        for s in sensor_table() {
            let pitch = s.pixel_pitch_um();
            assert!((2.0..10.0).contains(&pitch), "{} {}: {pitch} um", s.make, s.model);
            let aspect_px = s.width_px as f32 / s.height_px as f32;
            let aspect_mm = s.sensor_width_mm / s.sensor_height_mm;
            assert!((aspect_px - aspect_mm).abs() < 0.03, "{} {} aspect", s.make, s.model);
        }
    }

    fn d5300_meta() -> FrameMeta {
        FrameMeta {
            make: Some("Nikon".into()),
            model: Some("D5300".into()),
            focal_length_mm: Some(18.0),
            exposure_time_s: Some(20.0),
            iso: Some(3200),
            f_number: Some(3.5),
            ..Default::default()
        }
    }

    #[test]
    fn plate_scale_and_field_of_view() {
        let o = resolve_optics(&d5300_meta(), &OpticsOverride::default(), 6000, 4000).unwrap();
        assert_eq!(o.pitch_source, OpticsSource::SensorTable);
        assert_eq!(o.focal_source, OpticsSource::Exif);
        // 206.265 * 3.917 um / 18 mm = 44.9 arcsec/px
        assert!((o.plate_scale_arcsec_px - 44.88).abs() < 0.1, "{}", o.plate_scale_arcsec_px);
        // 23.5 x 15.67 mm at 18 mm: 66.3 x 47.0 degrees
        assert!((o.fov_deg.0 - 66.3).abs() < 0.3 && (o.fov_deg.1 - 47.0).abs() < 0.3, "{:?}", o.fov_deg);
    }

    #[test]
    fn manual_override_wins_and_fills_gaps() {
        let manual = OpticsOverride {
            focal_length_mm: Some(14.0),
            pixel_pitch_um: Some(5.0),
        };
        let o = resolve_optics(&d5300_meta(), &manual, 6000, 4000).unwrap();
        assert_eq!((o.focal_source, o.pitch_source), (OpticsSource::Manual, OpticsSource::Manual));
        assert!((o.plate_scale_arcsec_px - 206.2648 * 5.0 / 14.0).abs() < 1e-3);

        // A fully manual lens on an unknown camera: nothing without overrides, a result with.
        let bare = FrameMeta::default();
        assert!(resolve_optics(&bare, &OpticsOverride::default(), 6000, 4000).is_none());
        assert!(resolve_optics(&bare, &manual, 6000, 4000).is_some());
        // Unknown camera that reports its focal-plane resolution.
        let with_fp = FrameMeta {
            focal_length_mm: Some(24.0),
            focal_plane_pitch_um: Some(4.3),
            ..Default::default()
        };
        let o = resolve_optics(&with_fp, &OpticsOverride::default(), 6000, 4000).unwrap();
        assert_eq!(o.pitch_source, OpticsSource::Exif);
    }

    #[test]
    fn relative_ev_tracks_exposure_changes() {
        let base = d5300_meta();
        let mut longer = base.clone();
        longer.exposure_time_s = Some(40.0);
        let mut lower_iso = base.clone();
        lower_iso.iso = Some(1600);
        let mut stopped_down = base.clone();
        stopped_down.f_number = Some(3.5 * std::f32::consts::SQRT_2);
        let missing = FrameMeta::default();
        let ev = relative_ev(&[base, longer, lower_iso, stopped_down, missing]);
        assert_eq!(ev[0], Some(0.0));
        assert!((ev[1].unwrap() - 1.0).abs() < 1e-4);
        assert!((ev[2].unwrap() + 1.0).abs() < 1e-4);
        assert!((ev[3].unwrap() + 1.0).abs() < 1e-3);
        assert_eq!(ev[4], None);
    }

    #[test]
    fn reads_exif_from_a_tiff_container() {
        use kexif::experimental::Writer;
        use kexif::{Field, In, Rational, Tag, Value};
        let fields = [
            Field { tag: Tag::Make, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"NIKON CORPORATION".to_vec()]) },
            Field { tag: Tag::Model, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"NIKON D5300".to_vec()]) },
            Field { tag: Tag::ExposureTime, ifd_num: In::PRIMARY, value: Value::Rational(vec![Rational { num: 25, denom: 1 }]) },
            Field { tag: Tag::FNumber, ifd_num: In::PRIMARY, value: Value::Rational(vec![Rational { num: 28, denom: 10 }]) },
            Field { tag: Tag::PhotographicSensitivity, ifd_num: In::PRIMARY, value: Value::Short(vec![6400]) },
            Field { tag: Tag::FocalLength, ifd_num: In::PRIMARY, value: Value::Rational(vec![Rational { num: 180, denom: 10 }]) },
            Field { tag: Tag::DateTimeOriginal, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"2026:08:12 23:41:07".to_vec()]) },
        ];
        let mut writer = Writer::new();
        for f in &fields {
            writer.push_field(f);
        }
        let mut buf = std::io::Cursor::new(Vec::new());
        writer.write(&mut buf, false).unwrap();

        let dir = std::env::temp_dir().join("tlstack_test_exif_container");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("frame.tif");
        std::fs::write(&path, buf.into_inner()).unwrap();

        let meta = read_frame_meta(&path).unwrap();
        assert_eq!(meta.make.as_deref(), Some("NIKON CORPORATION"));
        assert_eq!(meta.model.as_deref(), Some("NIKON D5300"));
        assert_eq!(meta.exposure_time_s, Some(25.0));
        assert_eq!(meta.iso, Some(6400));
        assert!((meta.f_number.unwrap() - 2.8).abs() < 1e-6);
        assert_eq!(meta.focal_length_mm, Some(18.0));
        assert_eq!(meta.datetime_original.as_deref(), Some("2026:08:12 23:41:07"));
        let optics = resolve_optics(&meta, &OpticsOverride::default(), 6000, 4000).unwrap();
        assert_eq!(optics.pitch_source, OpticsSource::SensorTable);

        // A file with no EXIF at all yields empty metadata, not an error.
        let plain = dir.join("plain.png");
        crate::io::save_image(
            &crate::image_buf::LinearImage::new_zeroed(8, 8),
            &plain,
            crate::io::OutputFormat::Png16,
            crate::io::OutputGamma::Linear,
            0.0,
        )
        .unwrap();
        assert_eq!(read_frame_meta(&plain).unwrap(), FrameMeta::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
