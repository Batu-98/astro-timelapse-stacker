//! Warped frames of a single image stack, kept in RAM or in a temporary file, and their
//! combination block by block.
//!
//! Every sample is a `u16`. 0 means "this frame has no sample here", so a black sample is stored
//! as 1. The combination uses whole numbers only: RAM, file, CPU and GPU give the same result.

use crate::align::StarTransform;
use crate::compute::install_or_run;
use crate::error::{Result, TlError};
use crate::image_buf::{float_to_u16, LinearImage, SkyMask};
use crate::stack::{estimate_sky_median_rgb, GroundMode, StackMode, StackParams};
use crate::warp::sample_warped_sky;
use rayon::prelude::*;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Samples combined at once. Cancel is checked between blocks.
const COMBINE_BLOCK_BYTES: usize = 64 << 20;
/// Samples converted at once when reading and writing the file.
const IO_CHUNK: usize = 1 << 20;
/// Mask values at or below this are ground, see [`crate::stack::stack_window`].
const GROUND_ALPHA: f32 = 0.001;
/// Mask values at or above this are sky.
const SKY_ALPHA: f32 = 0.999;

/// [`StackParams`] as whole numbers, shared with the shader.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CombineRule {
    pub(crate) mode: StackMode,
    pub(crate) bright_guard_n2: bool,
    /// `kappa * 1.4826 / 2` in steps of 1/1024.
    pub(crate) factor: u32,
    /// Smallest rejection limit, in half steps.
    pub(crate) min_limit: u32,
}

impl CombineRule {
    pub(crate) fn new(params: &StackParams) -> Self {
        let kappa = match params.mode {
            StackMode::KappaSigma { kappa } => kappa.max(1.0) as f64,
            StackMode::Mean | StackMode::Median => 1.0,
        };
        Self {
            mode: params.mode,
            bright_guard_n2: params.bright_outlier_guard_n2
                && !matches!(params.mode, StackMode::Mean),
            factor: (kappa * 1.4826 / 2.0 * 1024.0).round() as u32,
            min_limit: (kappa * 0.002 * 65535.0 * 2.0) as u32,
        }
    }

    /// Largest allowed distance from the median in half steps, for four times the MAD.
    fn limit(&self, mad4: u32) -> u32 {
        (mad4.saturating_mul(self.factor) >> 10).max(self.min_limit)
    }
}

fn rounded_mean(sum: u64, count: usize) -> u16 {
    let count = count as u64;
    ((2 * sum + count) / (2 * count)) as u16
}

/// Combine the samples of one pixel channel (at least one), like `stack::combine_samples`.
pub(crate) fn combine_u16(vals: &mut [u16], rule: &CombineRule) -> u16 {
    let n = vals.len();
    let total = |vals: &[u16]| vals.iter().map(|&v| v as u64).sum::<u64>();
    if n == 2 && rule.bright_guard_n2 {
        let (lo, hi) = (vals[0].min(vals[1]), vals[0].max(vals[1]));
        // hi > lo * 2.2 + 0.035 of full scale
        if hi as u32 * 10 > lo as u32 * 22 + 22_937 {
            return lo;
        }
    }
    if n <= 2 || matches!(rule.mode, StackMode::Mean) {
        return rounded_mean(total(vals), n);
    }

    vals.sort_unstable();
    // Twice the median, so that it stays a whole number.
    let med2 = vals[(n - 1) / 2] as u32 + vals[n / 2] as u32;
    if matches!(rule.mode, StackMode::Median) {
        return med2.div_ceil(2) as u16;
    }
    let dev = |v: u16| (2 * v as u32).abs_diff(med2);

    // Walk outward from the median: the deviations come in rising order.
    let (mut below, mut above) = (n.div_ceil(2), n.div_ceil(2));
    let mut middle = [0u32; 2];
    for i in 0..=n / 2 {
        let next_above = vals.get(above).map(|&v| dev(v));
        let next_below = below.checked_sub(1).map(|b| dev(vals[b]));
        let d = match (next_below, next_above) {
            (Some(b), Some(a)) if a < b => {
                above += 1;
                a
            }
            (Some(b), _) => {
                below -= 1;
                b
            }
            (None, a) => {
                above += 1;
                a.unwrap_or(0)
            }
        };
        if i == (n - 1) / 2 {
            middle[0] = d;
        }
        if i == n / 2 {
            middle[1] = d;
        }
    }
    let limit = rule.limit(middle[0] + middle[1]);
    let from = vals.partition_point(|&v| (2 * v as u32).saturating_add(limit) < med2);
    let to = vals.partition_point(|&v| 2 * v as u32 <= med2.saturating_add(limit));
    if from >= to {
        return med2.div_ceil(2) as u16;
    }
    rounded_mean(total(&vals[from..to]), to - from)
}

