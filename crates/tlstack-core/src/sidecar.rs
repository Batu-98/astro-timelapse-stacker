//! Non-destructive sidecars.
//!
//! * **`.tlstack.xml` (read + write).** One file per sequence folder holding the develop
//!   settings, tone curves, keyframes and mask layers. Source frames are never touched: the sidecar is a
//!   separate file, written to a temporary name first and then renamed into place.
//! * **Adobe `.xmp` (read only).** The portable basics of a Lightroom / Camera Raw sidecar
//!   (`crs:Temperature`, `crs:Tint`, `crs:Exposure2012`, `crs:ToneCurvePV2012*`) are imported.
//!   Nothing in this module ever opens an `.xmp` for writing.

use crate::crop::{parse_ratio, Crop, CropRatio, CropRect};
use crate::develop::{hermite, monotone_tangents, CurvePoints, DevelopConfig};
use crate::error::{Result, TlError};
use crate::io::is_supported_image_path;
use crate::keyframes::{frame_key, Keyframe, KeyframeConfig};
use crate::masks::{BrushMask, LocalAdjust, MaskLayer, MaskShape, MaskStack, RadialMask};
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};
use quick_xml::{Reader, Writer};
use std::path::{Path, PathBuf};

/// File name of the sequence sidecar inside a frame folder.
pub const SIDECAR_FILE_NAME: &str = "sequence.tlstack.xml";
const SIDECAR_VERSION: &str = "1";

/// Where the sidecar of the sequence in `dir` lives.
pub fn sidecar_path_for_dir(dir: &Path) -> PathBuf {
    dir.join(SIDECAR_FILE_NAME)
}

/// Everything a `.tlstack.xml` stores.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sidecar {
    pub develop: DevelopConfig,
    pub keyframes: KeyframeConfig,
    pub masks: MaskStack,
    pub crop: Crop,
}

fn xml_err(context: &str, e: impl std::fmt::Display) -> TlError {
    TlError::InvalidConfig(format!("{context}: {e}"))
}

const DEVELOP_FIELDS: [&str; 17] = [
    "temperature",
    "tint",
    "stretch",
    "sky_black",
    "sky_level",
    "exposure",
    "contrast",
    "highlights",
    "shadows",
    "whites",
    "blacks",
    "texture",
    "clarity",
    "dehaze",
    "deblur",
    "vibrance",
    "saturation",
];

fn develop_field<'a>(d: &'a mut DevelopConfig, name: &str) -> Option<&'a mut f32> {
    Some(match name {
        "temperature" => &mut d.temperature,
        "tint" => &mut d.tint,
        "stretch" => &mut d.stretch,
        "sky_black" => &mut d.sky_black,
        "sky_level" => &mut d.sky_level,
        "exposure" => &mut d.exposure,
        "contrast" => &mut d.contrast,
        "highlights" => &mut d.highlights,
        "shadows" => &mut d.shadows,
        "whites" => &mut d.whites,
        "blacks" => &mut d.blacks,
        "texture" => &mut d.texture,
        "clarity" => &mut d.clarity,
        "dehaze" => &mut d.dehaze,
        "deblur" => &mut d.deblur,
        "vibrance" => &mut d.vibrance,
        "saturation" => &mut d.saturation,
        _ => return None,
    })
}

fn curve_slot<'a>(d: &'a mut DevelopConfig, channel: &str) -> Option<&'a mut CurvePoints> {
    Some(match channel {
        "rgb" => &mut d.curves.rgb,
        "red" => &mut d.curves.red,
        "green" => &mut d.curves.green,
        "blue" => &mut d.curves.blue,
        _ => return None,
    })
}

/// Attributes of an element as `(local name, unescaped value)` pairs.
fn attributes(e: &BytesStart) -> Vec<(String, String)> {
    e.attributes()
        .flatten()
        .map(|a| {
            let key = String::from_utf8_lossy(a.key.as_ref()).into_owned();
            let value = a
                .unescape_value()
                .map(|v| v.into_owned())
                .unwrap_or_else(|_| String::from_utf8_lossy(&a.value).into_owned());
            (key, value)
        })
        .collect()
}

fn parse_f32(text: &str) -> Option<f32> {
    text.trim().trim_start_matches('+').parse::<f32>().ok().filter(|v| v.is_finite())
}

