//! Preview images: proxies, the astro / develop / mask stages, textures.

use crate::prelude::*;
use tlstack_core::star_correct::blend;

impl TlStackApp {
    /// Schedule a debounced (~180 ms) proxy preview refresh when `Auto` is enabled,
    /// or mark a pending refresh waiting for manual `Refresh` when `Auto` is off.
    pub(crate) fn schedule_preview_refresh(&mut self) {
        self.preview_full_res = false;
        self.pending_preview_since = Some(self.now);
    }

    /// Force an immediate full-resolution preview refresh with all active settings
    /// (never inserted into `StageCache`).
    pub(crate) fn refresh_preview_now(&mut self) {
        self.preview_full_res = true;
        self.preview_res_limit = u32::MAX;
        self.pending_preview_since = None;
        self.textures_dirty = true;
        self.mask_tex_dirty = true;
    }

    /// Long side in pixels of the preview on screen and of the same part of the photo.
    pub(crate) fn preview_resolution(&self) -> Option<(u32, u32)> {
        let [w, h] = self.orig_tex.as_ref()?.size();
        let (sw, sh) = self.shown_dimensions()?;
        Some((w.max(h) as u32, sw.max(sh)))
    }

    /// Long side the preview needs so that the screen shows no enlarged pixels, in steps of 10% of
    /// the photo. `None` when the fast reduced preview is enough.
    fn resolution_for_zoom(&self, ctx: &egui::Context) -> Option<u32> {
        self.orig_tex.as_ref()?;
        // Of the whole photo, also with a crop: the limit applies before the crop.
        let full = self.current_image.as_ref().map(|i| i.width.max(i.height))?;
        let on_screen = self.current_fit_img_scale(ctx)? * self.zoom * full as f32;
        if on_screen <= self.compute.effective_proxy_max_dim().min(full) as f32 * 1.02 {
            return None;
        }
        // A little less than needed is enough: the viewport can change by a few points after 1:1.
        let tenths = (on_screen * 0.98 / full as f32 * 10.0).ceil().clamp(1.0, 10.0) as u32;
        Some((full * tenths).div_ceil(10))
    }

    /// Auto Res: the resolution of the preview follows the zoom, up to 100%, once the picture has
    /// been still for a moment. A drag that changes the picture uses the fast reduced preview.
    pub(crate) fn follow_zoom_with_resolution(&mut self, ctx: &egui::Context) {
        const STILL_SECS: f64 = 0.2;
        let dragging = ctx.input(|i| i.pointer.primary_down());
        if self.textures_dirty && dragging {
            self.preview_full_res = false;
        }
        let needed = self.resolution_for_zoom(ctx);
        let wrong = match (needed, self.preview_full_res) {
            (Some(needed), true) => needed > self.preview_res_limit,
            (Some(_), false) => true,
            // Zoomed out again: the reduced preview is smoother than a shrunk large picture.
            (None, full_res) => full_res && self.preview_res_limit != u32::MAX,
        };
        let busy = self.is_loading_frame || self.is_previewing || self.is_batch_running;
        if !wrong || !self.auto_preview || busy || self.pending_preview_since.is_some() {
            self.full_res_wait = None;
            return;
        }
        let since = match self.full_res_wait {
            Some((since, zoom)) if zoom == self.zoom && !dragging && !self.textures_dirty => since,
            _ => self.now,
        };
        let left = STILL_SECS - (self.now - since);
        if left > 0.0 {
            self.full_res_wait = Some((since, self.zoom));
            ctx.request_repaint_after(Duration::from_secs_f64(left.max(0.016)));
        } else {
            self.full_res_wait = None;
            self.preview_full_res = needed.is_some();
            self.preview_res_limit = needed.unwrap_or(u32::MAX);
            self.textures_dirty = true;
        }
    }

    /// Why the stacked picture on screen does not match the astro settings, and whether it takes
    /// a new stack (otherwise Refresh is enough). `None` when it is up to date.
    pub(crate) fn astro_preview_outdated(&self) -> Option<(&'static str, bool)> {
        if self.stacked_preview.is_none() || self.is_previewing || self.view_mode == PreviewViewMode::Original {
            return None;
        }
        let colours_missing = self.star_color_refs.is_none() && self.star_color_solve_config().is_some();
        let missing = colours_missing || self.meteor_preview_outdated();
        if self.rc_astro_preview_outdated() || self.star_shape_preview_outdated() || missing {
            return Some(("Settings changed: you see the old preview.", true));
        }
        (!self.auto_preview && self.pending_preview_since.is_some())
            .then_some(("Settings changed: you see the old preview (Auto Res is off).", false))
    }