/// Combines blocks of samples. `samples` holds frame after frame, `out.len()` samples each;
/// a sample no frame has becomes 0.
pub(crate) trait BandCombiner: Send {
    fn combine(&mut self, samples: &[u16], frames: usize, rule: &CombineRule, out: &mut [u16]);
}

pub(crate) struct CpuCombiner;

impl BandCombiner for CpuCombiner {
    fn combine(&mut self, samples: &[u16], frames: usize, rule: &CombineRule, out: &mut [u16]) {
        const TILE: usize = 256;
        let len = out.len();
        out.par_chunks_mut(TILE).enumerate().for_each_init(
            || (vec![0u16; TILE * frames], Vec::with_capacity(frames)),
            |(tile, vals), (t, out)| {
                // Turn the tile around first: reading across all frames per sample is slow.
                for k in 0..frames {
                    let src = &samples[k * len + t * TILE..][..out.len()];
                    for (i, &v) in src.iter().enumerate() {
                        tile[i * frames + k] = v;
                    }
                }
                for (dst, column) in out.iter_mut().zip(tile.chunks_exact(frames)) {
                    vals.clear();
                    vals.extend(column.iter().filter(|&&v| v != 0));
                    *dst = if vals.is_empty() { 0 } else { combine_u16(vals, rule) };
                }
            },
        );
    }
}

/// What a stored frame holds: one sky or ground sample per pixel, then the ground samples of the
/// pixels in the soft edge of the mask, which need both.
pub(crate) struct StoreLayout<'a> {
    width: u32,
    height: u32,
    mask: Option<&'a SkyMask>,
    /// Pixels in the soft edge, in raster order.
    edge: Vec<u32>,
    stack_ground: bool,
}

impl<'a> StoreLayout<'a> {
    pub(crate) fn new(
        width: u32,
        height: u32,
        mask: Option<&'a SkyMask>,
        ground: GroundMode,
    ) -> Self {
        let mask = mask.filter(|m| ground != GroundMode::AllSky && !m.is_all_sky());
        let edge = mask.map_or_else(Vec::new, |m| {
            (0..m.alpha.len() as u32)
                .filter(|&i| {
                    let a = m.alpha[i as usize];
                    a > GROUND_ALPHA && a < SKY_ALPHA
                })
                .collect()
        });
        Self {
            width,
            height,
            mask,
            edge,
            stack_ground: ground == GroundMode::WindowStack,
        }
    }

    /// Samples in the image part of a frame.
    fn image_len(&self) -> usize {
        self.width as usize * self.height as usize * 3
    }

    fn frame_len(&self) -> usize {
        let edge = if self.stack_ground { self.edge.len() } else { 0 };
        self.image_len() + edge * 3
    }

    /// Size of `frames` stored frames.
    pub(crate) fn bytes(&self, frames: usize) -> u64 {
        2 * self.frame_len() as u64 * frames as u64
    }