impl Sidecar {
    pub fn to_xml_string(&self) -> Result<String> {
        let mut w = Writer::new_with_indent(Vec::new(), b' ', 2);
        let werr = |e| xml_err("Failed to write sidecar XML", e);
        w.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))
            .map_err(werr)?;
        let mut root = BytesStart::new("tlstack");
        root.push_attribute(("version", SIDECAR_VERSION));
        w.write_event(Event::Start(root)).map_err(werr)?;

        let mut dev = BytesStart::new("develop");
        dev.push_attribute(("enabled", if self.develop.enabled { "true" } else { "false" }));
        let mut copy = self.develop.clone();
        for name in DEVELOP_FIELDS {
            let value = develop_field(&mut copy, name).map(|v| *v).unwrap_or(0.0);
            dev.push_attribute((name, value.to_string().as_str()));
        }
        w.write_event(Event::Empty(dev)).map_err(werr)?;

        let write_curve = |w: &mut Writer<Vec<u8>>, channel: &str, curve: &CurvePoints| -> Result<()> {
            let mut start = BytesStart::new("curve");
            start.push_attribute(("channel", channel));
            w.write_event(Event::Start(start)).map_err(werr)?;
            for p in &curve.0 {
                let mut point = BytesStart::new("point");
                point.push_attribute(("x", p[0].to_string().as_str()));
                point.push_attribute(("y", p[1].to_string().as_str()));
                w.write_event(Event::Empty(point)).map_err(werr)?;
            }
            w.write_event(Event::End(BytesEnd::new("curve"))).map_err(werr)
        };
        let curves = &self.develop.curves;
        for (channel, curve) in [
            ("rgb", &curves.rgb),
            ("red", &curves.red),
            ("green", &curves.green),
            ("blue", &curves.blue),
        ] {
            write_curve(&mut w, channel, curve)?;
        }

        let mut keys = BytesStart::new("keyframes");
        keys.push_attribute((
            "exifCompensation",
            if self.keyframes.exif_compensation { "true" } else { "false" },
        ));
        w.write_event(Event::Start(keys)).map_err(werr)?;
        for kf in &self.keyframes.keyframes {
            let mut start = BytesStart::new("keyframe");
            start.push_attribute(("frame", kf.frame.as_str()));
            start.push_attribute(("exposure", kf.exposure.to_string().as_str()));
            start.push_attribute(("temperature", kf.temperature.to_string().as_str()));
            start.push_attribute(("tint", kf.tint.to_string().as_str()));
            match &kf.curve {
                Some(curve) => {
                    w.write_event(Event::Start(start)).map_err(werr)?;
                    write_curve(&mut w, "rgb", curve)?;
                    w.write_event(Event::End(BytesEnd::new("keyframe"))).map_err(werr)?;
                }
                None => w.write_event(Event::Empty(start)).map_err(werr)?,
            }
        }
        w.write_event(Event::End(BytesEnd::new("keyframes"))).map_err(werr)?;

        if self.crop != Crop::default() {
            let mut crop = BytesStart::new("crop");
            if let Some(r) = self.crop.rect {
                for (name, value) in [("x", r.x), ("y", r.y), ("width", r.w), ("height", r.h)] {
                    crop.push_attribute((name, value.to_string().as_str()));
                }
            }
            let ratio = match self.crop.ratio {
                CropRatio::Free => "free".to_string(),
                CropRatio::Original => "original".to_string(),
                CropRatio::Fixed(w, h) => format!("{w}:{h}"),
            };
            crop.push_attribute(("ratio", ratio.as_str()));
            w.write_event(Event::Empty(crop)).map_err(werr)?;
        }

        let flag = |on: bool| if on { "true" } else { "false" };
        let mut masks = BytesStart::new("masks");
        masks.push_attribute(("enabled", flag(self.masks.enabled)));
        w.write_event(Event::Start(masks)).map_err(werr)?;
        for layer in &self.masks.layers {
            let mut start = BytesStart::new("layer");
            start.push_attribute(("name", layer.name.as_str()));
            let kind = match layer.shape {
                MaskShape::Radial(_) => "radial",
                MaskShape::Brush(_) => "brush",
                MaskShape::Sky => "sky",
                MaskShape::Foreground => "foreground",
            };
            start.push_attribute(("kind", kind));
            start.push_attribute(("enabled", flag(layer.enabled)));
            start.push_attribute(("invert", flag(layer.invert)));
            let a = &layer.adjust;
            let mut numbers = vec![
                ("opacity", layer.opacity),
                ("feather", layer.feather),
                ("exposure", a.exposure),
                ("contrast", a.contrast),
                ("temperature", a.temperature),
                ("tint", a.tint),
                ("saturation", a.saturation),
            ];
            if let MaskShape::Radial(r) = &layer.shape {
                numbers.extend([("cx", r.cx), ("cy", r.cy), ("rx", r.rx), ("ry", r.ry), ("angle", r.angle_deg)]);
            }
            for (name, value) in numbers {
                start.push_attribute((name, value.to_string().as_str()));
            }
            match &layer.shape {
                MaskShape::Brush(brush) => {
                    w.write_event(Event::Start(start)).map_err(werr)?;
                    let mut b = BytesStart::new("brush");
                    b.push_attribute(("width", brush.width().to_string().as_str()));
                    b.push_attribute(("height", brush.height().to_string().as_str()));
                    w.write_event(Event::Start(b)).map_err(werr)?;
                    w.write_event(Event::Text(BytesText::new(&brush.to_rle()))).map_err(werr)?;
                    w.write_event(Event::End(BytesEnd::new("brush"))).map_err(werr)?;
                    w.write_event(Event::End(BytesEnd::new("layer"))).map_err(werr)?;
                }
                _ => w.write_event(Event::Empty(start)).map_err(werr)?,
            }
        }
        w.write_event(Event::End(BytesEnd::new("masks"))).map_err(werr)?;
        w.write_event(Event::End(BytesEnd::new("tlstack"))).map_err(werr)?;
        let mut text = String::from_utf8(w.into_inner()).map_err(|e| xml_err("Sidecar is not UTF-8", e))?;
        text.push('\n');
        Ok(text)
    }

    /// Parse a `.tlstack.xml`. Unknown elements and attributes are ignored, and anything
    /// missing keeps its default, so files from older or newer versions still load.
    pub fn from_xml_str(text: &str) -> Result<Self> {
        /// What the parser is in the middle of.
        #[derive(Default)]
        struct State {
            out: Sidecar,
            saw_root: bool,
            keyframe: Option<Keyframe>,
            curve: Option<(String, Vec<[f32; 2]>)>,
            layer: Option<MaskLayer>,
            /// Size and collected text of the `<brush>` being read.
            brush: Option<(u32, u32, String)>,
        }

        // An empty element is handled as an opening immediately followed by a closing.
        fn open(e: &BytesStart, st: &mut State) {
            let attrs = attributes(e);
            let get = |name: &str| attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
            let num = |name: &str, default: f32| get(name).and_then(parse_f32).unwrap_or(default);
            match e.name().as_ref() {
                b"tlstack" => st.saw_root = true,
                b"develop" => {
                    st.out.develop.enabled = get("enabled") == Some("true");
                    for (k, v) in &attrs {
                        if let (Some(slot), Some(value)) = (develop_field(&mut st.out.develop, k), parse_f32(v)) {
                            *slot = value;
                        }
                    }
                }
                b"keyframes" => st.out.keyframes.exif_compensation = get("exifCompensation") == Some("true"),
                b"keyframe" => {
                    st.keyframe = Some(Keyframe {
                        frame: get("frame").unwrap_or_default().to_string(),
                        exposure: num("exposure", 0.0),
                        temperature: num("temperature", 0.0),
                        tint: num("tint", 0.0),
                        curve: None,
                    });
                }
                b"curve" => st.curve = Some((get("channel").unwrap_or("rgb").to_string(), Vec::new())),
                b"point" => {
                    if let (Some((_, points)), Some(x), Some(y)) =
                        (st.curve.as_mut(), get("x").and_then(parse_f32), get("y").and_then(parse_f32))
                    {
                        points.push([x, y]);
                    }
                }
                b"crop" => {
                    let side = |name: &str| num(name, f32::NAN);
                    let rect = CropRect { x: side("x"), y: side("y"), w: side("width"), h: side("height") };
                    let ratio = match get("ratio") {
                        Some("original") => CropRatio::Original,
                        Some(text) => parse_ratio(text).map_or(CropRatio::Free, |(w, h)| CropRatio::Fixed(w, h)),
                        None => CropRatio::Free,
                    };
                    st.out.crop = Crop { rect: rect.sanitized(), ratio };
                }
                b"masks" => st.out.masks.enabled = get("enabled") != Some("false"),
                b"layer" => {
                    let defaults = MaskLayer::default();
                    let radial = RadialMask::default();
                    let shape = match get("kind") {
                        Some("radial") => MaskShape::Radial(RadialMask {
                            cx: num("cx", radial.cx),
                            cy: num("cy", radial.cy),
                            rx: num("rx", radial.rx).max(1e-3),
                            ry: num("ry", radial.ry).max(1e-3),
                            angle_deg: num("angle", 0.0),
                        }),
                        // Filled in by its <brush> child; a brush layer without one is dropped.
                        Some("brush") => MaskShape::Brush(BrushMask::for_frame(1, 1)),
                        Some("sky") => MaskShape::Sky,
                        Some("foreground") => MaskShape::Foreground,
                        // A mask type from a newer version: skip the layer, keep the rest.
                        _ => return,
                    };
                    st.layer = Some(MaskLayer {
                        name: get("name").unwrap_or_default().to_string(),
                        enabled: get("enabled") != Some("false"),
                        invert: get("invert") == Some("true"),
                        opacity: num("opacity", defaults.opacity).clamp(0.0, 1.0),
                        feather: num("feather", defaults.feather).max(0.0),
                        shape,
                        adjust: LocalAdjust {
                            exposure: num("exposure", 0.0),
                            contrast: num("contrast", 0.0),
                            temperature: num("temperature", 0.0),
                            tint: num("tint", 0.0),
                            saturation: num("saturation", 0.0),
                        },
                    });
                    st.brush = None;
                }
                b"brush" => {
                    let size = |name: &str| get(name).and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
                    st.brush = Some((size("width"), size("height"), String::new()));
                }
                _ => {}
            }
        }
        fn close(name: &[u8], st: &mut State) {
            match name {
                b"curve" => {
                    if let Some((channel, points)) = st.curve.take() {
                        let points = CurvePoints(points).sanitized();
                        match st.keyframe.as_mut() {
                            Some(kf) => kf.curve = Some(points),
                            None => {
                                if let Some(slot) = curve_slot(&mut st.out.develop, &channel) {
                                    *slot = points;
                                }
                            }
                        }
                    }
                }
                b"keyframe" => {
                    if let Some(kf) = st.keyframe.take().filter(|k| !k.frame.is_empty()) {
                        st.out.keyframes.set(kf);
                    }
                }
                b"layer" => {
                    let brush = st.brush.take();
                    if let Some(mut layer) = st.layer.take() {
                        if matches!(layer.shape, MaskShape::Brush(_)) {
                            match brush.and_then(|(w, h, text)| BrushMask::from_rle(w, h, &text)) {
                                Some(mask) => layer.shape = MaskShape::Brush(mask),
                                None => return,
                            }
                        }
                        st.out.masks.layers.push(layer);
                    }
                }
                _ => {}
            }
        }

        let mut reader = Reader::from_str(text);
        let mut st = State::default();
        let mut in_brush = false;
        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) => {
                    in_brush = e.name().as_ref() == b"brush";
                    open(&e, &mut st);
                }
                Ok(Event::Empty(e)) => {
                    open(&e, &mut st);
                    close(e.name().as_ref(), &mut st);
                }
                Ok(Event::Text(t)) if in_brush => {
                    if let Some((_, _, data)) = st.brush.as_mut() {
                        data.push_str(&String::from_utf8_lossy(t.as_ref()));
                        data.push(' ');
                    }
                }
                Ok(Event::End(e)) => {
                    in_brush = false;
                    close(e.name().as_ref(), &mut st);
                }
                Ok(Event::Eof) => break,
                Ok(_) => {}
                Err(e) => return Err(xml_err("Failed to parse sidecar XML", e)),
            }
        }
        if !st.saw_root {
            return Err(TlError::InvalidConfig(
                "Not a tlstack sidecar: missing <tlstack> root element".into(),
            ));
        }
        Ok(st.out)
    }

    pub fn load(path: &Path) -> Result<Self> {
        Self::from_xml_str(&std::fs::read_to_string(path)?)
    }

    /// The sidecar of the sequence in `dir`, or `None` when the folder has none.
    pub fn load_for_dir(dir: &Path) -> Result<Option<Self>> {
        let path = sidecar_path_for_dir(dir);
        if !path.is_file() {
            return Ok(None);
        }
        Self::load(&path).map(Some)
    }

    /// Write the sidecar to `path`. Refuses any path that is an image, a RAW file or an
    /// `.xmp`, so a wrong argument can never overwrite source material. The file is written
    /// under a temporary name and renamed, so a crash cannot leave half a sidecar behind.
    pub fn save(&self, path: &Path) -> Result<()> {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if ext != "xml" || is_supported_image_path(path) {
            return Err(TlError::InvalidConfig(format!(
                "Refusing to write a sidecar to '{}': the file name must end in .xml",
                path.display()
            )));
        }
        let text = self.to_xml_string()?;
        let tmp = path.with_extension("xml.tmp");
        std::fs::write(&tmp, text)?;
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }

    /// Write the sidecar next to the frames in `dir`; returns the file written.
    pub fn save_for_dir(&self, dir: &Path) -> Result<PathBuf> {
        let path = sidecar_path_for_dir(dir);
        self.save(&path)?;
        Ok(path)
    }
}