    pub(super) fn resolve_loaded_watermark(&mut self) -> Option<Arc<LoadedWatermark>> {
        if !self.cfg.watermark.is_active() {
            return None;
        }
        let path = self.cfg.watermark.image_path.as_ref()?.clone();
        if self.watermark_cache_path.as_ref() == Some(&path) {
            return self.watermark_cache_img.clone();
        }
        self.watermark_cache_path = Some(path.clone());
        match LoadedWatermark::load_from_path(&path) {
            Ok(loaded) => {
                let arc = Arc::new(loaded);
                self.watermark_cache_img = Some(Arc::clone(&arc));
                Some(arc)
            }
            Err(e) => {
                self.watermark_cache_img = None;
                self.notify(ToastKind::Warning, format!("Watermark load failed: {e}"));
                None
            }
        }
    }

    /// Oriented proxy of the frame currently held in `current_image` (cached per image generation).
    #[cfg(test)]
    pub(crate) fn current_oriented_proxy(&mut self) -> Option<Arc<LinearImage>> {
        let img = self.current_image.as_ref()?;
        Some(oriented_proxy(
            &mut self.stage_cache,
            StageId::DecodedProxy,
            self.current_image_gen,
            self.compute.effective_proxy_max_dim(),
            self.cfg.orientation,
            img,
        ))
    }

    /// Oriented proxy of the stacked preview currently held in `stacked_preview`.
    #[cfg(test)]
    pub(crate) fn stacked_oriented_proxy(&mut self) -> Option<Arc<LinearImage>> {
        let stk = self.stacked_preview.clone()?;
        let max_dim = self.compute.effective_proxy_max_dim();
        Some(self.stacked_proxy_with_astro(&stk, max_dim))
    }

    /// Catalog stars of the stacked preview, when it has a plate solution.
    fn color_refs(&self) -> Option<&StarColorRefs> {
        self.star_color_refs.as_ref()?.as_deref().ok()
    }

    /// The sky mask the astro stage sees (none in all-sky mode), as in the export.
    pub(crate) fn astro_mask(&self) -> Option<&SkyMask> {
        self.sky_mask
            .as_ref()
            .filter(|_| self.cfg.stack.ground_mode != GroundMode::AllSky)
    }

    /// The stack `stk` as shown: with the star corrected picture mixed in by strength.
    fn stacked_source<'a>(&'a self, stk: &'a LinearImage) -> StackedSource<'a> {
        StackedSource::new(stk, self.corrected_preview.as_deref(), self.star_mix(), self.stacked_preview_gen)
    }

    fn star_mix(&self) -> f32 {
        if self.star_shape_in_use() { self.cfg.astro.star_shape_strength.clamp(0.0, 1.0) } else { 0.0 }
    }

    /// Oriented proxy of the stacked frame `stk`, with the astro stage applied when it is on, and
    /// then the meteors. The cache keeps the picture without them.
    pub(super) fn stacked_proxy_with_astro(&mut self, stk: &LinearImage, max_dim: u32) -> Arc<LinearImage> {
        let proxy = self.stacked_proxy_without_meteors(stk, max_dim);
        let Some(light) = self.shown_meteors() else {
            return proxy;
        };
        let mut img = (*proxy).clone();
        light.add_to(&mut img, self.cfg.orientation);
        Arc::new(img)
    }

    fn stacked_proxy_without_meteors(&mut self, stk: &LinearImage, max_dim: u32) -> Arc<LinearImage> {
        let mix = self.star_mix();
        // Hashing a full-resolution mask is too slow to repeat on every slider step.
        let mask_key = if self.cfg.astro.is_active() { self.sky_mask_key() } else { None };
        let source = StackedSource::new(stk, self.corrected_preview.as_deref(), mix, self.stacked_preview_gen);
        if !self.cfg.astro.is_active() {
            return source.proxy(&mut self.stage_cache, max_dim, self.cfg.orientation);
        }
        let mask = self
            .sky_mask
            .as_ref()
            .filter(|_| self.cfg.stack.ground_mode != GroundMode::AllSky);
        // The stars belong to `stacked_preview_gen`, which is part of the cache key.
        let refs = match &self.star_color_refs {
            Some(Ok(refs)) => Some(refs.as_ref()),
            _ => None,
        };
        astro_oriented_proxy(
            &mut self.stage_cache,
            max_dim,
            self.cfg.orientation,
            &source,
            (&self.cfg.astro, mask, mask_key, refs),
            &self.compute,
        )
    }