    /// Median sky color, for matching the brightness of a frame to the reference.
    pub(crate) fn sky_median(&self, img: &LinearImage) -> [f32; 3] {
        estimate_sky_median_rgb(img, self.mask)
    }

    fn warp_into(
        &self,
        out: &mut [u16],
        img: &LinearImage,
        tf: &StarTransform,
        is_ref: bool,
        offset: [f32; 3],
    ) {
        let width = self.width as usize;
        let (image, edge) = out.split_at_mut(self.image_len());
        image
            .par_chunks_mut(width * 3)
            .enumerate()
            .for_each(|(y, row)| {
                for (x, px) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    let i = y * width + x;
                    if self.mask.is_some_and(|m| m.alpha[i] <= GROUND_ALPHA) {
                        for (dst, &v) in px.iter_mut().zip(&img.data[i * 3..]) {
                            *dst = if self.stack_ground { v.max(1) } else { 0 };
                        }
                        continue;
                    }
                    let (x, y) = (x as u32, y as u32);
                    let sample = if is_ref {
                        Some(img.get_rgb_f32(x, y))
                    } else {
                        sample_warped_sky(img, tf, x, y, self.mask)
                    };
                    for (c, dst) in px.iter_mut().enumerate() {
                        *dst = sample.map_or(0, |rgb| {
                            float_to_u16((rgb[c] + offset[c]).clamp(0.0, 1.0)).max(1)
                        });
                    }
                }
            });
        for (px, &i) in edge.as_chunks_mut::<3>().0.iter_mut().zip(&self.edge) {
            for (dst, &v) in px.iter_mut().zip(&img.data[i as usize * 3..]) {
                *dst = v.max(1);
            }
        }
    }

    /// Turn a combined frame into the image: fill gaps from the reference, blend the soft edge.
    fn finish(&self, mut combined: Vec<u16>, reference: &LinearImage) -> LinearImage {
        let ground = combined.split_off(self.image_len());
        combined
            .par_iter_mut()
            .zip(&reference.data)
            .for_each(|(v, &r)| {
                if *v == 0 {
                    *v = r;
                }
            });
        if let Some(mask) = self.mask {
            for (e, &i) in self.edge.iter().enumerate() {
                let i = i as usize;
                let a = mask.alpha[i];
                for c in 0..3 {
                    let ground = if self.stack_ground {
                        ground[e * 3 + c]
                    } else {
                        reference.data[i * 3 + c]
                    };
                    let sky = combined[i * 3 + c] as f32 / 65535.0;
                    let blend = sky * a + ground as f32 / 65535.0 * (1.0 - a);
                    combined[i * 3 + c] = float_to_u16(blend);
                }
            }
        }
        LinearImage {
            width: self.width,
            height: self.height,
            data: combined,
        }
    }
}

pub(crate) enum StorePlace<'a> {
    Ram,
    File { dir: &'a Path },
}

enum Storage {
    Ram(Vec<Vec<u16>>),
    File { spill: SpillFile, buf: Vec<u16> },
}

/// The warped frames of one single image stack.
pub(crate) struct FrameStore<'a> {
    layout: StoreLayout<'a>,
    storage: Storage,
    capacity: usize,
    frames: usize,
}

impl<'a> FrameStore<'a> {
    /// Room for up to `capacity` frames. A file takes its full size at once.
    pub(crate) fn new(
        layout: StoreLayout<'a>,
        capacity: usize,
        place: StorePlace,
    ) -> Result<Self> {
        let storage = match place {
            StorePlace::Ram => Storage::Ram(Vec::with_capacity(capacity)),
            StorePlace::File { dir } => Storage::File {
                spill: SpillFile::create(dir, layout.bytes(capacity)).map_err(TlError::TempFile)?,
                buf: vec![0; layout.frame_len()],
            },
        };
        Ok(Self {
            layout,
            storage,
            capacity,
            frames: 0,
        })
    }