/// Portable develop values found in a Lightroom / Camera Raw `.xmp` sidecar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct XmpSettings {
    /// `crs:WhiteBalance` ("As Shot", "Custom", "Daylight", ...).
    pub white_balance: Option<String>,
    /// `crs:Temperature`, in Kelvin.
    pub temperature_k: Option<f32>,
    /// `crs:Tint` (`-150..=150`, positive is magenta).
    pub tint: Option<f32>,
    /// `crs:Exposure2012`, in stops.
    pub exposure: Option<f32>,
    pub curve_rgb: Option<CurvePoints>,
    pub curve_red: Option<CurvePoints>,
    pub curve_green: Option<CurvePoints>,
    pub curve_blue: Option<CurvePoints>,
}

/// Colour temperature our neutral white balance is assumed to stand for when an `.xmp`
/// gives an absolute Kelvin value.
pub const XMP_REFERENCE_KELVIN: f32 = 5500.0;

impl XmpSettings {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn is_as_shot(&self) -> bool {
        self.white_balance
            .as_deref()
            .is_some_and(|w| w.trim().eq_ignore_ascii_case("as shot"))
    }

    /// Temperature slider value for the imported Kelvin figure.
    ///
    /// This is an approximation. Lightroom stores an absolute colour temperature, while
    /// frames arrive here already rendered with the camera's as-shot white balance, which
    /// the sidecar does not record. "As Shot" maps to 0 (no change). Anything else is
    /// converted as a mired shift from [`XMP_REFERENCE_KELVIN`], which is right only when
    /// the camera's own balance was close to daylight.
    pub fn develop_temperature(&self) -> Option<f32> {
        if self.is_as_shot() {
            return Some(0.0);
        }
        let kelvin = self.temperature_k.filter(|k| *k > 500.0)?;
        let mired_shift = 1.0e6 / XMP_REFERENCE_KELVIN - 1.0e6 / kelvin;
        Some((mired_shift / 1.5).clamp(-100.0, 100.0))
    }

    /// Tint slider value (same caveat as [`Self::develop_temperature`]).
    pub fn develop_tint(&self) -> Option<f32> {
        if self.is_as_shot() {
            return Some(0.0);
        }
        Some((self.tint? / 150.0 * 100.0).clamp(-100.0, 100.0))
    }