    /// `img` with the develop stage applied, or `None` when the stage is off or neutral.
    ///
    /// `base_slot` names a cache slot and a key identifying `img`: the blurred planes the
    /// local tools need are built once per image and reused while sliders are dragged. The
    /// develop stage commutes with rotation and mirroring, so it can run on the oriented
    /// proxy and still match the export (which develops before orienting).
    pub(super) fn developed(
        &mut self,
        img: &LinearImage,
        base_slot: Option<(usize, u64)>,
        orientation: Orientation,
    ) -> Option<LinearImage> {
        let (develop_on, masks_on) = (self.cfg.develop.is_active(), self.cfg.masks.is_active());
        if !develop_on && !masks_on {
            return None;
        }
        let mut out = img.clone();
        // Full-res Refresh (`base_slot.is_none()`) uses the fused GPU Develop+Masks backend
        // (with safe CPU fallback & warning Toast on error). Interactive Proxy drags
        // (`base_slot.is_some()`, <= 1600 px) always keep the cached CPU `DetailBase` path
        // so slider drags stay ~10-20 ms even when `ComputeMode::Gpu` is selected.
        if base_slot.is_none() {
            let develop = if develop_on {
                self.cfg.develop.clone()
            } else {
                DevelopConfig::default()
            };
            let planes_opt = if masks_on {
                let (sw, sh) = if orientation.rotation_quarter_turns % 2 == 1 {
                    (img.height, img.width)
                } else {
                    (img.width, img.height)
                };
                Some(self.layer_planes_for(sw, sh, base_slot.is_some()))
            } else {
                None
            };
            let stack = self.cfg.masks.clone();
            let mode = self.compute.compute_mode;
            let info = self.compute.run_in_pool(|| {
                let mask_arg = planes_opt
                    .as_deref()
                    .map(|p| (&stack, p, orientation));
                apply_develop_and_masks_with_compute(&mut out, &develop, None, mask_arg, mode)
            });
            if let Some(warn) = info.fallback_warning {
                self.notify(ToastKind::Warning, warn);
            }
            return Some(out);
        }

        let mut develop = develop_on.then(|| self.cfg.develop.clone());
        let mut base_slot = base_slot;
        if let Some(dev) = develop.as_mut().filter(|d| d.needs_whole_picture_steps()) {
            // First, so that the cached planes below belong to the picture after these steps.
            self.compute.run_in_pool(|| apply_whole_picture_steps(&mut out, dev));
            base_slot = base_slot.map(|(slot, key)| (slot, hash_stage_key(&(key, dev.whole_picture_key()))));
            *dev = dev.without_whole_picture_steps();
        }
        let base = match (&develop, base_slot) {
            (Some(dev), Some((slot, key))) if dev.needs_detail() => {
                let hit = self.develop_bases[slot]
                    .as_ref()
                    .filter(|(k, b)| *k == key && b.matches(&out))
                    .map(|(_, b)| Arc::clone(b));
                Some(hit.unwrap_or_else(|| {
                    let built = Arc::new(self.compute.run_in_pool(|| DetailBase::build(&out, DetailNeeds::ALL)));
                    self.develop_bases[slot] = Some((key, Arc::clone(&built)));
                    built
                }))
            }
            _ => None,
        };
        let planes = if masks_on {
            // Layers are defined on the sensor frame: `img` may already be turned.
            let (sw, sh) = if orientation.rotation_quarter_turns % 2 == 1 {
                (img.height, img.width)
            } else {
                (img.width, img.height)
            };
            Some(self.layer_planes_for(sw, sh, base_slot.is_some()))
        } else {
            None
        };
        let stack = masks_on.then(|| self.cfg.masks.clone());
        self.compute.run_in_pool(|| {
            if let Some(dev) = &develop {
                apply_develop(&mut out, dev, base.as_deref());
            }
            if let (Some(p), Some(s)) = (&planes, &stack) {
                p.apply(&mut out, s, orientation);
            }
        });
        Some(out)
    }

    /// Choose the Stretch values from the stack on screen. They are fixed numbers for the whole
    /// sequence from then on.
    pub(crate) fn auto_stretch(&mut self) {
        let Some(stk) = self.sky_probe() else {
            return;
        };
        let mut develop = self.cfg.develop.clone();
        let mask = self.layer_sky_mask();
        let ground_counts = mask.is_none() && self.cfg.stack.ground_mode != GroundMode::AllSky;
        if !self.compute.run_in_pool(|| develop.auto_stretch(&stk, mask)) {
            self.notify(ToastKind::Warning, "Auto found no part of the picture that is mostly sky. Check the sky mask.");
            return;
        }
        self.cfg.develop = develop;
        self.sky_level_stale = false;
        self.textures_dirty = true;
        if ground_counts {
            self.notify(
                ToastKind::Info,
                "Without a sky mask, dark ground counts as sky and Sky black has little effect. Set a sky mask and press Auto again.",
            );
        }
    }