    pub(crate) fn layout(&self) -> &StoreLayout<'a> {
        &self.layout
    }

    pub(crate) fn frames(&self) -> usize {
        self.frames
    }

    /// Warp a frame onto the reference and keep it. `offset` is added to its sky.
    pub(crate) fn push(
        &mut self,
        img: &LinearImage,
        tf: &StarTransform,
        is_ref: bool,
        offset: [f32; 3],
    ) -> Result<()> {
        assert!(self.frames < self.capacity, "more frames than announced");
        assert_eq!((img.width, img.height), (self.layout.width, self.layout.height));
        match &mut self.storage {
            Storage::Ram(frames) => {
                let mut buf = vec![0; self.layout.frame_len()];
                self.layout.warp_into(&mut buf, img, tf, is_ref, offset);
                frames.push(buf);
            }
            Storage::File { spill, buf } => {
                self.layout.warp_into(buf, img, tf, is_ref, offset);
                let mut file = spill.at(self.layout.bytes(self.frames))?;
                write_samples(&mut file, buf)?;
            }
        }
        self.frames += 1;
        Ok(())
    }

    /// Samples per frame handled in one part.
    fn band_len(&self, read_bytes: usize) -> usize {
        let len = self.layout.frame_len();
        match self.storage {
            Storage::Ram(_) => len,
            Storage::File { .. } => (read_bytes / 2 / self.frames.max(1)).clamp(1, len),
        }
    }

    /// Combine all frames, on the threads of `pool`. A file is read in parts of about
    /// `read_bytes`; `on_band` gets the number of each part and their total before it starts.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn combine(
        &self,
        reference: &LinearImage,
        params: &StackParams,
        read_bytes: usize,
        combiner: &mut dyn BandCombiner,
        cancel: Option<&AtomicBool>,
        pool: Option<&rayon::ThreadPool>,
        on_band: &mut dyn FnMut(usize, usize),
    ) -> Result<LinearImage> {
        let check = || match cancel {
            Some(flag) if flag.load(Ordering::Relaxed) => Err(TlError::Cancelled),
            _ => Ok(()),
        };
        let rule = CombineRule::new(params);
        let n = self.frames;
        let len = self.layout.frame_len();
        let band_len = self.band_len(read_bytes);
        let block_len = (COMBINE_BLOCK_BYTES / 2 / n.max(1)).max(1);
        let parts = len.div_ceil(band_len);
        let mut combined = vec![0u16; len];
        let mut band: Vec<u16> = Vec::new();
        let mut block: Vec<u16> = Vec::new();

        for (part, out) in combined.chunks_mut(band_len).enumerate() {
            on_band(part + 1, parts);
            let start = part * band_len;
            let this_len = out.len();
            if let Storage::File { spill, .. } = &self.storage {
                band.resize(n * this_len, 0);
                for (k, dst) in band.chunks_exact_mut(this_len).enumerate() {
                    check()?;
                    let mut file = spill.at(self.layout.bytes(k) + 2 * start as u64)?;
                    read_samples(&mut file, dst)?;
                }
            }
            for (b, out) in out.chunks_mut(block_len).enumerate() {
                check()?;
                let at = b * block_len;
                block.resize(n * out.len(), 0);
                install_or_run(pool, || {
                    block
                        .par_chunks_exact_mut(out.len())
                        .enumerate()
                        .for_each(|(k, dst)| {
                            let frame = match &self.storage {
                                Storage::Ram(frames) => &frames[k][start..],
                                Storage::File { .. } => &band[k * this_len..],
                            };
                            dst.copy_from_slice(&frame[at..][..dst.len()]);
                        });
                    combiner.combine(&block, n, &rule, out);
                });
            }
        }
        drop((band, block));
        Ok(install_or_run(pool, || self.layout.finish(combined, reference)))
    }
}