    /// Copy every value this sidecar provides into `develop`; other settings are kept.
    pub fn apply_to(&self, develop: &mut DevelopConfig) {
        if let Some(t) = self.develop_temperature() {
            develop.temperature = t;
        }
        if let Some(t) = self.develop_tint() {
            develop.tint = t;
        }
        if let Some(e) = self.exposure {
            develop.exposure = e.clamp(-5.0, 5.0);
        }
        for (src, dst) in [
            (&self.curve_rgb, &mut develop.curves.rgb),
            (&self.curve_red, &mut develop.curves.red),
            (&self.curve_green, &mut develop.curves.green),
            (&self.curve_blue, &mut develop.curves.blue),
        ] {
            if let Some(curve) = src {
                *dst = curve.clone();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum XmpField {
    WhiteBalance,
    Temperature,
    Tint,
    Exposure,
    CurveRgb,
    CurveRed,
    CurveGreen,
    CurveBlue,
}

fn xmp_field(qname: &[u8]) -> Option<XmpField> {
    Some(match qname.strip_prefix(b"crs:")? {
        b"WhiteBalance" => XmpField::WhiteBalance,
        b"Temperature" => XmpField::Temperature,
        b"Tint" => XmpField::Tint,
        b"Exposure2012" => XmpField::Exposure,
        b"ToneCurvePV2012" => XmpField::CurveRgb,
        b"ToneCurvePV2012Red" => XmpField::CurveRed,
        b"ToneCurvePV2012Green" => XmpField::CurveGreen,
        b"ToneCurvePV2012Blue" => XmpField::CurveBlue,
        _ => return None,
    })
}

/// A `"x, y"` tone-curve entry on Lightroom's 0..255 scale.
fn parse_curve_pair(text: &str) -> Option<[f32; 2]> {
    let (x, y) = text.split_once(',')?;
    Some([parse_f32(x)? / 255.0, parse_f32(y)? / 255.0])
}

/// Parse the text of an `.xmp` packet. Both serialisations are understood: values as
/// attributes of `rdf:Description` and values as child elements; tone curves are an
/// `rdf:Seq` of `"x, y"` entries.
///
/// Only the photo's own settings count: those directly in an `rdf:Description` of the
/// `rdf:RDF` block. Structures inside it, such as the profile in `crs:Look`, repeat the same
/// names with values that are not the photo's.
pub fn parse_xmp(text: &str) -> Result<XmpSettings> {
    let mut reader = Reader::from_str(text);
    let mut out = XmpSettings::default();
    // Names of the open elements, outermost first.
    let mut open: Vec<Vec<u8>> = Vec::new();
    // The setting being read and the number of elements open around it.
    let mut field: Option<(XmpField, usize)> = None;
    let mut in_li = false;
    let mut points: Vec<[f32; 2]> = Vec::new();

    fn set_scalar(out: &mut XmpSettings, field: XmpField, value: &str) {
        match field {
            XmpField::WhiteBalance => out.white_balance = Some(value.trim().to_string()),
            XmpField::Temperature => out.temperature_k = parse_f32(value),
            XmpField::Tint => out.tint = parse_f32(value),
            XmpField::Exposure => out.exposure = parse_f32(value),
            _ => {}
        }
    }
    fn set_curve(out: &mut XmpSettings, field: XmpField, points: Vec<[f32; 2]>) {
        if points.len() < 2 {
            return;
        }
        let curve = Some(CurvePoints(points).sanitized());
        match field {
            XmpField::CurveRgb => out.curve_rgb = curve,
            XmpField::CurveRed => out.curve_red = curve,
            XmpField::CurveGreen => out.curve_green = curve,
            XmpField::CurveBlue => out.curve_blue = curve,
            _ => {}
        }
    }
    let is = |name: Option<&Vec<u8>>, want: &[u8]| name.is_some_and(|n| n == want);
    let read_attributes = |e: &BytesStart, open: &[Vec<u8>], out: &mut XmpSettings| {
        if e.name().as_ref() != b"rdf:Description" || !is(open.last(), b"rdf:RDF") {
            return;
        }
        for (key, value) in attributes(e) {
            if let Some(f) = xmp_field(key.as_bytes()) {
                set_scalar(out, f, &value);
            }
        }
    };

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                read_attributes(&e, &open, &mut out);
                let name = e.name();
                let in_photo = is(open.last(), b"rdf:Description") && is(open.iter().rev().nth(1), b"rdf:RDF");
                if let Some(f) = xmp_field(name.as_ref()).filter(|_| in_photo) {
                    field = Some((f, open.len()));
                    points.clear();
                } else if name.as_ref() == b"rdf:li" {
                    in_li = true;
                }
                open.push(name.as_ref().to_vec());
            }
            Ok(Event::Empty(e)) => read_attributes(&e, &open, &mut out),
            Ok(Event::Text(t)) => {
                let Some((f, _)) = field else { continue };
                let value = t
                    .unescape()
                    .map(|v| v.into_owned())
                    .unwrap_or_else(|_| String::from_utf8_lossy(&t).into_owned());
                if value.trim().is_empty() {
                    continue;
                }
                let is_curve = matches!(
                    f,
                    XmpField::CurveRgb | XmpField::CurveRed | XmpField::CurveGreen | XmpField::CurveBlue
                );
                if is_curve {
                    if in_li {
                        points.extend(parse_curve_pair(&value));
                    }
                } else {
                    set_scalar(&mut out, f, &value);
                }
            }
            Ok(Event::End(e)) => {
                open.pop();
                if e.name().as_ref() == b"rdf:li" {
                    in_li = false;
                } else if let Some((f, _)) = field.filter(|(_, depth)| *depth == open.len()) {
                    set_curve(&mut out, f, std::mem::take(&mut points));
                    field = None;
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(e) => return Err(xml_err("Failed to parse XMP", e)),
        }
    }
    if !open.is_empty() {
        return Err(xml_err("Failed to parse XMP", "the file ends too early"));
    }
    Ok(out)
}

/// Read an `.xmp` sidecar (opened read-only).
pub fn read_xmp(path: &Path) -> Result<XmpSettings> {
    // Name the file: an import reads one sidecar per frame, and one bad file fails it.
    let fail = |message: String| TlError::ImageDecode {
        path: path.to_path_buf(),
        message,
    };
    let text = std::fs::read_to_string(path).map_err(|e| fail(format!("cannot read XMP sidecar: {e}")))?;
    parse_xmp(&text).map_err(|e| fail(format!("invalid XMP sidecar: {e}")))
}

/// The `.xmp` belonging to `frame`, if there is one: `IMG_1.xmp` or `IMG_1.NEF.xmp`.
pub fn xmp_sidecar_for(frame: &Path) -> Option<PathBuf> {
    let mut candidates = vec![frame.with_extension("xmp"), frame.with_extension("XMP")];
    if let Some(name) = frame.file_name() {
        let mut full = name.to_os_string();
        full.push(".xmp");
        candidates.push(frame.with_file_name(full));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Result of importing the `.xmp` sidecars of a sequence.
#[derive(Clone, Debug, PartialEq)]
pub struct XmpImport {
    /// Number of frames that had a readable sidecar with at least one supported value.
    pub files_read: usize,
    /// `base` with the values of the first sidecar applied (and the master switch on).
    pub develop: DevelopConfig,
    /// Keyframes where exposure, white balance, tint or the master curve change along the
    /// sequence; empty when every sidecar says the same.
    pub keyframes: Vec<Keyframe>,
}

/// Largest difference between a sidecar's value and the one played back from the keyframes:
/// exposure in stops (Lightroom writes hundredths), then temperature and tint on our sliders
/// (its own steps are about 0.2 and 0.7 there).
const KEYFRAME_TOLERANCE: [f32; 3] = [0.01, 0.2, 0.35];

/// Positions in `found` (frame index and settings) that need a keyframe, ascending.
///
/// Starts with both ends and every change of the master curve, then adds the worst frame of
/// each stretch until playback, which is a smooth curve and not a line, meets every sidecar.
fn keyframe_positions(found: &[(usize, DevelopConfig)]) -> Vec<usize> {
    // Ramps need far fewer passes. Flicker can put the worst frame next to a keyframe every
    // time; halving the stretches as well then keeps the number of passes small.
    const PLAIN_PASSES: usize = 40;
    let mut pass = 0;
    let last = found.len() - 1;
    let curve = |i: usize| &found[i].1.curves.rgb;
    let mut keys: Vec<usize> = (0..=last)
        .filter(|&i| i == 0 || i == last || curve(i) != curve(i - 1) || curve(i) != curve(i + 1))
        .collect();
    let value = |i: usize| {
        let d = &found[i].1;
        [d.exposure, d.temperature, d.tint]
    };
    loop {
        let xs: Vec<f32> = keys.iter().map(|&i| found[i].0 as f32).collect();
        let columns: [_; 3] = std::array::from_fn(|c| {
            let ys: Vec<f32> = keys.iter().map(|&i| value(i)[c]).collect();
            let tangents = monotone_tangents(&xs, &ys);
            (ys, tangents)
        });
        // Error of playback at `i`, in tolerances.
        let error = |i: usize, seg: usize| {
            let want = value(i);
            (0..3)
                .map(|c| {
                    let (ys, tangents) = &columns[c];
                    (hermite(&xs, ys, tangents, seg, found[i].0 as f32) - want[c]).abs() / KEYFRAME_TOLERANCE[c]
                })
                .fold(0.0, f32::max)
        };
        let worst: Vec<usize> = keys
            .windows(2)
            .enumerate()
            .filter_map(|(seg, w)| {
                (w[0] + 1..w[1])
                    .map(|i| (i, error(i, seg)))
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .filter(|(_, e)| *e > 1.0)
            })
            .map(|(i, _)| i)
            .collect();
        if worst.is_empty() {
            return keys;
        }
        pass += 1;
        if pass > PLAIN_PASSES {
            let halves = worst.iter().map(|i| {
                let right = keys.partition_point(|k| k < i);
                (keys[right - 1] + keys[right]) / 2
            });
            let halves: Vec<usize> = halves.collect();
            keys.extend(halves);
        }
        keys.extend(worst);
        keys.sort_unstable();
        keys.dedup();
    }
}

/// Import the `.xmp` sidecars next to `frames`.
///
/// When all sidecars agree, their values become the global develop settings. When they
/// differ from frame to frame (a ramp prepared in another program), keyframes are created
/// on the first and last frame and wherever they are needed for every frame to get the values
/// of its own sidecar. Returns `Ok(None)` when no frame has a usable sidecar.
pub fn import_xmp_sequence(frames: &[PathBuf], base: &DevelopConfig) -> Result<Option<XmpImport>> {
    let mut found: Vec<(usize, DevelopConfig)> = Vec::new();
    for (idx, frame) in frames.iter().enumerate() {
        let Some(path) = xmp_sidecar_for(frame) else {
            continue;
        };
        let settings = read_xmp(&path)?;
        if settings.is_empty() {
            continue;
        }
        let mut develop = base.clone();
        settings.apply_to(&mut develop);
        found.push((idx, develop));
    }
    let Some((_, first)) = found.first() else {
        return Ok(None);
    };
    let mut develop = first.clone();
    develop.enabled = true;

    let keyed = |d: &DevelopConfig| (d.exposure, d.temperature, d.tint, d.curves.rgb.clone());
    let all_same = found.windows(2).all(|w| keyed(&w[0].1) == keyed(&w[1].1));
    let keyframes = if all_same {
        Vec::new()
    } else {
        keyframe_positions(&found)
            .into_iter()
            .map(|pos| Keyframe::capture(&frame_key(&frames[found[pos].0]), &found[pos].1))
            .collect()
    };
    Ok(Some(XmpImport {
        files_read: found.len(),
        develop,
        keyframes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::develop::ToneCurves;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tlstack_test_sidecar_{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample() -> Sidecar {
        Sidecar {
            masks: sample_masks(),
            crop: Crop::default(),
            develop: DevelopConfig {
                enabled: true,
                temperature: 12.5,
                tint: -4.0,
                exposure: 0.35,
                contrast: 18.0,
                highlights: -40.0,
                shadows: 25.0,
                whites: 5.0,
                blacks: -8.0,
                texture: 10.0,
                clarity: 15.0,
                dehaze: 35.0,
                stretch: 48.0,
                sky_black: 50.0,
                sky_level: 0.0040512,
                deblur: 30.0,
                vibrance: 20.0,
                saturation: -5.0,
                curves: ToneCurves {
                    rgb: CurvePoints(vec![[0.0, 0.0], [0.25, 0.2], [0.75, 0.82], [1.0, 1.0]]),
                    red: CurvePoints::default(),
                    green: CurvePoints(vec![[0.0, 0.02], [1.0, 0.98]]),
                    blue: CurvePoints(vec![[0.0, 0.0], [0.5, 0.55], [1.0, 1.0]]),
                },
            },
            keyframes: KeyframeConfig {
                exif_compensation: true,
                keyframes: vec![
                    Keyframe {
                        frame: "DSC_0001.NEF".into(),
                        exposure: 0.0,
                        temperature: 10.0,
                        tint: 0.0,
                        curve: None,
                    },
                    Keyframe {
                        frame: "Akşam & \"gece\" <son>.NEF".into(),
                        exposure: 1.3333334,
                        temperature: -22.0,
                        tint: 6.5,
                        curve: Some(CurvePoints(vec![[0.0, 0.0], [0.4, 0.6], [1.0, 1.0]])),
                    },
                ],
            },
        }
    }

    #[test]
    fn tlstack_xml_round_trips_every_setting() {
        let side = sample();
        let xml = side.to_xml_string().unwrap();
        assert!(xml.starts_with("<?xml"));
        assert!(xml.contains("<tlstack version=\"1\">"));
        assert_eq!(Sidecar::from_xml_str(&xml).unwrap(), side);
        // A second generation is byte-identical: nothing drifts on repeated saves.
        assert_eq!(Sidecar::from_xml_str(&xml).unwrap().to_xml_string().unwrap(), xml);
        // Defaults round-trip as well.
        let empty = Sidecar::default();
        assert_eq!(Sidecar::from_xml_str(&empty.to_xml_string().unwrap()).unwrap(), empty);
    }

    fn sample_masks() -> MaskStack {
        let mut brush = BrushMask::for_frame(3000, 2000);
        brush.stroke((0.2, 0.3), (0.7, 0.6), 0.07, 0.8, false);
        let mut masks = MaskStack::default();
        masks.add(MaskShape::Radial(RadialMask {
            cx: 0.31,
            cy: 0.62,
            rx: 0.4,
            ry: 0.15,
            angle_deg: -25.5,
        }));
        masks.add(MaskShape::Brush(brush));
        masks.add(MaskShape::Sky);
        masks.add(MaskShape::Foreground);
        masks.layers[0].name = "Milky Way <core> & \"dust\"".into();
        masks.layers[0].adjust = LocalAdjust {
            exposure: 0.35,
            contrast: 22.0,
            temperature: -8.0,
            tint: 4.5,
            saturation: 30.0,
        };
        masks.layers[1].opacity = 0.65;
        masks.layers[1].adjust.exposure = -0.5;
        masks.layers[2].invert = true;
        masks.layers[2].feather = 80.0;
        masks.layers[3].enabled = false;
        masks
    }

    #[test]
    fn the_crop_survives_a_round_trip_and_damage() {
        let rect = CropRect { x: 0.1, y: 0.2, w: 0.5, h: 0.4 };
        for crop in [
            Crop { rect: Some(rect), ratio: CropRatio::Fixed(16, 9) },
            Crop { rect: Some(rect), ratio: CropRatio::Original },
            Crop { rect: None, ratio: CropRatio::Fixed(4, 5) },
        ] {
            let side = Sidecar { crop, ..Default::default() };
            assert_eq!(Sidecar::from_xml_str(&side.to_xml_string().unwrap()).unwrap(), side);
        }
        assert!(!Sidecar::default().to_xml_string().unwrap().contains("<crop"));

        let read = |a: &str| Sidecar::from_xml_str(&format!("<tlstack version=\"1\"><crop {a}/></tlstack>")).unwrap().crop;
        assert_eq!(read(r#"x="NaN" y="0" width="1" height="1""#).rect, None);
        assert_eq!(read(r#"x="0.1" y="0" width="0.5""#).rect, None);
        assert_eq!(
            read(r#"x="0.5" y="0" width="0.9" height="1" ratio="7:0""#),
            Crop { rect: Some(CropRect { x: 0.5, y: 0.0, w: 0.5, h: 1.0 }), ratio: CropRatio::Free }
        );
    }

    #[test]
    fn mask_layers_round_trip_through_the_sidecar() {
        let side = Sidecar {
            masks: sample_masks(),
            ..Default::default()
        };
        let text = side.to_xml_string().unwrap();
        assert!(text.contains("kind=\"brush\"") && text.contains("<brush width=\"768\" height=\"512\">"));
        let back = Sidecar::from_xml_str(&text).unwrap();
        assert_eq!(back, side);
        assert_eq!(back.masks.layers[0].name, "Milky Way <core> & \"dust\"");

        // The master switch is stored too.
        let mut off = side.clone();
        off.masks.enabled = false;
        assert!(!Sidecar::from_xml_str(&off.to_xml_string().unwrap()).unwrap().masks.enabled);

        // A v0.4.0 sidecar has no <masks>: it loads with the default (on, no layers).
        let old = "<tlstack version=\"1\"><develop enabled=\"true\" exposure=\"0.5\"/>\
                   <keyframes exifCompensation=\"true\"/></tlstack>";
        let loaded = Sidecar::from_xml_str(old).unwrap();
        assert_eq!(loaded.masks, MaskStack::default());
        assert!(loaded.develop.enabled && loaded.keyframes.exif_compensation);

        // Damaged or unknown layers are dropped; the others survive.
        let odd = "<tlstack version=\"1\"><masks>\
                   <layer name=\"a\" kind=\"hologram\" exposure=\"1\"/>\
                   <layer name=\"b\" kind=\"brush\"><brush width=\"4\" height=\"4\">1*3</brush></layer>\
                   <layer name=\"c\" kind=\"brush\"/>\
                   <layer name=\"d\" kind=\"sky\" exposure=\"1\" opacity=\"7\"/>\
                   <layer name=\"e\" kind=\"brush\"><brush width=\"2\" height=\"2\">0 255*2 9</brush></layer>\
                   </masks></tlstack>";
        let loaded = Sidecar::from_xml_str(odd).unwrap();
        let names: Vec<&str> = loaded.masks.layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["d", "e"]);
        assert_eq!(loaded.masks.layers[0].opacity, 1.0);
        match &loaded.masks.layers[1].shape {
            MaskShape::Brush(b) => assert_eq!(b.data(), &[0, 255, 255, 9]),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn tlstack_xml_tolerates_missing_and_unknown_content() {
        let text = r#"<?xml version="1.0"?>
<tlstack version="7" futureAttr="x">
  <develop enabled="true" exposure="0.5" futureSlider="30"/>
  <futureElement><point x="0.5" y="0.5"/></futureElement>
  <keyframes>
    <keyframe frame="a.tif" exposure="oops"/>
    <keyframe exposure="1"/>
  </keyframes>
</tlstack>"#;
        let side = Sidecar::from_xml_str(text).unwrap();
        assert!(side.develop.enabled);
        assert_eq!(side.develop.exposure, 0.5);
        assert_eq!(side.develop.contrast, 0.0);
        assert!(side.develop.curves.is_identity());
        assert!(!side.keyframes.exif_compensation);
        // The keyframe without a frame name is dropped; a bad number falls back to 0.
        assert_eq!(side.keyframes.keyframes.len(), 1);
        assert_eq!(side.keyframes.keyframes[0].exposure, 0.0);

        assert!(Sidecar::from_xml_str("<other/>").is_err());
        assert!(Sidecar::from_xml_str("<tlstack><develop></tlstack>").is_err());
        assert!(Sidecar::from_xml_str("not xml at all").is_err());
    }

    #[test]
    fn save_and_load_next_to_the_frames_without_touching_them() {
        let dir = temp_dir("save_load");
        let frame = dir.join("DSC_0001.NEF");
        std::fs::write(&frame, b"raw bytes that must never change").unwrap();
        let before = (
            std::fs::read(&frame).unwrap(),
            std::fs::metadata(&frame).unwrap().modified().unwrap(),
        );

        assert_eq!(Sidecar::load_for_dir(&dir).unwrap(), None);
        let side = sample();
        let written = side.save_for_dir(&dir).unwrap();
        assert_eq!(written, dir.join(SIDECAR_FILE_NAME));
        assert_eq!(Sidecar::load_for_dir(&dir).unwrap(), Some(side.clone()));
        // Overwriting an existing sidecar works and leaves no temporary file behind.
        side.save_for_dir(&dir).unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["DSC_0001.NEF".to_string(), SIDECAR_FILE_NAME.to_string()]);

        // A sidecar can never be written over a frame or an .xmp.
        for bad in ["DSC_0001.NEF", "DSC_0001.xmp", "frame.tif", "frame.jpg", "noext"] {
            assert!(side.save(&dir.join(bad)).is_err(), "{bad} must be refused");
        }
        let after = (
            std::fs::read(&frame).unwrap(),
            std::fs::metadata(&frame).unwrap().modified().unwrap(),
        );
        assert_eq!(before, after);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Lightroom Classic style: scalar values as attributes, curves as rdf:Seq elements.
    const XMP_ATTRIBUTES: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="Adobe XMP Core 7.0-c000 1.000000, 0000/00/00-00:00:00">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
   xmp:Rating="3"
   crs:Version="15.4"
   crs:ProcessVersion="11.0"
   crs:WhiteBalance="Custom"
   crs:Temperature="3850"
   crs:Tint="+12"
   crs:Exposure2012="+0.65"
   crs:Contrast2012="+10"
   crs:ToneCurveName2012="Custom"
   crs:HasSettings="True">
   <crs:ToneCurvePV2012>
    <rdf:Seq>
     <rdf:li>0, 0</rdf:li>
     <rdf:li>64, 51</rdf:li>
     <rdf:li>191, 204</rdf:li>
     <rdf:li>255, 255</rdf:li>
    </rdf:Seq>
   </crs:ToneCurvePV2012>
   <crs:ToneCurvePV2012Red>
    <rdf:Seq>
     <rdf:li>0, 0</rdf:li>
     <rdf:li>255, 255</rdf:li>
    </rdf:Seq>
   </crs:ToneCurvePV2012Red>
   <crs:ToneCurvePV2012Blue>
    <rdf:Seq>
     <rdf:li>0, 10</rdf:li>
     <rdf:li>255, 245</rdf:li>
    </rdf:Seq>
   </crs:ToneCurvePV2012Blue>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
"#;

    /// Same content with scalars written as child elements (the other legal RDF form).
    const XMP_ELEMENTS: &str = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/">
   <crs:WhiteBalance>Custom</crs:WhiteBalance>
   <crs:Temperature>3850</crs:Temperature>
   <crs:Tint>+12</crs:Tint>
   <crs:Exposure2012>+0.65</crs:Exposure2012>
   <crs:ToneCurvePV2012>
    <rdf:Seq>
     <rdf:li>0, 0</rdf:li>
     <rdf:li>64, 51</rdf:li>
     <rdf:li>191, 204</rdf:li>
     <rdf:li>255, 255</rdf:li>
    </rdf:Seq>
   </crs:ToneCurvePV2012>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

    #[test]
    fn xmp_white_balance_exposure_and_curves_are_read_in_both_forms() {
        let a = parse_xmp(XMP_ATTRIBUTES).unwrap();
        assert_eq!(a.white_balance.as_deref(), Some("Custom"));
        assert_eq!(a.temperature_k, Some(3850.0));
        assert_eq!(a.tint, Some(12.0));
        assert_eq!(a.exposure, Some(0.65));
        let rgb = a.curve_rgb.clone().unwrap();
        assert_eq!(rgb.0.len(), 4);
        assert!((rgb.0[1][0] - 64.0 / 255.0).abs() < 1e-6 && (rgb.0[1][1] - 51.0 / 255.0).abs() < 1e-6);
        assert!(a.curve_red.as_ref().unwrap().is_identity());
        assert!(a.curve_green.is_none());
        assert!((a.curve_blue.as_ref().unwrap().0[0][1] - 10.0 / 255.0).abs() < 1e-6);

        let b = parse_xmp(XMP_ELEMENTS).unwrap();
        assert_eq!(
            (b.white_balance, b.temperature_k, b.tint, b.exposure, b.curve_rgb),
            (a.white_balance.clone(), a.temperature_k, a.tint, a.exposure, a.curve_rgb.clone())
        );

        // Onto develop settings: exposure and curves directly, white balance approximately.
        let mut develop = DevelopConfig {
            contrast: 33.0,
            ..Default::default()
        };
        a.apply_to(&mut develop);
        assert_eq!(develop.exposure, 0.65);
        assert_eq!(develop.curves.rgb, rgb);
        assert_eq!(develop.contrast, 33.0, "settings the sidecar does not carry are kept");
        assert!(develop.temperature < -40.0, "3850 K is cooler than the 5500 K reference");
        assert!((develop.tint - 8.0).abs() < 1e-4);

        // "As Shot" means no white balance change, whatever Kelvin figure is stored.
        let as_shot = parse_xmp(&XMP_ATTRIBUTES.replace("\"Custom\"", "\"As Shot\"")).unwrap();
        assert_eq!((as_shot.develop_temperature(), as_shot.develop_tint()), (Some(0.0), Some(0.0)));
        // A sidecar with nothing we understand, and one that is not XML.
        assert!(parse_xmp("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"></x:xmpmeta>").unwrap().is_empty());
        assert!(parse_xmp("<a><b></a>").is_err());
    }

    #[test]
    fn xmp_sequence_import_is_read_only_and_builds_keyframes_for_a_ramp() {
        let dir = temp_dir("xmp_import");
        let exposures = [0.0f32, 0.25, 0.5, 0.75, 1.0, 1.0, 1.0];
        let mut frames = Vec::new();
        for (i, ev) in exposures.iter().enumerate() {
            let frame = dir.join(format!("DSC_{:04}.NEF", i + 1));
            std::fs::write(&frame, b"raw").unwrap();
            // Mix both naming conventions.
            let xmp = if i % 2 == 0 {
                frame.with_extension("xmp")
            } else {
                dir.join(format!("DSC_{:04}.NEF.xmp", i + 1))
            };
            std::fs::write(&xmp, XMP_ATTRIBUTES.replace("\"+0.65\"", &format!("\"{ev:+.2}\""))).unwrap();
            frames.push(frame);
        }
        // One frame without a sidecar must not break the import.
        let extra = dir.join("DSC_0099.NEF");
        std::fs::write(&extra, b"raw").unwrap();
        frames.push(extra);

        let snapshot = |dir: &Path| -> Vec<(String, Vec<u8>, std::time::SystemTime)> {
            let mut all: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| {
                    let e = e.unwrap();
                    (
                        e.file_name().to_string_lossy().into_owned(),
                        std::fs::read(e.path()).unwrap(),
                        e.metadata().unwrap().modified().unwrap(),
                    )
                })
                .collect();
            all.sort_by(|a, b| a.0.cmp(&b.0));
            all
        };
        let before = snapshot(&dir);

        let import = import_xmp_sequence(&frames, &DevelopConfig::default()).unwrap().unwrap();
        assert_eq!(import.files_read, 7);
        assert!(import.develop.enabled);
        assert_eq!(import.develop.exposure, 0.0);
        assert!(!import.develop.curves.rgb.is_identity());
        // Start, the knee at frame 5 and the end; frame 4 keeps the smooth playback curve from
        // rounding the ramp off before the knee.
        let keyed: Vec<(&str, f32)> = import.keyframes.iter().map(|k| (k.frame.as_str(), k.exposure)).collect();
        assert_eq!(
            keyed,
            vec![("DSC_0001.NEF", 0.0), ("DSC_0004.NEF", 0.75), ("DSC_0005.NEF", 1.0), ("DSC_0007.NEF", 1.0)]
        );

        // Source frames and sidecars: same files, same bytes, same timestamps.
        assert!(before == snapshot(&dir), "import must not create, change or touch any file");

        // Identical sidecars give global settings and no keyframes; none at all gives None.
        let same = import_xmp_sequence(&frames[4..7], &DevelopConfig::default()).unwrap().unwrap();
        assert_eq!((same.files_read, same.keyframes.len(), same.develop.exposure), (3, 0, 1.0));
        assert_eq!(import_xmp_sequence(&frames[7..], &DevelopConfig::default()).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn xmp_import_with_gaps_weights_by_frame_distance_and_names_a_bad_file() {
        let dir = temp_dir("xmp_sparse");
        let frames: Vec<PathBuf> = (0..91)
            .map(|i| {
                let f = dir.join(format!("IMG_{i:04}.CR3"));
                std::fs::write(&f, b"raw").unwrap();
                f
            })
            .collect();
        let write = |i: usize, ev: f32| {
            let xmp = frames[i].with_extension("xmp");
            std::fs::write(&xmp, XMP_ATTRIBUTES.replace("\"+0.65\"", &format!("\"{ev:+.2}\""))).unwrap();
            xmp
        };
        // Sidecars on frames 0, 10 and 90 only. 0.5 is the midpoint of the values but far off
        // the straight line through the frames (0.11 at frame 10): the knee must be kept.
        write(0, 0.0);
        write(10, 0.5);
        write(90, 1.0);
        let import = import_xmp_sequence(&frames, &DevelopConfig::default()).unwrap().unwrap();
        let keyed: Vec<(&str, f32)> = import.keyframes.iter().map(|k| (k.frame.as_str(), k.exposure)).collect();
        assert_eq!(keyed, vec![("IMG_0000.CR3", 0.0), ("IMG_0010.CR3", 0.5), ("IMG_0090.CR3", 1.0)]);

        // On the line by frame distance (10/90 of the way): the middle sidecar is redundant.
        write(10, 1.0 / 9.0);
        let import = import_xmp_sequence(&frames, &DevelopConfig::default()).unwrap().unwrap();
        assert_eq!(import.keyframes.len(), 2);

        // A broken sidecar fails the import and the error says which file it was.
        let bad = frames[10].with_extension("xmp");
        std::fs::write(&bad, b"<x:xmpmeta><rdf:RDF></x:xmpmeta>").unwrap();
        let err = import_xmp_sequence(&frames, &DevelopConfig::default()).unwrap_err().to_string();
        assert!(err.contains("IMG_0010.xmp"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// Import a sequence whose sidecars hold `values` (exposure, Kelvin, tint) and check that
    /// playback gives every frame what its own sidecar says. Returns the number of keyframes.
    fn assert_import_plays_back(name: &str, values: &[Option<(f32, f32, f32)>]) -> usize {
        let dir = temp_dir(name);
        let mut frames = Vec::new();
        for (i, value) in values.iter().enumerate() {
            let frame = dir.join(format!("A_{i:04}.NEF"));
            std::fs::write(&frame, b"raw").unwrap();
            if let Some((ev, kelvin, tint)) = value {
                let text = XMP_ATTRIBUTES
                    .replace("\"+0.65\"", &format!("\"{ev:+.2}\""))
                    .replace("\"3850\"", &format!("\"{kelvin:.0}\""))
                    .replace("\"+12\"", &format!("\"{tint:+.0}\""));
                std::fs::write(frame.with_extension("xmp"), text).unwrap();
            }
            frames.push(frame);
        }
        let base = DevelopConfig::default();
        let import = import_xmp_sequence(&frames, &base).unwrap().unwrap();
        let count = import.keyframes.len();
        let config = KeyframeConfig {
            exif_compensation: false,
            keyframes: import.keyframes,
        };
        let resolved = config.resolve(&frames);
        for (i, frame) in frames.iter().enumerate().filter(|(i, _)| values[*i].is_some()) {
            let mut want = base.clone();
            read_xmp(&frame.with_extension("xmp")).unwrap().apply_to(&mut want);
            let got = resolved.develop_for(&import.develop, i);
            assert!(
                (got.exposure - want.exposure).abs() < 0.0101
                    && (got.temperature - want.temperature).abs() < 0.201
                    && (got.tint - want.tint).abs() < 0.351,
                "{name}, frame {i}: got {:?}, sidecar says {:?}",
                (got.exposure, got.temperature, got.tint),
                (want.exposure, want.temperature, want.tint)
            );
            assert_eq!(got.curves.rgb, want.curves.rgb, "{name}, frame {i}");
        }
        let _ = std::fs::remove_dir_all(&dir);
        count
    }

    #[test]
    fn imported_ramps_play_back_as_the_sidecars_say() {
        use std::f32::consts::PI;
        let ev = |v: f32| Some((v, 5000.0, 0.0));
        // Every step of a slow ramp is small; only the whole of it is not.
        let smooth: Vec<_> = (0..100).map(|i| ev(1.0 - (2.0 * PI * i as f32 / 99.0).cos())).collect();
        let keys = assert_import_plays_back("ramp_smooth", &smooth);
        assert!((3..=30).contains(&keys), "{keys} keyframes for a smooth ramp");

        let triangle: Vec<_> = (0..101).map(|i| ev(2.0 - (i as f32 - 50.0).abs() / 25.0)).collect();
        let keys = assert_import_plays_back("ramp_triangle", &triangle);
        assert!((3..=30).contains(&keys), "{keys} keyframes for a triangle");

        let step: Vec<_> = (0..60).map(|i| ev(if i < 30 { 0.0 } else { 1.5 })).collect();
        assert_eq!(assert_import_plays_back("ramp_step", &step), 4);

        let straight: Vec<_> = (0..100).map(|i| ev(i as f32 * 0.02)).collect();
        assert_eq!(assert_import_plays_back("ramp_straight", &straight), 2);

        // White balance moves on its own, exposure stays; every third frame has no sidecar.
        let colour: Vec<_> = (0..120)
            .map(|i| {
                let s = (PI * i as f32 / 119.0).sin();
                (i % 3 != 1).then_some((0.5, 5200.0 - 1700.0 * s, 20.0 * s))
            })
            .collect();
        let keys = assert_import_plays_back("ramp_colour", &colour);
        assert!((3..=60).contains(&keys), "{keys} keyframes for a colour ramp");
    }

    #[test]
    fn flicker_over_a_long_sequence_is_reduced_quickly() {
        let found: Vec<(usize, DevelopConfig)> = (0..5000)
            .map(|i| {
                let exposure = if i % 2 == 0 { 0.0 } else { 0.03 };
                (i, DevelopConfig { exposure, ..Default::default() })
            })
            .collect();
        let start = std::time::Instant::now();
        let keys = keyframe_positions(&found);
        eprintln!("{} keyframes in {:?}", keys.len(), start.elapsed());
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
        assert_eq!((keys[0], *keys.last().unwrap()), (0, 4999));
        // Each value differs from both neighbours, so nearly every frame is needed.
        assert!(keys.len() > 4000);
        // One or two sidecars leave nothing to reduce.
        assert_eq!(keyframe_positions(&found[..1]), vec![0]);
        assert_eq!(keyframe_positions(&found[..2]), vec![0, 1]);
    }

    #[test]
    fn unusable_xmp_values_and_cut_off_files_are_not_imported() {
        for bad in ["NaN", "inf", "-inf", "", "abc"] {
            let text = XMP_ATTRIBUTES.replace("\"+0.65\"", &format!("\"{bad}\""));
            assert_eq!(parse_xmp(&text).unwrap().exposure, None, "{bad}");
        }
        for end in ["</rdf:Description>", "</crs:ToneCurvePV2012>", "</rdf:RDF>"] {
            let cut = XMP_ATTRIBUTES.find(end).unwrap();
            assert!(parse_xmp(&XMP_ATTRIBUTES[..cut]).is_err(), "cut before {end}");
        }
    }

    /// A profile (`crs:Look`) carries settings of its own; they are not the photo's.
    #[test]
    fn xmp_settings_nested_in_a_look_are_ignored() {
        let curve = |tag: &str, y: u32| {
            format!("<crs:{tag}><rdf:Seq><rdf:li>0, {y}</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq></crs:{tag}>")
        };
        let nested_values = r#"crs:Exposure2012="-3.00" crs:Temperature="9000" crs:Tint="-40" crs:WhiteBalance="Daylight""#;
        let nested_elements = "<crs:Exposure2012>-3.00</crs:Exposure2012><crs:Temperature>9000</crs:Temperature>";
        let curves = curve("ToneCurvePV2012", 90) + &curve("ToneCurvePV2012Red", 90);
        let looks = [
            format!(
                r#"<crs:Look><rdf:Description crs:Name="Adobe Color"><crs:Parameters><rdf:Description {nested_values}>{curves}</rdf:Description></crs:Parameters></rdf:Description></crs:Look>"#
            ),
            format!(
                r#"<crs:Look rdf:parseType="Resource"><crs:Parameters rdf:parseType="Resource">{nested_elements}{curves}</crs:Parameters></crs:Look>"#
            ),
            format!("<crs:Look {nested_values}/>"),
        ];
        let packet = |attrs: &str, body: &str| {
            format!(
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="r" xmlns:crs="c"><rdf:Description rdf:about="" {attrs}>{body}</rdf:Description></rdf:RDF></x:xmpmeta>"#
            )
        };
        let own_attrs = r#"crs:WhiteBalance="Custom" crs:Temperature="4000" crs:Exposure2012="+1.00""#;
        let own_elements = "<crs:WhiteBalance>Custom</crs:WhiteBalance><crs:Temperature>4000</crs:Temperature>\
                            <crs:Exposure2012>+1.00</crs:Exposure2012>";
        let own_curve = curve("ToneCurvePV2012", 10);
        for look in &looks {
            for text in [
                packet(own_attrs, &format!("{look}{own_curve}")),
                packet(own_attrs, &format!("{own_curve}{look}")),
                packet("", &format!("{look}{own_elements}{own_curve}")),
                packet("", &format!("{own_elements}{own_curve}{look}")),
            ] {
                let got = parse_xmp(&text).unwrap();
                assert_eq!((got.exposure, got.temperature_k), (Some(1.0), Some(4000.0)), "{text}");
                assert_eq!(got.white_balance.as_deref(), Some("Custom"), "{text}");
                assert!((got.curve_rgb.unwrap().0[0][1] - 10.0 / 255.0).abs() < 1e-6, "{text}");
                // Only the profile has these: the photo's own value stays unset.
                assert_eq!((got.tint, got.curve_red), (None, None), "{text}");
            }
            assert!(parse_xmp(&packet("", look)).unwrap().is_empty());
        }

        // Settings may be split over several blocks, self-closing or not, without a wrapper.
        let split = r#"<rdf:RDF xmlns:rdf="r" xmlns:crs="c"><rdf:Description crs:Exposure2012="+1.00"/>
            <rdf:Description><crs:Tint>+5</crs:Tint></rdf:Description></rdf:RDF>"#;
        let got = parse_xmp(split).unwrap();
        assert_eq!((got.exposure, got.tint), (Some(1.0), Some(5.0)));
    }
}