    /// Small copy of the stack on screen, kept because Dehaze measures it at every slider step.
    fn sky_probe(&mut self) -> Option<Arc<LinearImage>> {
        let stk = self.stacked_preview.as_ref()?;
        let gen = self.stacked_preview_gen;
        if self.sky_probe.as_ref().is_none_or(|(g, _)| *g != gen) {
            let small = self.compute.run_in_pool(|| downsample_to(stk, SKY_MEASURE_EDGE));
            self.sky_probe = Some((gen, Arc::new(small)));
        }
        self.sky_probe.as_ref().map(|(_, img)| Arc::clone(img))
    }

    /// Measure the sky level of Stretch again, now or with the next stack: Dehaze has changed, or
    /// the level comes from another night.
    pub(crate) fn update_sky_level(&mut self) {
        if self.cfg.develop.sky_level <= 0.0 {
            self.sky_level_stale = false;
            return;
        }
        let mut develop = self.cfg.develop.clone();
        self.sky_level_stale = match self.sky_probe() {
            Some(stk) => {
                let mask = self.layer_sky_mask();
                !self.compute.run_in_pool(|| develop.update_sky_level(&stk, mask))
            }
            None => true,
        };
        self.cfg.develop = develop;
    }

    /// The sky mask as mask layers see it: `None` (all sky) in All-Sky mode.
    pub(crate) fn layer_sky_mask(&self) -> Option<&SkyMask> {
        self.astro_mask()
    }