fn write_samples(out: &mut impl Write, samples: &[u16]) -> Result<()> {
    let mut bytes = Vec::with_capacity(2 * IO_CHUNK.min(samples.len()));
    for chunk in samples.chunks(IO_CHUNK) {
        bytes.clear();
        bytes.extend(chunk.iter().flat_map(|v| v.to_le_bytes()));
        out.write_all(&bytes).map_err(TlError::TempFile)?;
    }
    Ok(())
}

fn read_samples(input: &mut impl Read, samples: &mut [u16]) -> Result<()> {
    let mut bytes = vec![0u8; 2 * IO_CHUNK.min(samples.len())];
    for chunk in samples.chunks_mut(IO_CHUNK) {
        let bytes = &mut bytes[..2 * chunk.len()];
        input.read_exact(bytes).map_err(TlError::TempFile)?;
        for (v, b) in chunk.iter_mut().zip(bytes.as_chunks::<2>().0) {
            *v = u16::from_le_bytes(*b);
        }
    }
    Ok(())
}

/// A temporary file the system deletes when it is closed, also when the program is killed.
struct SpillFile {
    file: Option<File>,
    /// Folders made for it, innermost first.
    created: Vec<PathBuf>,
}

impl SpillFile {
    fn create(dir: &Path, bytes: u64) -> std::io::Result<Self> {
        let created = dir
            .ancestors()
            .take_while(|p| !p.as_os_str().is_empty() && !p.exists())
            .map(Path::to_path_buf)
            .collect();
        // From here on, dropping `spill` cleans up.
        let mut spill = Self {
            file: None,
            created,
        };
        std::fs::create_dir_all(dir)?;
        let file = open_self_deleting(dir)?;
        file.set_len(bytes)?;
        spill.file = Some(file);
        Ok(spill)
    }

    /// The file, positioned at `offset`.
    fn at(&self, offset: u64) -> Result<&File> {
        let mut file = self.file.as_ref().expect("open until dropped");
        file.seek(SeekFrom::Start(offset)).map_err(TlError::TempFile)?;
        Ok(file)
    }
}

impl Drop for SpillFile {
    fn drop(&mut self) {
        self.file = None;
        for dir in &self.created {
            // Fails when something else was saved there: then the folder stays.
            if std::fs::remove_dir(dir).is_err() {
                break;
            }
        }
    }
}