    /// Content hash of the sky mask in effect, cached until the mask is edited.
    pub(crate) fn sky_mask_key(&mut self) -> Option<u64> {
        if self.mask_tex_dirty {
            self.astro_mask_key = None;
        }
        let mask = self
            .sky_mask
            .as_ref()
            .filter(|_| self.cfg.stack.ground_mode != GroundMode::AllSky)?;
        Some(*self.astro_mask_key.get_or_insert_with(|| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (mask.width, mask.height).hash(&mut h);
            for a in &mask.alpha {
                h.write_u32(a.to_bits());
            }
            h.finish()
        }))
    }

    /// Alpha planes of the mask layers for a `w` x `h` sensor frame. They depend on where
    /// the layers are, not on what they do, so slider drags reuse them; `keep` stores the
    /// result (proxy previews) or leaves the cache alone (full-resolution Refresh).
    pub(super) fn layer_planes_for(&mut self, w: u32, h: u32, keep: bool) -> Arc<MaskPlanes> {
        let uses_sky = self
            .cfg
            .masks
            .layers
            .iter()
            .any(|l| l.enabled && matches!(l.shape, MaskShape::Sky | MaskShape::Foreground));
        let sky_key = if uses_sky { self.sky_mask_key() } else { None };
        let key = hash_stage_key(&(self.cfg.masks.geometry_key(), w, h, uses_sky, sky_key));
        if let Some((k, planes)) = &self.layer_planes {
            if *k == key && planes.matches(&self.cfg.masks, w, h) {
                return Arc::clone(planes);
            }
        }
        let sky = if uses_sky { self.layer_sky_mask() } else { None };
        let built = Arc::new(
            self.compute
                .run_in_pool(|| MaskPlanes::build(&self.cfg.masks, w, h, sky)),
        );
        if keep {
            self.layer_planes = Some((key, Arc::clone(&built)));
        }
        built
    }


    /// RGB8 preview of the stacked frame. Stage order matches the export:
    /// stack -> astro -> develop -> orientation -> watermark, on the Proxy or (Refresh) at
    /// full resolution.
    pub(crate) fn build_stacked_preview_rgb(
        &mut self,
        source: &LinearImage,
        max_tex_side: u32,
        wm_loaded: Option<&LoadedWatermark>,
    ) -> (u32, u32, Vec<u8>) {
        let (w, h, rgb) = if self.preview_full_res {
            // Full-resolution Refresh: nothing full-size enters the StageCache.
            let mut img = self.stacked_source(source).full_size();
            if self.preview_res_limit < img.width.max(img.height) {
                img = downsample_to(&img, self.preview_res_limit);
            }
            let astro = self.cfg.astro;
            let mask = self.astro_mask();
            let refs = self.color_refs();
            self.compute
                .run_in_pool(|| apply_astro_with_refs(&mut img, mask, &astro, &mut AstroState::default(), refs));
            if let Some(light) = self.shown_meteors() {
                light.add_to(&mut img, Orientation::IDENTITY);
            }
            if let Some(dev) = self.developed(&img, None, Orientation::IDENTITY) {
                img = dev;
            }
            if !self.cfg.orientation.is_identity() {
                img = self.cfg.orientation.apply_to_image(&img);
            }
            img.to_srgb_u8_preview(max_tex_side.max(64), self.preview_exposure)
        } else {
            let max_dim = self.compute.effective_proxy_max_dim().min(max_tex_side.max(64));
            let proxy = self.stacked_proxy_with_astro(source, max_dim);
            let mask_key = if self.cfg.astro.is_active() { self.sky_mask_key() } else { None };
            let key = hash_stage_key(&(
                StageId::AstroProxy,
                self.stacked_source(source).key,
                max_dim,
                self.cfg.orientation,
                self.cfg.astro.cache_key(),
                mask_key,
                self.shown_meteors().is_some(),
            ));
            match self.developed(&proxy, Some((1, key)), self.cfg.orientation) {
                Some(img) => img.to_srgb_u8_preview(max_dim, self.preview_exposure),
                None => proxy.to_srgb_u8_preview(max_dim, self.preview_exposure),
            }
        };
        self.cropped_and_marked((source.width, source.height), (w, h, rgb), wm_loaded)
    }

    /// Render an RGB8 preview buffer for `source` using either the full-resolution Refresh path
    /// (clamped only to `max_tex_side`, bypassing `StageCache`) or the Proxy `StageCache` path.
    pub(crate) fn build_preview_rgb(
        &mut self,
        stage: StageId,
        image_gen: u64,
        source: &LinearImage,
        max_tex_side: u32,
        wm_loaded: Option<&LoadedWatermark>,
    ) -> (u32, u32, Vec<u8>) {
        let (w, h, rgb) = if self.preview_full_res {
            // Full-resolution Refresh: bypass StageCache completely so full-res frames never enter cache.
            let reduced = (self.preview_res_limit < source.width.max(source.height))
                .then(|| downsample_to(source, self.preview_res_limit));
            let source = reduced.as_ref().unwrap_or(source);
            let oriented_owned = if self.cfg.orientation.is_identity() {
                None
            } else {
                Some(self.cfg.orientation.apply_to_image(source))
            };
            let target = oriented_owned.as_ref().unwrap_or(source);
            let cap = max_tex_side.max(64);
            match self.developed(target, None, self.cfg.orientation) {
                Some(img) => img.to_srgb_u8_preview(cap, self.preview_exposure),
                None => target.to_srgb_u8_preview(cap, self.preview_exposure),
            }
        } else {
            let max_dim = self.compute.effective_proxy_max_dim().min(max_tex_side.max(64));
            let proxy = oriented_proxy(
                &mut self.stage_cache,
                stage,
                image_gen,
                max_dim,
                self.cfg.orientation,
                source,
            );
            let key = hash_stage_key(&(stage, image_gen, max_dim, self.cfg.orientation));
            // One slot per pane, so the two previews do not evict each other's planes.
            let slot = usize::from(stage == StageId::StackedProxy);
            match self.developed(&proxy, Some((slot, key)), self.cfg.orientation) {
                Some(img) => img.to_srgb_u8_preview(max_dim, self.preview_exposure),
                None => proxy.to_srgb_u8_preview(max_dim, self.preview_exposure),
            }
        };
        self.cropped_and_marked((source.width, source.height), (w, h, rgb), wm_loaded)
    }

    /// The last steps of the export on a finished preview of the turned frame: crop, then watermark.
    /// While the crop is edited the whole frame is shown, without a watermark.
    fn cropped_and_marked(
        &self,
        sensor: (u32, u32),
        (mut w, mut h, mut rgb): (u32, u32, Vec<u8>),
        wm_loaded: Option<&LoadedWatermark>,
    ) -> (u32, u32, Vec<u8>) {
        if let Some(part) = self.shown_part(sensor) {
            let part = part.scaled(self.cfg.orientation.output_dimensions(sensor.0, sensor.1), (w, h));
            rgb = part.cut_rgb8(&rgb, w);
            (w, h) = (part.w, part.h);
        }
        if let Some(wm) = wm_loaded.filter(|_| self.crop_before.is_none()) {
            composite_watermark_u8_rgb(&mut rgb, w, h, wm, &self.cfg.watermark, OutputGamma::Srgb);
        }
        (w, h, rgb)
    }

    pub(crate) fn rebuild_textures_if_needed(&mut self, ctx: &egui::Context) {
        let stacked_redrawn = self.textures_dirty;
        if self.textures_dirty {
            self.textures_dirty = false;
            let max_tex_side = (ctx.input(|i| i.max_texture_side) as u32).clamp(600, 16384);
            let wm_loaded = self.resolve_loaded_watermark();

            if let Some(img) = self.current_image.clone() {
                let (w, h, rgb) = self.build_preview_rgb(
                    StageId::DecodedProxy,
                    self.current_image_gen,
                    &img,
                    max_tex_side,
                    wm_loaded.as_deref(),
                );
                let color_img = egui::ColorImage::from_rgb([w as usize, h as usize], &rgb);
                self.orig_tex = Some(ctx.load_texture(
                    "orig_frame",
                    color_img,
                    egui::TextureOptions::LINEAR,
                ));
            }
            if let Some(stk) = self.stacked_preview.clone() {
                let (w, h, rgb) = self.build_stacked_preview_rgb(&stk, max_tex_side, wm_loaded.as_deref());
                let color_img = egui::ColorImage::from_rgb([w as usize, h as usize], &rgb);
                self.stacked_tex = Some(ctx.load_texture(
                    "stacked_frame",
                    color_img,
                    egui::TextureOptions::LINEAR,
                ));
            } else {
                self.stacked_tex = None;
            }
        }

        let painted = self.mask_painted.take();
        if self.mask_tex_dirty || painted.is_some() {
            let redraw_all = std::mem::take(&mut self.mask_tex_dirty);
            self.astro_mask_key = None;
            // The astro stage only works on the sky, so an edited mask changes the stacked
            // preview too: redraw it (debounced, so a brush stroke stays smooth).
            let layers_follow_sky = self.cfg.masks.is_active()
                && self.cfg.masks.layers.iter().any(|l| {
                    l.is_active() && matches!(l.shape, MaskShape::Sky | MaskShape::Foreground)
                });
            if (self.cfg.astro.is_active() && self.stacked_preview.is_some() && !stacked_redrawn) || layers_follow_sky {
                self.schedule_preview_refresh();
            }
            let painted = painted.filter(|_| !redraw_all);
            self.draw_mask_tint(ctx, painted);
        }
    }

    /// Draw the tint of the sky mask, or only the part under `painted` when the rest is up to date.
    fn draw_mask_tint(&mut self, ctx: &egui::Context, painted: Option<[u32; 4]>) {
        let Some(mask) = &self.sky_mask else {
            return;
        };
        let (tw, th) = tint_size(mask);
        let turned = self.cfg.orientation;
        let part = |area: [u32; 4]| {
            let rgba = tint_part(mask, &self.mask_overlay, area);
            let (rgba, w, h) = turned.apply_to_rgba8(&rgba, area[2] - area[0], area[3] - area[1]);
            egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba)
        };
        let full_size = if turned.rotation_quarter_turns % 2 == 1 { [th, tw] } else { [tw, th] };
        let full_size = full_size.map(|v| v as usize);
        if let (Some(px), Some(tex)) = (painted, self.mask_tex.as_mut().filter(|t| t.size() == full_size)) {
            // One texel more on every side, for rounding.
            let scale = |v: u32, tint: u32, size: u32| (v as u64 * tint as u64 / size.max(1) as u64) as u32;
            let area = [
                scale(px[0], tw, mask.width).saturating_sub(1),
                scale(px[1], th, mask.height).saturating_sub(1),
                (scale(px[2], tw, mask.width) + 2).min(tw),
                (scale(px[3], th, mask.height) + 2).min(th),
            ];
            let corner = |x: u32, y: u32| turned.map_norm_point(x as f32 / tw as f32, y as f32 / th as f32);
            let (a, b) = (corner(area[0], area[1]), corner(area[2], area[3]));
            let at = [
                (a.0.min(b.0) * full_size[0] as f32).round() as usize,
                (a.1.min(b.1) * full_size[1] as f32).round() as usize,
            ];
            tex.set_partial(at, part(area), egui::TextureOptions::LINEAR);
        } else {
            self.mask_tex = Some(ctx.load_texture("sky_mask", part([0, 0, tw, th]), egui::TextureOptions::LINEAR));
        }
    }
}

/// Size of the mask tint. A mask has the size of the photo; its soft tint needs less.
fn tint_size(mask: &SkyMask) -> (u32, u32) {
    const LONG_SIDE: u32 = 2048;
    let long = mask.width.max(mask.height).max(1);
    if long <= LONG_SIDE {
        return (mask.width, mask.height);
    }
    let fit = |v: u32| ((v as f32 * LONG_SIDE as f32 / long as f32).round() as u32).max(1);
    (fit(mask.width), fit(mask.height))
}

/// RGBA of the tint texels `[x0, y0, x1, y1]` (ends left out), not turned yet.
fn tint_part(mask: &SkyMask, style: &MaskOverlayStyle, area: [u32; 4]) -> Vec<u8> {
    let (tw, th) = tint_size(mask);
    let source = |t: u32, tint: u32, size: u32| ((2 * t as u64 + 1) * size as u64 / (2 * tint as u64)) as usize;
    let max_alpha = style.max_alpha();
    let mut rgba = Vec::with_capacity(((area[2] - area[0]) * (area[3] - area[1])) as usize * 4);
    for y in area[1]..area[3] {
        let row = source(y, th, mask.height) * mask.width as usize;
        for x in area[0]..area[2] {
            // Soft tint over the highlighted region (sky, or ground when swapped).
            let weight = style.highlighted(mask.alpha[row + source(x, tw, mask.width)]).clamp(0.0, 1.0);
            let [r, g, b] = style.color;
            rgba.extend(if weight > 0.02 { [r, g, b, (weight * max_alpha) as u8] } else { [0; 4] });
        }
    }
    rgba
}