fn open_self_deleting(dir: &Path) -> std::io::Result<File> {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("tlstack_{}_{id}.tmp", std::process::id()));
    let mut options = File::options();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        options.share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
        options.open(path)
    }
    #[cfg(not(windows))]
    {
        let file = options.open(&path)?;
        // The open file keeps its data; the name is not needed.
        std::fs::remove_file(&path)?;
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stack::{combine_samples, stack_window};

    /// Small deterministic generator for test data.
    fn numbers(mut seed: u64) -> impl FnMut(u32) -> u32 {
        move |bound| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            ((seed >> 20) % bound as u64) as u32
        }
    }

    fn params(mode: StackMode, ground_mode: GroundMode) -> StackParams {
        StackParams {
            mode,
            ground_mode,
            match_reference: true, // as single images do
            ..Default::default()
        }
    }

    const KAPPA: StackMode = StackMode::KappaSigma { kappa: 2.5 };

    #[test]
    fn combine_u16_matches_float_combine() {
        for mode in [StackMode::Mean, StackMode::Median, KAPPA] {
            let mut next = numbers(9);
            for n in [1usize, 2, 3, 4, 33, 150] {
                let mut close = 0;
                for _ in 0..1000 {
                    let mut vals: Vec<u16> = (0..n).map(|_| 5700 + next(600) as u16).collect();
                    if n > 2 {
                        vals[0] = 60_000;
                    }
                    let mut floats: Vec<f32> = vals.iter().map(|&v| v as f32 / 65535.0).collect();
                    let want = combine_samples(&mut floats, mode, true, &mut Vec::new()) * 65535.0;
                    let got = combine_u16(&mut vals, &CombineRule::new(&params(mode, GroundMode::AllSky)));
                    close += usize::from((got as f32 - want).abs() <= 1.0);
                }
                // A sample exactly on the rejection limit may fall either way.
                let least = if mode == KAPPA { 990 } else { 1000 };
                assert!(close >= least, "{mode:?} n={n}: {close} of 1000 within 1");
            }
        }
        let guarded = CombineRule::new(&params(StackMode::Median, GroundMode::AllSky));
        assert_eq!(combine_u16(&mut [1000, 60_000], &guarded), 1000);
        assert_eq!(combine_u16(&mut [60_000, 1000], &guarded), 1000);
        assert_eq!(combine_u16(&mut [1000, 1001], &guarded), 1001);
    }

    #[test]
    fn black_samples_count_as_samples() {
        let mut img = LinearImage::new_zeroed(2, 1);
        let layout = StoreLayout::new(2, 1, None, GroundMode::AllSky);
        let mut store = FrameStore::new(layout, 3, StorePlace::Ram).unwrap();
        let reference = img.clone();
        store.push(&reference, &StarTransform::identity(), true, [0.0; 3]).unwrap();
        store.push(&reference, &StarTransform::identity(), false, [0.0; 3]).unwrap();
        img.data.fill(900);
        store.push(&img, &StarTransform::identity(), false, [0.0; 3]).unwrap();
        let out = combine(&store, &reference, &params(StackMode::Median, GroundMode::AllSky), 1 << 20);
        assert!(out.data.iter().all(|&v| v <= 1), "{:?}", out.data);
    }

    const W: u32 = 160;
    const H: u32 = 120;

    /// Smooth sky with stars and noise, moved and turned a little per frame.
    fn scene(k: usize) -> (LinearImage, StarTransform) {
        let mut img = LinearImage::new_zeroed(W, H);
        let (s, c) = (k as f64 * 0.01).sin_cos();
        let h = nalgebra::Matrix3::new(
            c, -s, k as f64 * 1.3, s, c, k as f64 * -0.7, 0.0, 0.0, 1.0,
        );
        let back = h.try_inverse().unwrap();
        let mut next = numbers(100 + k as u64);
        for y in 0..H {
            for x in 0..W {
                let p = back * nalgebra::Vector3::new(x as f64, y as f64, 1.0);
                let star = |sx: f64, sy: f64| {
                    30_000.0 * (-((p.x - sx).powi(2) + (p.y - sy).powi(2)) / 4.0).exp()
                };
                let sky = 4000.0 + 10.0 * p.x + star(40.0, 30.0) + star(110.0, 55.0);
                for ch in 0..3 {
                    let v = sky + 300.0 * ch as f64 + next(200) as f64;
                    img.data[((y * W + x) * 3 + ch) as usize] = v as u16;
                }
            }
        }
        let tf = StarTransform {
            homography: h,
            ..StarTransform::identity()
        };
        (img, tf)
    }

    /// Sky above, ground below, 20 rows of soft edge between them.
    fn soft_mask() -> SkyMask {
        let mut mask = SkyMask::full_sky(W, H);
        for (i, a) in mask.alpha.iter_mut().enumerate() {
            let y = (i as u32 / W) as f32;
            *a = ((90.0 - y) / 20.0).clamp(0.0, 1.0);
        }
        mask
    }

    const FRAMES: usize = 9;
    const REFERENCE: usize = 4;

    fn scenes() -> Vec<(LinearImage, StarTransform)> {
        let to_ref = scene(REFERENCE).1.homography.try_inverse().unwrap();
        (0..FRAMES)
            .map(|k| {
                let (img, mut tf) = scene(k);
                tf.homography *= to_ref;
                (img, tf)
            })
            .collect()
    }

    fn filled<'a>(
        place: StorePlace,
        mask: Option<&'a SkyMask>,
        params: &StackParams,
        scenes: &[(LinearImage, StarTransform)],
    ) -> FrameStore<'a> {
        let layout = StoreLayout::new(W, H, mask, params.ground_mode);
        let base = layout.sky_median(&scenes[REFERENCE].0);
        let medians: Vec<[f32; 3]> = scenes.iter().map(|s| layout.sky_median(&s.0)).collect();
        let mut store = FrameStore::new(layout, scenes.len(), place).unwrap();
        for (k, (img, tf)) in scenes.iter().enumerate() {
            let offset = std::array::from_fn(|c| base[c] - medians[k][c]);
            store.push(img, tf, k == REFERENCE, offset).unwrap();
        }
        store
    }

    fn combine(
        store: &FrameStore,
        reference: &LinearImage,
        params: &StackParams,
        read_bytes: usize,
    ) -> LinearImage {
        store
            .combine(reference, params, read_bytes, &mut CpuCombiner, None, None, &mut |_, _| {})
            .unwrap()
    }

    #[test]
    fn store_matches_stack_window() {
        let scenes = scenes();
        let imgs: Vec<&LinearImage> = scenes.iter().map(|s| &s.0).collect();
        let tfs: Vec<StarTransform> = scenes.iter().map(|s| s.1.clone()).collect();
        let mask = soft_mask();
        let grounds = [
            GroundMode::WindowStack,
            GroundMode::ReferenceOnly,
            GroundMode::AllSky,
        ];
        for ground in grounds {
            for mode in [StackMode::Mean, StackMode::Median, KAPPA] {
                let params = params(mode, ground);
                let want = stack_window(&imgs, &tfs, REFERENCE, Some(&mask), &params);
                let store = filled(StorePlace::Ram, Some(&mask), &params, &scenes);
                let got = combine(&store, imgs[REFERENCE], &params, 1 << 20);
                let far = want
                    .data
                    .iter()
                    .zip(&got.data)
                    .filter(|(a, b)| a.abs_diff(**b) > 2)
                    .count();
                let share = far as f64 / want.data.len() as f64;
                println!("{ground:?} {mode:?}: {far} samples more than 2 apart ({share:.5})");
                let allowed = if mode == KAPPA { 0.001 } else { 0.0 };
                assert!(share <= allowed, "{ground:?} {mode:?}: {share}");
            }
        }
    }

    /// A folder of its own below the system's temporary folder.
    fn test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tlstack_store_{tag}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entries(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn file_and_ram_stores_are_identical() {
        let dir = test_dir("identical");
        let scenes = scenes();
        let reference = &scenes[REFERENCE].0;
        let mask = soft_mask();
        let params = params(KAPPA, GroundMode::WindowStack);
        let ram = filled(StorePlace::Ram, Some(&mask), &params, &scenes);
        let want = combine(&ram, reference, &params, 1 << 20);
        let file = filled(StorePlace::File { dir: &dir }, Some(&mask), &params, &scenes);
        let row = FRAMES * W as usize * 6;
        for read_bytes in [1, row, row * 7 + 2, row * H as usize * 2] {
            let mut calls = Vec::new();
            // A read size of one byte still makes progress, but one sample at a time is slow.
            if read_bytes == 1 {
                assert_eq!(file.band_len(read_bytes), 1);
                continue;
            }
            let got = file
                .combine(reference, &params, read_bytes, &mut CpuCombiner, None, None, &mut |k, m| {
                    calls.push((k, m))
                })
                .unwrap();
            assert!(got.data == want.data, "read size {read_bytes}");
            let parts = calls.len();
            assert!(calls.iter().enumerate().all(|(i, c)| *c == (i + 1, parts)));
            assert_eq!(parts > 1, read_bytes < row * H as usize * 2);
        }
        drop(file);
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn uncovered_pixels_use_the_reference() {
        let reference = scene(0).0;
        let mut other = scene(1).0;
        other.data.fill(50_000);
        let mut shift = StarTransform::identity();
        shift.homography[(0, 2)] = W as f64 / 2.0;
        for ground in [GroundMode::AllSky, GroundMode::ReferenceOnly] {
            let mask = soft_mask();
            let params = params(StackMode::Mean, ground);
            let layout = StoreLayout::new(W, H, Some(&mask), ground);
            let mut store = FrameStore::new(layout, 2, StorePlace::Ram).unwrap();
            store.push(&reference, &StarTransform::identity(), true, [0.0; 3]).unwrap();
            store.push(&other, &shift, false, [0.0; 3]).unwrap();
            let out = combine(&store, &reference, &params, 1 << 20);
            for y in 0..H {
                let start = ((y * W + W / 2) * 3) as usize;
                let end = ((y + 1) * W * 3) as usize;
                assert!(out.data[start..end] == reference.data[start..end], "row {y}");
            }
            assert_ne!(out.data[0], reference.data[0], "the covered half is averaged");
        }
    }

    #[test]
    fn temp_file_disappears() {
        let dir = test_dir("cleanup");
        let scenes = scenes();
        let params = params(KAPPA, GroundMode::AllSky);
        // The output folder may not exist yet: it is created, and removed again when empty.
        let nested = dir.join("out").join("deep");
        for place in [&dir, &nested] {
            let store = filled(StorePlace::File { dir: place }, None, &params, &scenes);
            assert!(place.is_dir());
            assert!(cfg!(not(windows)) || entries(place) == 1);
            drop(store);
            assert_eq!(entries(&dir), 0);
        }
        // A file that arrived in the meantime keeps its folder.
        let store = filled(StorePlace::File { dir: &nested }, None, &params, &scenes);
        std::fs::write(nested.join("keep.txt"), "x").unwrap();
        drop(store);
        assert_eq!(entries(&nested), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancel_stops_combining() {
        let dir = test_dir("cancel");
        let scenes = scenes();
        let params = params(KAPPA, GroundMode::AllSky);
        let flag = AtomicBool::new(true);
        for place in [StorePlace::Ram, StorePlace::File { dir: &dir }] {
            let store = filled(place, None, &params, &scenes);
            let reference = &scenes[REFERENCE].0;
            let result = store.combine(
                reference,
                &params,
                1 << 20,
                &mut CpuCombiner,
                Some(&flag),
                None,
                &mut |_, _| {},
            );
            assert!(matches!(result, Err(TlError::Cancelled)));
        }
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn store_reports_a_full_disk() {
        struct FullDisk;
        impl Write for FullDisk {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let err = write_samples(&mut FullDisk, &[1, 2, 3]).unwrap_err();
        assert!(matches!(err, TlError::TempFile(_)));
        assert!(err.to_string().contains("free space of the output drive"), "{err}");
    }

    #[test]
    fn samples_survive_the_file_format() {
        let samples: Vec<u16> = (0..IO_CHUNK as u32 + 777).map(|i| (i * 31) as u16).collect();
        let mut bytes = Vec::new();
        write_samples(&mut bytes, &samples).unwrap();
        let mut back = vec![0u16; samples.len()];
        read_samples(&mut bytes.as_slice(), &mut back).unwrap();
        assert!(back == samples);
    }

    #[test]
    fn layout_counts_the_soft_edge() {
        let mask = soft_mask();
        let edge = mask.alpha.iter().filter(|a| **a > 0.001 && **a < 0.999).count() as u64;
        let pixels = (W * H) as u64;
        let bytes = |mask, ground| StoreLayout::new(W, H, mask, ground).bytes(10);
        assert_eq!(bytes(Some(&mask), GroundMode::WindowStack), 60 * (pixels + edge));
        assert_eq!(bytes(Some(&mask), GroundMode::ReferenceOnly), 60 * pixels);
        assert_eq!(bytes(Some(&mask), GroundMode::AllSky), 60 * pixels);
        assert_eq!(bytes(None, GroundMode::WindowStack), 60 * pixels);
    }
}