/// What the stacked preview shows before the astro stage.
pub(super) struct StackedSource<'a> {
    plain: &'a LinearImage,
    /// The star corrected version and its share.
    corrected: Option<(&'a LinearImage, f32)>,
    /// Identifies the stack.
    gen: u64,
    /// Identifies the stack together with the share of the correction.
    key: u64,
}

impl<'a> StackedSource<'a> {
    fn new(plain: &'a LinearImage, corrected: Option<&'a LinearImage>, mix: f32, gen: u64) -> Self {
        let corrected = corrected.filter(|_| mix > 0.0).map(|img| (img, mix));
        let key = if corrected.is_some() { hash_stage_key(&(gen, mix.to_bits())) } else { gen };
        StackedSource { plain, corrected, gen, key }
    }

    fn full_size(&self) -> LinearImage {
        match self.corrected {
            Some((img, mix)) => blend(self.plain, img, mix),
            None => self.plain.clone(),
        }
    }

    /// Both reduced pictures stay in the cache, so moving the strength only mixes them again.
    fn proxy(&self, cache: &mut StageCache, max_dim: u32, orient: Orientation) -> Arc<LinearImage> {
        let stage = StageId::StackedProxy;
        let Some((corrected, mix)) = self.corrected else {
            return oriented_proxy(cache, stage, self.gen, max_dim, orient, self.plain);
        };
        oriented_from(cache, stage, self.key, max_dim, orient, |cache| {
            let mut reduced =
                |key, img: &LinearImage| oriented_proxy(cache, stage, key, max_dim, Orientation::IDENTITY, img);
            let plain = reduced(self.gen, self.plain);
            blend(&plain, &reduced(hash_stage_key(&(self.gen, "corrected")), corrected), mix)
        })
    }
}

/// Downsampled + oriented proxy of `source`, served from `cache` when possible.
///
/// `image_gen` identifies the pixels in `source` (it changes whenever the owning slot is
/// reassigned), so a cached proxy is never returned for a different image. Borrows `source`
/// instead of cloning it: a 24 MP frame is ~144 MB.
pub(super) fn oriented_proxy(
    cache: &mut StageCache,
    stage: StageId,
    image_gen: u64,
    max_dim: u32,
    orient: Orientation,
    source: &LinearImage,
) -> Arc<LinearImage> {
    oriented_from(cache, stage, image_gen, max_dim, orient, |_| downsample_proxy(source, max_dim))
}

/// [`oriented_proxy`] of any picture: `reduce` makes the reduced one when the cache has none.
fn oriented_from(
    cache: &mut StageCache,
    stage: StageId,
    image_gen: u64,
    max_dim: u32,
    orient: Orientation,
    reduce: impl FnOnce(&mut StageCache) -> LinearImage,
) -> Arc<LinearImage> {
    let base_key = hash_stage_key(&(stage, image_gen, max_dim));
    if orient.is_identity() {
        if let Some(hit) = cache.get(stage, base_key) {
            return hit;
        }
        let ds = Arc::new(reduce(cache));
        cache.insert(stage, base_key, Arc::clone(&ds));
        return ds;
    }
    let orient_key = hash_stage_key(&(stage, image_gen, max_dim, orient));
    if let Some(hit) = cache.get(StageId::OrientedProxy, orient_key) {
        return hit;
    }
    let base_proxy = if let Some(hit) = cache.get(stage, base_key) {
        hit
    } else {
        let ds = Arc::new(reduce(cache));
        cache.insert(stage, base_key, Arc::clone(&ds));
        ds
    };
    let oriented = Arc::new(orient.apply_to_image(&base_proxy));
    cache.insert(StageId::OrientedProxy, orient_key, Arc::clone(&oriented));
    oriented
}

/// Stacked proxy with the astro stage applied, then oriented.
///
/// Stage order matches the export: stack -> astro -> orientation. The astro result is cached
/// on the settings and the sky mask, so turning the image or changing the watermark reuses it
/// and only an astro control (or the mask) recomputes it.
pub(super) fn astro_oriented_proxy(
    cache: &mut StageCache,
    max_dim: u32,
    orient: Orientation,
    source: &StackedSource<'_>,
    (astro, mask, mask_key, refs): (&AstroConfig, Option<&SkyMask>, Option<u64>, Option<&StarColorRefs>),
    compute: &ComputeSettings,
) -> Arc<LinearImage> {
    let astro_key = hash_stage_key(&(StageId::AstroProxy, source.key, max_dim, astro.cache_key(), mask_key));
    let oriented_key = hash_stage_key(&(astro_key, orient));
    if !orient.is_identity() {
        if let Some(hit) = cache.get(StageId::OrientedProxy, oriented_key) {
            return hit;
        }
    }
    let processed = if let Some(hit) = cache.get(StageId::AstroProxy, astro_key) {
        hit
    } else {
        let base = source.proxy(cache, max_dim, Orientation::IDENTITY);
        let mut img = (*base).clone();
        compute.run_in_pool(|| apply_astro_with_refs(&mut img, mask, astro, &mut AstroState::default(), refs));
        let img = Arc::new(img);
        cache.insert(StageId::AstroProxy, astro_key, Arc::clone(&img));
        img
    };
    if orient.is_identity() {
        return processed;
    }
    let oriented = Arc::new(orient.apply_to_image(&processed));
    cache.insert(StageId::OrientedProxy, oriented_key, Arc::clone(&oriented));
    oriented
}

#[cfg(test)]
mod tint_tests {
    use super::*;

    /// The tint drawn in parts while painting equals the tint drawn at once.
    #[test]
    fn painted_parts_match_the_whole_tint() {
        for q in 0..4u8 {
            for flip_h in [false, true] {
                let ctx = egui::Context::default();
                let mut app = TlStackApp::new_for_test();
                app.cfg.orientation = Orientation { rotation_quarter_turns: q, flip_h, flip_v: false };
                app.sky_mask = Some(SkyMask { width: 5000, height: 3001, alpha: vec![0.0; 5000 * 3001] });
                let mut drawn: Option<egui::ColorImage> = None;
                let mut frame = |app: &mut TlStackApp, full: bool| {
                    app.mask_tex_dirty = full;
                    let out = ctx.run(Default::default(), |ctx| app.rebuild_textures_if_needed(ctx));
                    let id = app.mask_tex.as_ref().unwrap().id();
                    for (_, delta) in out.textures_delta.set.iter().filter(|(i, _)| *i == id) {
                        let egui::ImageData::Color(img) = &delta.image else { panic!("a colour picture") };
                        match delta.pos {
                            None => drawn = Some(img.as_ref().clone()),
                            Some([x, y]) => {
                                let all = drawn.as_mut().unwrap();
                                assert!(!full && img.size[0] < all.size[0] / 2, "only a part");
                                for (r, line) in img.pixels.chunks(img.size[0]).enumerate() {
                                    let at = (y + r) * all.size[0] + x;
                                    all.pixels[at..at + line.len()].copy_from_slice(line);
                                }
                            }
                        }
                    }
                    drawn.clone().unwrap()
                };
                frame(&mut app, true);
                let area = app.sky_mask.as_mut().unwrap().paint_stroke((400.0, 700.0), (1200.0, 1500.0), 150.0, 0.65, true);
                app.mask_painted = Some(area);
                let parts = frame(&mut app, false);
                let whole = frame(&mut app, true);
                assert!(parts.pixels == whole.pixels, "turned {q}, mirrored {flip_h}");
                assert!(whole.pixels.iter().any(|p| p.a() > 0));
            }
        }
    }
}
