//! The sampled performance HUD and the benchmark curtain and report. Drawn on the CPU and composed as a plane.
//! With frame generation it is copied onto each frame AMD shows, after generation (`Hud::record_held`), so it is
//! never generated.

pub(crate) mod encode;
pub(crate) mod font;
mod layout;
mod model;
mod overlay;
pub(crate) mod paint;
mod results;
mod stats;
pub(crate) mod theme;

pub use pengvin_core::bench_stats::SegmentWindow;
pub use results::{
    Results, ResultsAction, ResultsExport, ResultsExportState, ResultsHandle, ResultsSettings,
    SystemInfo, benchmark_results_visible, results_input, show_benchmark_results,
    update_benchmark_results_export,
};

use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

pub(crate) use layout::BenchmarkLayer;

pub use pengvin_core::hud::Corner;
use pengvin_core::hud::Level;
use pengvin_loader::script_hook::BenchmarkAvailability;

use crate::vk::context::{VkBufferAlloc, VkContext};
use crate::vk::compose::Plane;
use crate::vk::ffi::*;
use crate::vk::image::{NativeImage, NativeImageDesc};

/// How often the numbers change: a digit that changes every frame cannot be read.
const REFRESH_NS: u64 = 250_000_000;

/// How the performance HUD looks: `display.perf_hud_alpha`, `display.perf_hud_background`,
/// `display.perf_hud_scale` and `display.perf_hud_corner`. The pause menu changes it while the title runs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// The whole HUD's opacity; `None` is 0.9 in Ultra and 1 in the other levels.
    pub alpha: Option<f32>,
    /// The panel's background opacity, times `alpha`; its figures, lines and graph keep `alpha`.
    pub background: f32,
    pub scale: f32,
    pub corner: Corner,
}

impl Default for Look {
    fn default() -> Self {
        Look { alpha: None, background: 1.0, scale: 1.0, corner: Corner::TopLeft }
    }
}

impl Look {
    /// In range: opacities from 0 to 1, the scale from 0.5 to 2; a value that is not a number is the default.
    fn bounded(self) -> Self {
        let within = |value: f32, low: f32, high: f32, default: f32| {
            if value.is_finite() { value.clamp(low, high) } else { default }
        };
        Look {
            alpha: self.alpha.filter(|value| value.is_finite()).map(|value| value.clamp(0.0, 1.0)),
            background: within(self.background, 0.0, 1.0, 1.0),
            scale: within(self.scale, 0.5, 2.0, 1.0),
            corner: self.corner,
        }
    }
}

#[derive(Clone, Copy)]
struct Appearance {
    look: Look,
    upscaler: &'static str,
    /// `display.ray_tracing` as the run has it now, "On", "Off" or "Custom", and Custom's traced parts.
    ray_tracing: (&'static str, &'static str),
    /// The build's short revision.
    build: &'static str,
}

static APPEARANCE: Mutex<Appearance> = Mutex::new(Appearance {
    look: Look { alpha: None, background: 1.0, scale: 1.0, corner: Corner::TopLeft },
    upscaler: "-",
    ray_tracing: ("", ""),
    build: "",
});

fn appearance() -> Appearance {
    *APPEARANCE.lock().unwrap_or_else(|error| error.into_inner())
}

pub(crate) fn enabled(level: Level) -> bool {
    level != Level::Off && appearance().opacity(level) != 0
}

/// The look, the upscaler and the ray tracing choice the run starts with, and the build it is.
pub fn configure(look: Look, upscaler: &'static str, ray_tracing: (&'static str, &'static str), build: &'static str) {
    *APPEARANCE.lock().unwrap_or_else(|error| error.into_inner()) =
        Appearance { look: look.bounded(), upscaler, ray_tracing, build };
}

/// The ray tracing choice after a live switch, and Custom's traced parts.
pub fn set_ray_tracing(choice: (&'static str, &'static str)) {
    APPEARANCE.lock().unwrap_or_else(|error| error.into_inner()).ray_tracing = choice;
}

/// A new look, from the next panel the HUD paints on (a few times a second).
pub fn set_look(look: Look) {
    APPEARANCE.lock().unwrap_or_else(|error| error.into_inner()).look = look.bounded();
}

pub fn set_upscaler(preset: &'static str) {
    APPEARANCE.lock().unwrap_or_else(|error| error.into_inner()).upscaler = preset;
}

pub fn look() -> Look {
    appearance().look
}

/// The opacity `level` is drawn at: `alpha`, or without one 0.9 in Ultra and 1 in the other levels.
pub fn drawn_alpha(alpha: Option<f32>, level: Level) -> f32 {
    alpha.unwrap_or(if level == Level::Ultra { 0.9 } else { 1.0 })
}

impl Appearance {
    fn opacity(self, level: Level) -> u8 {
        (drawn_alpha(self.look.alpha, level) * 255.0).round() as u8
    }

    fn background(self) -> u8 {
        (self.look.background * 255.0).round() as u8
    }

    fn placement(self, canvas: &paint::Canvas, layout_scale: f32, output: (u32, u32)) -> [f32; 4] {
        let (w, h) = (output.0 as f32, output.1 as f32);
        let (width, height) = (canvas.width as f32, canvas.height as f32);
        let margin = 24.0 * layout_scale;
        let scale = self.look.scale.min(w / (width + margin)).min(h / (height + margin));
        let offset = (margin * scale).floor();
        let width = (width * scale).floor().clamp(1.0, w - offset);
        let height = (height * scale).floor().clamp(1.0, h - offset);
        let left = if self.look.corner.right() { w - offset - width } else { offset };
        let top = if self.look.corner.bottom() { h - offset - height } else { offset };
        [left / w, top / h, (left + width) / w, (top + height) / h]
    }
}

/// Where a `size` panel's top-left texel sits on an `output` picture, `margin` in from `corner`; `None` when the
/// picture cannot hold the panel and its margin.
fn corner_offset(corner: Corner, margin: u32, size: VkExtent2D, output: (u32, u32)) -> Option<(u32, u32)> {
    let left = |room: u32, length: u32, far: bool| {
        let rest = room.checked_sub(length)?.checked_sub(margin)?;
        Some(if far { rest } else { margin })
    };
    Some((left(output.0, size.width, corner.right())?, left(output.1, size.height, corner.bottom())?))
}

#[derive(Clone, Copy)]
struct Request {
    level: Level,
    output: (u32, u32),
    pq: bool,
    shown: Option<u64>,
    made: Option<u64>,
}

impl Request {
    fn same_surface(self, other: Self) -> bool {
        self.level == other.level && self.output == other.output && self.pq == other.pq
    }
}

struct SampledPanel {
    request: Request,
    pixels: Vec<[u8; 4]>,
    size: (u32, u32),
    placement: [f32; 4],
}

struct Worker {
    frames: mpsc::SyncSender<(u64, Request)>,
    panel: Arc<Mutex<Option<Arc<SampledPanel>>>>,
}

impl Worker {
    fn spawn(ctx: &'static VkContext) -> Option<Self> {
        let (frames, input) = mpsc::sync_channel::<(u64, Request)>(1024);
        let panel = Arc::new(Mutex::new(None));
        let publish = Arc::clone(&panel);
        std::thread::Builder::new().name("performance-hud".into()).spawn(move || {
            let mut stats = stats::Sampler::default();
            let mut frames = model::Frames::default();
            let mut frame = 0;
            let mut last: Option<std::time::Instant> = None;
            while let Ok((now, request)) = input.recv() {
                frames.frame(now, request.shown, request.made);
                frame += 1;
                if !enabled(request.level) {
                    if last.take().is_some() {
                        *publish.lock().unwrap_or_else(|error| error.into_inner()) = None;
                        stats = stats::Sampler::default();
                    }
                    frames = model::Frames::default();
                    continue;
                }
                if last.is_some_and(|built| built.elapsed().as_nanos() < u128::from(REFRESH_NS)) {
                    continue;
                }
                last = Some(std::time::Instant::now());
                let measurement = crate::frame::begin_hud_sample();
                let times = frames.times();
                let figures = stats.gather(ctx, request.output, request.pq, request.level);
                let atlas = font::atlas_for_rows(request.output.1);
                let mut layout = layout::lay_out(request.level, atlas, &times, &figures);
                if let Some(graph) = &layout.graph {
                    graph.draw(&mut layout.canvas, &frames.columns(graph.columns()), &times, layout.scale);
                }
                if let Some(at) = layout.frame_at {
                    layout::frame_number(&mut layout.canvas, at, layout.tracking_64, frame);
                }
                let options = appearance();
                let picture = Arc::new(SampledPanel {
                    request,
                    pixels: encode::plane_pixels(
                        &layout.canvas,
                        options.opacity(request.level),
                        options.background(),
                        layout.alpha.as_deref(),
                    ),
                    placement: options.placement(&layout.canvas, layout.scale, request.output),
                    size: (layout.canvas.width as u32, layout.canvas.height as u32),
                });
                *publish.lock().unwrap_or_else(|error| error.into_inner()) = Some(picture);
                crate::frame::finish_hud_sample(measurement);
            }
        }).inspect_err(|error| tracing::warn!(%error, "performance HUD sampler unavailable")).ok()?;
        Some(Self { frames, panel })
    }
}

/// The panel painted inline, for the frames AMD shows and for a present AMD generates from.
struct Panel {
    level: Level,
    output: (u32, u32),
    layout: layout::Layout,
    /// For a level with no panel behind it, one copy region for each stretch of a row that is drawn, placed
    /// at the panel's margin.
    regions: Option<Arc<[VkBufferImageCopy2]>>,
    times: model::Times,
    built_ns: u64,
    encode_key: (VkFormat, Option<u32>),
    encoded: Vec<u32>,
    dynamic_rows: Vec<(usize, usize)>,
    generation: u64,
}

struct BenchmarkPanel {
    output: (u32, u32),
    layer: BenchmarkLayer,
    canvas: paint::Canvas,
    /// For a layer with no panel behind it: the only parts of the canvas that are copied.
    regions: Option<Arc<[VkBufferImageCopy2]>>,
}

static LANDING_HINT: Mutex<Option<Arc<BenchmarkAvailability>>> = Mutex::new(None);

pub fn set_landing_hint(availability: Option<BenchmarkAvailability>) {
    let mut hint = LANDING_HINT.lock().unwrap_or_else(|error| error.into_inner());
    if hint.as_deref() != availability.as_ref() {
        *hint = availability.map(Arc::new);
    }
}

impl BenchmarkLayer {
    pub(crate) fn for_present() -> Self {
        let benchmark = Self::choose(
            pengvin_loader::script_hook::benchmark_curtain_active(),
            results::snapshot,
        );
        if matches!(benchmark, Self::None)
            && let Some(reason) = pengvin_loader::script_hook::benchmark_preparation_error()
        {
            return Self::PreparationError(reason);
        }
        if matches!(benchmark, Self::None)
            && let Some(view) = pengvin_loader::keyboard_events::typing_view()
        {
            return Self::Typing(view);
        }
        if matches!(benchmark, Self::None)
            && pengvin_loader::keyboard_events::IN_MENU.load(std::sync::atomic::Ordering::Acquire)
            && let Some(hint) = LANDING_HINT.lock().unwrap_or_else(|error| error.into_inner()).clone()
        {
            return Self::Landing(hint);
        }
        benchmark
    }

    fn same_picture(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Curtain, Self::Curtain) => true,
            (Self::Landing(a), Self::Landing(b)) => Arc::ptr_eq(a, b),
            (Self::PreparationError(a), Self::PreparationError(b)) => Arc::ptr_eq(a, b),
            (Self::Typing(a), Self::Typing(b)) => a == b,
            (Self::Results(a, a_export, a_focus), Self::Results(b, b_export, b_focus)) => {
                Arc::ptr_eq(a, b) && Arc::ptr_eq(a_export, b_export) && a_focus == b_focus
            }
            _ => false,
        }
    }
}

fn partial_press() -> Option<pengvin_loader::keyboard_events::PartialPressView> {
    if pengvin_loader::keyboard_events::IN_MENU.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    pengvin_loader::keyboard_events::partial_press_view()
}

fn draw_overlay(
    surface: &pengvin_loader::mods::Overlay,
    mods: bool,
    partial: Option<&pengvin_loader::keyboard_events::PartialPressView>,
) {
    if mods {
        pengvin_loader::mods::overlay(surface);
    }
    if let Some(view) = partial {
        overlay::partial_press(surface, view);
    }
}

pub(crate) struct Hud {
    worker: Option<Worker>,
    worker_refused: bool,
    mod_images: overlay::Images,
    worker_on: bool,
    uploaded: Option<(Arc<SampledPanel>, Arc<NativeImage>)>,
    held: Vec<Option<Arc<NativeImage>>>,
    /// Separate upload/staging/held slots for mod overlays so they never overwrite or hide the F3 perf HUD.
    mod_uploaded: Option<(Arc<SampledPanel>, Arc<NativeImage>)>,
    mod_held: Vec<Option<Arc<NativeImage>>>,
    mod_staging: Vec<Option<VkBufferAlloc>>,
    benchmark_panel: Option<BenchmarkPanel>,
    benchmark_uploaded: Vec<Option<(VkFormat, bool)>>,
    /// One staging buffer a frame in flight: the present's fence says its copy is done.
    staging: Vec<Option<VkBufferAlloc>>,
    staging_gen: Vec<u64>,
    scratch: Vec<[u8; 3]>,
    panel_gen: u64,
    /// The benchmark layers' own staging, so their upload never rewrites or destroys the perf HUD's source.
    benchmark_staging: Vec<Option<VkBufferAlloc>>,
    /// The inline painter's clock, frames and panel for the frames AMD shows.
    started: Instant,
    frames: model::Frames,
    frame: u64,
    panel: Option<Panel>,
    sampler: stats::Sampler,
    /// The panel on the card for the frames AMD shows of one present. Its commands run on the queue after the
    /// present's, so the next present's copy into it waits for them with a barrier.
    shown: Option<VkBufferAlloc>,
    mod_shown: Option<VkBufferAlloc>,
}

/// The panel `Hud::record_held` left on the card, for `copy` onto each frame shown.
pub(crate) struct Held {
    pub buffer: VkBuffer,
    pub place: Place,
    pub size: VkExtent2D,
    /// Only these regions of the panel are copied, placed from the panel's top-left texel; `None` copies all of it.
    pub regions: Option<Arc<[VkBufferImageCopy2]>>,
}

/// Panels `Hud::record_held` left on the card, copied in order (mod overlay first, then F3 perf HUD on top).
#[derive(Default)]
pub(crate) struct HeldPanels {
    pub mod_overlay: Option<Held>,
    pub perf_hud: Option<Held>,
}

impl HeldPanels {
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Held> {
        self.mod_overlay.iter().chain(self.perf_hud.iter())
    }
}

/// Performance panels follow a corner. Mod overlays use output pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    Corner { corner: Corner, margin: u32 },
    Pixels(u32, u32),
}

impl Place {
    /// The panel's top-left texel on an `output` picture; `None` when the picture cannot hold the panel there.
    pub(crate) fn at(self, size: VkExtent2D, output: (u32, u32)) -> Option<(u32, u32)> {
        match self {
            Self::Corner { corner, margin } => corner_offset(corner, margin, size, output),
            Self::Pixels(x, y) => fits((x, y), size, output).then_some((x, y)),
        }
    }
}

/// A stretch of one row of a panel, in its pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub x: u32,
    pub y: u32,
    pub width: u32,
}

/// What `Hud::paint` left in a staging buffer.
struct Painted {
    buffer: VkBuffer,
    place: Place,
    size: VkExtent2D,
    regions: Option<Arc<[VkBufferImageCopy2]>>,
}

/// Where the panel's corner sits from the picture's, in pixels.
fn panel_margin(layout_scale: f32) -> u32 {
    (24.0 * layout_scale).round() as u32
}

/// A panel has few colours, and an HDR10 encode costs six `powf`: each colour is encoded once and then looked up,
/// until another colour takes its place in the table.
fn encode_pixels(dst: &mut [u32], src: &[[u8; 3]], encode: impl Fn([u8; 3]) -> u32) {
    let mut known = [(u32::MAX, 0); 1024]; // no colour has the top byte set
    for (texel, &[r, g, b]) in dst.iter_mut().zip(src) {
        let colour = u32::from_le_bytes([r, g, b, 0]);
        let entry = &mut known[(colour.wrapping_mul(0x9e37_79b1) >> 22) as usize];
        if entry.0 != colour {
            *entry = (colour, encode([r, g, b]));
        }
        *texel = entry.1;
    }
}

fn dynamic_row_ranges(layout: &layout::Layout) -> Vec<(usize, usize)> {
    let mut ranges = Vec::with_capacity(2);
    if let Some(graph) = &layout.graph {
        let (y0, y1) = graph.row_bounds(&layout.canvas, layout.scale);
        if y0 < y1 {
            ranges.push((y0, y1));
        }
    }
    if let Some(at) = layout.frame_at {
        let (y0, y1) = layout::frame_number_row_bounds(&layout.canvas, at);
        if y0 < y1 {
            ranges.push((y0, y1));
        }
    }
    ranges.sort_unstable_by_key(|&(y0, _)| y0);
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (y0, y1) in ranges {
        if let Some(last) = merged.last_mut()
            && y0 <= last.1
        {
            last.1 = last.1.max(y1);
        } else {
            merged.push((y0, y1));
        }
    }
    merged
}

/// What the present knows of the picture.
pub(crate) struct Picture {
    pub image: VkImage,
    pub extent: VkExtent2D,
    pub format: VkFormat,
    /// The image is HDR10 (ST 2084).
    pub pq: bool,
    /// With frame generation, the running count of frames it has shown.
    pub shown: Option<u64>,
    /// With our frame generation, the running count of frames made, real and generated.
    pub made: Option<u64>,
}

impl Picture {
    /// The panel's colours as this picture's texels: on an HDR10 one, white at the UI white (`display.hdr_ui_white`,
    /// else the compositor's reference white).
    fn encoder(&self) -> Option<impl Fn([u8; 3]) -> u32 + Copy> {
        encode::encoder(self.format, self.pq.then(|| crate::vk::hdr_settings::settings().ui_white))
    }
}

impl Hud {
    pub(crate) fn new(frames_in_flight: usize) -> Hud {
        Hud {
            worker: None,
            worker_refused: false,
            mod_images: overlay::Images::default(),
            worker_on: false,
            uploaded: None,
            held: vec![None; frames_in_flight],
            mod_uploaded: None,
            mod_held: vec![None; frames_in_flight],
            mod_staging: (0..frames_in_flight).map(|_| None).collect(),
            benchmark_panel: None,
            benchmark_uploaded: vec![None; frames_in_flight],
            staging: (0..frames_in_flight).map(|_| None).collect(),
            staging_gen: vec![0; frames_in_flight],
            scratch: Vec::new(),
            panel_gen: 0,
            benchmark_staging: (0..frames_in_flight).map(|_| None).collect(),
            started: Instant::now(),
            frames: model::Frames::default(),
            frame: 0,
            panel: None,
            sampler: stats::Sampler::default(),
            shown: None,
            mod_shown: None,
        }
    }

    /// One presented frame: samples the F3 performance HUD panel on the worker, uploads it and hands it to the
    /// composer as a plane. Dedicated strictly to the performance HUD; mod overlays use [`Self::prepare_mod_overlay`].
    pub(crate) fn prepare(
        &mut self,
        ctx: &'static VkContext,
        cmd: VkCommandBuffer,
        slot: usize,
        picture: &Picture,
        layer: &BenchmarkLayer,
        level: Level,
    ) -> Option<Plane<'_>> {
        self.held[slot] = None;
        let request = Request {
            level,
            output: (picture.extent.width, picture.extent.height),
            pq: picture.pq,
            shown: picture.shown,
            made: picture.made,
        };
        let enabled = enabled(level);
        if enabled && self.worker.is_none() && !self.worker_refused {
            self.worker = Worker::spawn(ctx);
            self.worker_refused = self.worker.is_none();
        }
        // Off costs nothing per present: the worker hears only the frame that turns it off.
        let was_on = std::mem::replace(&mut self.worker_on, enabled);
        if let Some(worker) = self.worker.as_ref()
            && (enabled || was_on)
            && worker.frames.try_send((crate::frame::monotonic_ns(), request)).is_err()
            && !enabled
        {
            // The worker missed the frame that turns it off: send it again next present.
            self.worker_on = true;
        }
        if !enabled || !matches!(layer, BenchmarkLayer::None) {
            return None;
        }
        let ready = self
            .worker
            .as_ref()?
            .panel
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .filter(|panel| panel.request.same_surface(request))
            .cloned()?;
        self.benchmark_panel = None;
        if self.uploaded.as_ref().is_none_or(|(panel, _)| !Arc::ptr_eq(panel, &ready)) {
            self.benchmark_uploaded[slot] = None;
            let image = Self::upload_panel(ctx, cmd, &mut self.staging[slot], &self.uploaded, &ready, "performance HUD")?;
            self.uploaded = Some((ready, image));
        }
        let (panel, image) = self.uploaded.as_ref()?;
        self.held[slot] = Some(Arc::clone(image));
        Some(Plane { image, space: crate::vk::compose::Space::Srgb, source: None, placement: Some(panel.placement), key: None })
    }

    /// Renders and uploads the mod overlay plane for this frame independently of the F3 performance HUD.
    pub(crate) fn prepare_mod_overlay(
        &mut self,
        ctx: &'static VkContext,
        cmd: VkCommandBuffer,
        slot: usize,
        picture: &Picture,
        layer: &BenchmarkLayer,
    ) -> Option<Plane<'_>> {
        self.mod_held[slot] = None;
        let (mods, partial) = (pengvin_loader::mods::has_overlay(), partial_press());
        if !matches!(layer, BenchmarkLayer::None) || (!mods && partial.is_none()) {
            return None;
        }
        let request = Request {
            level: Level::Off,
            output: (picture.extent.width, picture.extent.height),
            pq: picture.pq,
            shown: picture.shown,
            made: picture.made,
        };
        let ready =
            overlay::render(request, &mut self.mod_images, |surface| draw_overlay(surface, mods, partial.as_ref())).map(Arc::new)?;
        if self.mod_uploaded.as_ref().is_none_or(|(panel, _)| !Arc::ptr_eq(panel, &ready)) {
            let image = Self::upload_panel(ctx, cmd, &mut self.mod_staging[slot], &self.mod_uploaded, &ready, "mod overlay")?;
            self.mod_uploaded = Some((ready, image));
        }
        let (panel, image) = self.mod_uploaded.as_ref()?;
        self.mod_held[slot] = Some(Arc::clone(image));
        Some(Plane { image, space: crate::vk::compose::Space::Srgb, source: None, placement: Some(panel.placement), key: None })
    }

    /// The F3 performance HUD plane prepared for `slot`, if [`Self::prepare`] produced one on this present.
    pub(crate) fn perf_plane(&self, slot: usize) -> Option<Plane<'_>> {
        self.held.get(slot)?.as_ref()?;
        let (panel, image) = self.uploaded.as_ref()?;
        Some(Plane { image, space: crate::vk::compose::Space::Srgb, source: None, placement: Some(panel.placement), key: None })
    }

    /// The mod overlay plane prepared for `slot`, if [`Self::prepare_mod_overlay`] produced one on this present.
    pub(crate) fn mod_overlay_plane(&self, slot: usize) -> Option<Plane<'_>> {
        self.mod_held.get(slot)?.as_ref()?;
        let (panel, image) = self.mod_uploaded.as_ref()?;
        Some(Plane { image, space: crate::vk::compose::Space::Srgb, source: None, placement: Some(panel.placement), key: None })
    }

    fn upload_panel(
        ctx: &'static VkContext,
        cmd: VkCommandBuffer,
        staging: &mut Option<VkBufferAlloc>,
        uploaded: &Option<(Arc<SampledPanel>, Arc<NativeImage>)>,
        panel: &SampledPanel,
        label: &str,
    ) -> Option<Arc<NativeImage>> {
        let buffer = Self::buffer(ctx, staging, panel.pixels.len() as u64 * 4)?;
        unsafe {
            std::ptr::copy_nonoverlapping(panel.pixels.as_ptr().cast::<u8>(), buffer.mapped, panel.pixels.len() * 4);
        }
        let (width, height) = panel.size;
        let (image, previous) = if let Some((_, image)) = uploaded
            && (image.desc.width, image.desc.height) == panel.size
        {
            (Arc::clone(image), VK_IMAGE_LAYOUT_GENERAL)
        } else {
            let made = NativeImage::create(ctx, NativeImageDesc::tex2d(28, width, height, 1))
                .inspect_err(|error| tracing::warn!(%error, "{label} image unavailable")).ok()?;
            (Arc::new(made), VK_IMAGE_LAYOUT_UNDEFINED)
        };
        let to_transfer = |old, new, src_stage, src_access, dst_stage, dst_access| {
            crate::vk::retile::cmd_transition_image(ctx, cmd, image.image, VK_IMAGE_ASPECT_COLOR_BIT,
                old, new, src_stage, src_access, dst_stage, dst_access);
        };
        to_transfer(previous, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
            VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT, VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
            VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT);
        record_copy(ctx, cmd, buffer.buffer, image.image, (0, 0), VkExtent2D { width, height });
        to_transfer(VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_GENERAL,
            VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT,
            VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT, VK_ACCESS_2_SHADER_SAMPLED_READ_BIT);
        Some(image)
    }

    /// One presented frame: records the mod overlay and performance HUD copies into `cmd`, which the caller has
    /// left with the image ready to present. The slot's fence must have been waited for.
    pub(crate) fn record(&mut self, ctx: &VkContext, cmd: VkCommandBuffer, slot: usize, picture: &Picture) {
        let (mod_overlay, perf_hud) = self.paint(ctx, slot, picture);
        let output = (picture.extent.width, picture.extent.height);
        for painted in mod_overlay.into_iter().chain(perf_hud) {
            if let Some(at) = painted.place.at(painted.size, output) {
                copy(ctx, cmd, painted.buffer, picture.image, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, at, painted.size, output, painted.regions.as_deref());
            }
        }
    }

    /// One presented frame whose shown frames AMD draws later on the same queue: records each panel's copy into
    /// its device-local buffer in `cmd`, for `copy` onto each of them. The slot's fence must have been waited for.
    pub(crate) fn record_held(&mut self, ctx: &VkContext, cmd: VkCommandBuffer, slot: usize, picture: &Picture) -> HeldPanels {
        let (mod_painted, perf_painted) = self.paint(ctx, slot, picture);
        let mod_overlay = mod_painted.and_then(|p| Self::copy_to_held(ctx, cmd, &mut self.mod_shown, p, "mod overlay"));
        let perf_hud = perf_painted.and_then(|p| Self::copy_to_held(ctx, cmd, &mut self.shown, p, "performance HUD"));
        HeldPanels { mod_overlay, perf_hud }
    }

    fn copy_to_held(
        ctx: &VkContext,
        cmd: VkCommandBuffer,
        shown: &mut Option<VkBufferAlloc>,
        painted: Painted,
        label: &str,
    ) -> Option<Held> {
        let Painted { buffer: staging, place, size, regions } = painted;
        let bytes = u64::from(size.width) * u64::from(size.height) * 4;
        if shown.as_ref().is_none_or(|b| b.size < bytes) {
            if let Some(small) = shown.take() {
                // AMD's frames of earlier presents may still read it; a bigger panel is rare (a new level or size).
                let _ = ctx.graphics_queue().wait_idle(ctx);
                ctx.destroy_buffer_alloc(small);
            }
            let made = ctx.create_buffer(
                bytes,
                VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                false,
            );
            match made {
                Ok(buffer) => *shown = Some(buffer),
                Err(e) => {
                    tracing::warn!("{label}: no buffer for the frames shown: {e}");
                    return None;
                }
            }
        }
        let held = shown.as_ref()?.buffer;
        let barrier = |src_stage, src_access, dst_stage, dst_access| {
            let memory = VkMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                pNext: std::ptr::null(),
                srcStageMask: src_stage,
                srcAccessMask: src_access,
                dstStageMask: dst_stage,
                dstAccessMask: dst_access,
            };
            let info = VkDependencyInfo {
                sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                pNext: std::ptr::null(),
                dependencyFlags: 0,
                memoryBarrierCount: 1,
                pMemoryBarriers: &memory,
                bufferMemoryBarrierCount: 0,
                pBufferMemoryBarriers: std::ptr::null(),
                imageMemoryBarrierCount: 0,
                pImageMemoryBarriers: std::ptr::null(),
            };
            // SAFETY: a barrier in a command buffer being recorded.
            unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &info) };
        };
        // The frames AMD showed of the last present read `held` via vkCmdCopyBufferToImage on this queue.
        barrier(VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_NONE, VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT);
        let region = VkBufferCopy { srcOffset: 0, dstOffset: 0, size: bytes };
        // SAFETY: both buffers hold `bytes`; outside a render pass.
        unsafe { (ctx.dev.cmd_copy_buffer)(cmd, staging, held, 1, &region) };
        barrier(VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT, VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_READ_BIT);
        Some(Held { buffer: held, place, size, regions })
    }

    /// Counts the frame and paints both the mod overlay (if active) and the F3 performance HUD (if enabled)
    /// into their own staging buffers for `slot`.
    fn paint(&mut self, ctx: &VkContext, slot: usize, picture: &Picture) -> (Option<Painted>, Option<Painted>) {
        let now = self.started.elapsed().as_nanos() as u64;
        self.frames.frame(now, picture.shown, picture.made);
        self.frame += 1;
        let level = pengvin_core::hud::level();
        let mod_overlay = self.paint_mod_overlay(ctx, slot, picture);
        let perf_hud = self.paint_perf(ctx, slot, picture, level, now);
        (mod_overlay, perf_hud)
    }

    fn paint_mod_overlay(&mut self, ctx: &VkContext, slot: usize, picture: &Picture) -> Option<Painted> {
        let (mods, partial) = (pengvin_loader::mods::has_overlay(), partial_press());
        if !mods && partial.is_none() {
            return None;
        }
        let output = (picture.extent.width, picture.extent.height);
        let request = Request { level: Level::Off, output, pq: picture.pq, shown: picture.shown, made: picture.made };
        let panel = overlay::render(request, &mut self.mod_images, |surface| draw_overlay(surface, mods, partial.as_ref()))?;
        let bytes = panel.pixels.len() as u64 * 4;
        let buffer = Self::buffer(ctx, self.mod_staging.get_mut(slot)?, bytes)?;
        // SAFETY: the slot fence has completed and the staging allocation holds the whole crop.
        let dest = unsafe { std::slice::from_raw_parts_mut(buffer.mapped.cast::<u32>(), panel.pixels.len()) };
        overlay::for_copy(&panel, picture.format, buffer.buffer, dest)
    }

    fn paint_perf(&mut self, ctx: &VkContext, slot: usize, picture: &Picture, level: Level, now: u64) -> Option<Painted> {
        if level == Level::Off {
            self.panel = None;
            return None;
        }
        let encode = picture.encoder()?;
        let encode_key = (
            picture.format,
            picture.pq.then(|| crate::vk::hdr_settings::settings().ui_white.to_bits()),
        );
        let output = (picture.extent.width, picture.extent.height);
        if self.panel.as_ref().is_none_or(|p| p.level != level || p.output != output || now - p.built_ns >= REFRESH_NS) {
            let times = self.frames.times();
            let stats = self.sampler.gather(ctx, output, picture.pq, level);
            let layout = layout::lay_out(level, font::atlas_for_rows(output.1), &times, &stats);
            // Built with the panel, a few times a second, not for each frame it is copied onto.
            let regions = layout.alpha.as_deref().map(|alpha| {
                let runs = encode::drawn_runs(alpha, layout.canvas.width);
                run_regions(&runs, layout.canvas.width as u32).into()
            });
            let dynamic_rows = dynamic_row_ranges(&layout);
            let mut encoded = self.panel.take().map(|p| p.encoded).unwrap_or_default();
            encoded.resize(layout.canvas.pixels.len(), 0);
            encode_pixels(&mut encoded, &layout.canvas.pixels, encode);
            self.panel_gen += 1;
            self.panel = Some(Panel {
                level,
                output,
                layout,
                regions,
                times,
                built_ns: now,
                encode_key,
                encoded,
                dynamic_rows,
                generation: self.panel_gen,
            });
        } else if let Some(panel) = self.panel.as_mut()
            && panel.encode_key != encode_key
        {
            panel.encoded.resize(panel.layout.canvas.pixels.len(), 0);
            encode_pixels(&mut panel.encoded, &panel.layout.canvas.pixels, encode);
            panel.encode_key = encode_key;
            self.panel_gen += 1;
            panel.generation = self.panel_gen;
        }
        let panel = self.panel.as_ref()?;

        let still = &panel.layout.canvas;
        let place = Place::Corner { corner: appearance().look.corner, margin: panel_margin(panel.layout.scale) };
        let (width, height) = (still.width as u32, still.height as u32);
        place.at(VkExtent2D { width, height }, output)?; // the picture cannot hold this level

        let bytes = u64::from(width) * u64::from(height) * 4;
        let store = Self::upload_store(&mut self.staging, &mut self.benchmark_staging, slot, &BenchmarkLayer::None)?;
        let prev_mapped = store.as_ref().map(|b| b.mapped);
        let buffer = Self::buffer(ctx, store, bytes)?;
        let buffer_recreated = prev_mapped != Some(buffer.mapped);
        // SAFETY: the buffer is mapped, host coherent and at least `bytes` long, and the card is
        // done with it: its slot's fence was waited for.
        let texels = unsafe { std::slice::from_raw_parts_mut(buffer.mapped.cast::<u32>(), still.pixels.len()) };
        if buffer_recreated || self.staging_gen.get(slot).copied().unwrap_or(0) != panel.generation {
            texels.copy_from_slice(&panel.encoded);
            if let Some(slot_gen) = self.staging_gen.get_mut(slot) {
                *slot_gen = panel.generation;
            }
        }
        if !panel.dynamic_rows.is_empty() {
            if self.scratch.len() != still.pixels.len() {
                self.scratch.resize(still.pixels.len(), [0; 3]);
            }
            let row_w = still.width;
            for &(y0, y1) in &panel.dynamic_rows {
                let start = y0 * row_w;
                let end = y1 * row_w;
                self.scratch[start..end].copy_from_slice(&still.pixels[start..end]);
            }
            // This copy is not blended, so the background is not told apart.
            let mut canvas = paint::Canvas {
                width: still.width,
                height: still.height,
                pixels: std::mem::take(&mut self.scratch),
                atlas: still.atlas,
                surface: None,
            };
            if let Some(graph) = &panel.layout.graph {
                graph.draw(&mut canvas, &self.frames.columns(graph.columns()), &panel.times, panel.layout.scale);
            }
            if let Some(at) = panel.layout.frame_at {
                layout::frame_number(&mut canvas, at, panel.layout.tracking_64, self.frame);
            }
            self.scratch = canvas.pixels;
            for &(y0, y1) in &panel.dynamic_rows {
                let start = y0 * row_w;
                let end = y1 * row_w;
                encode_pixels(&mut texels[start..end], &self.scratch[start..end], encode);
            }
        }
        Some(Painted { buffer: buffer.buffer, place, size: VkExtent2D { width, height }, regions: panel.regions.clone() })
    }

    pub(crate) fn record_benchmark(
        &mut self,
        ctx: &VkContext,
        cmd: VkCommandBuffer,
        slot: usize,
        picture: &Picture,
        layer: BenchmarkLayer,
    ) -> bool {
        if matches!(layer, BenchmarkLayer::None) {
            return false;
        }
        let Some(encode) = picture.encoder() else {
            return false;
        };
        let output = (picture.extent.width, picture.extent.height);
        if self
            .benchmark_panel
            .as_ref()
            .is_none_or(|panel| panel.output != output || !panel.layer.same_picture(&layer))
        {
            let mut regions = None;
            let canvas = match &layer {
                BenchmarkLayer::Curtain => results::curtain(output),
                BenchmarkLayer::Landing(availability) => layout::landing_hint(output, availability),
                BenchmarkLayer::PreparationError(reason) => {
                    layout::benchmark_hint(output, "Benchmark could not start", Some(reason))
                }
                BenchmarkLayer::Typing(view) => {
                    let (canvas, alpha) = layout::typing_panel(output, *view);
                    let runs = encode::drawn_runs(&alpha, canvas.width);
                    regions = Some(block_regions(&runs, canvas.width as u32).into());
                    canvas
                }

                BenchmarkLayer::Results(report, export, focus) => {
                    results::paint(report, export, *focus, output)
                }
                BenchmarkLayer::None => unreachable!(),
            };
            self.benchmark_panel = Some(BenchmarkPanel {
                output,
                layer,
                canvas,
                regions,
            });
            self.benchmark_uploaded.fill(None);
        }
        let panel = self.benchmark_panel.as_ref().unwrap();
        let canvas = &panel.canvas;
        let bytes = canvas.pixels.len() as u64 * 4;
        let store = Self::upload_store(&mut self.staging, &mut self.benchmark_staging, slot, &panel.layer);
        let Some(store) = store else {
            return false;
        };
        let Some(buffer) = Self::buffer(ctx, store, bytes) else {
            return false;
        };
        let encoding = (picture.format, picture.pq);
        if self.benchmark_uploaded[slot] != Some(encoding) {
            upload(buffer, canvas, encode);
            self.benchmark_uploaded[slot] = Some(encoding);
        }
        let (width, height) = (canvas.width as u32, canvas.height as u32);
        let offset = if matches!(panel.layer, BenchmarkLayer::Landing(_) | BenchmarkLayer::PreparationError(_)) {
            let margin = output.1 / 24;
            (margin.min(output.0 - width), (output.1 - height).saturating_sub(margin))
        } else if matches!(panel.layer, BenchmarkLayer::Typing(_)) {
            // Low in the middle, clear of the title's prompts in the corner.
            ((output.0 - width) / 2, (output.1 - height).saturating_sub(output.1 / 10))
        } else {
            ((output.0 - width) / 2, (output.1 - height) / 2)
        };
        copy(
            ctx,
            cmd,
            buffer.buffer,
            picture.image,
            VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
            offset,
            VkExtent2D { width, height },
            output,
            panel.regions.as_deref(),
        );
        matches!(panel.layer, BenchmarkLayer::Curtain)
    }

    /// The staging slot a picture painted through this layer uploads from. A benchmark layer has its own
    /// buffers: its canvas may be bigger than the perf HUD's, and its upload runs in the same command buffer.
    fn upload_store<'a>(
        staging: &'a mut [Option<VkBufferAlloc>],
        benchmark_staging: &'a mut [Option<VkBufferAlloc>],
        slot: usize,
        layer: &BenchmarkLayer,
    ) -> Option<&'a mut Option<VkBufferAlloc>> {
        let buffers = if matches!(layer, BenchmarkLayer::None) { staging } else { benchmark_staging };
        buffers.get_mut(slot)
    }

    fn buffer<'a>(
        ctx: &VkContext,
        held: &'a mut Option<VkBufferAlloc>,
        bytes: u64,
    ) -> Option<&'a VkBufferAlloc> {
        if held.as_ref().is_none_or(|b| b.size < bytes) {
            if let Some(small) = held.take() {
                ctx.destroy_buffer_alloc(small);
            }
            let made = ctx.create_buffer(
                bytes,
                VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                false,
            );
            match made {
                Ok(buffer) => *held = Some(buffer),
                Err(e) => {
                    tracing::warn!("performance HUD: no staging buffer: {e}");
                    return None;
                }
            }
        }
        held.as_ref().filter(|b| !b.mapped.is_null())
    }

    /// The card must be idle.
    pub(crate) fn destroy(&mut self, ctx: &VkContext) {
        self.held.fill(None);
        self.uploaded = None;
        self.mod_held.fill(None);
        self.mod_uploaded = None;
        for held in self
            .staging
            .iter_mut()
            .chain(self.mod_staging.iter_mut())
            .chain(self.benchmark_staging.iter_mut())
        {
            if let Some(buffer) = held.take() {
                ctx.destroy_buffer_alloc(buffer);
            }
        }
        if let Some(buffer) = self.shown.take() {
            ctx.destroy_buffer_alloc(buffer);
        }
        if let Some(buffer) = self.mod_shown.take() {
            ctx.destroy_buffer_alloc(buffer);
        }
    }

    pub(crate) fn invalidate_upload(&mut self) {
        self.uploaded = None;
        self.mod_uploaded = None;
    }
}

fn upload(buffer: &VkBufferAlloc, canvas: &paint::Canvas, encode: impl Fn([u8; 3]) -> u32) {
    // SAFETY: the mapped, coherent buffer holds the canvas and its slot fence has completed.
    let texels =
        unsafe { std::slice::from_raw_parts_mut(buffer.mapped.cast::<u32>(), canvas.pixels.len()) };
    let mut last = ([0; 3], encode([0; 3]));
    for (texel, &pixel) in texels.iter_mut().zip(&canvas.pixels) {
        if pixel != last.0 {
            last = (pixel, encode(pixel));
        }
        *texel = last.1;
    }
}

/// Copies the panel in `buffer` onto `image` at `offset`, leaving the image in `layout`: all of it, or only
/// `regions`, which carry their own place on the image.
#[allow(clippy::too_many_arguments)]
pub(crate) fn copy(
    ctx: &VkContext,
    cmd: VkCommandBuffer,
    buffer: VkBuffer,
    image: VkImage,
    layout: VkImageLayout,
    offset: (u32, u32),
    size: VkExtent2D,
    output: (u32, u32),
    regions: Option<&[VkBufferImageCopy2]>,
) {
    let Some(copies) = copies(offset, size, output, regions) else {
        return;
    };
    // With `run --profiling`: the cpu that recording the mini line's copy takes, a frame, and its region count.
    let _copying = regions.map(|regions| pengvin_probe::span!("hud: the mini line is copied onto a frame", regions.len()));
    let transition = |old, new, src_access, dst_access| {
        crate::vk::retile::cmd_transition_image(
            ctx,
            cmd,
            image,
            VK_IMAGE_ASPECT_COLOR_BIT,
            old,
            new,
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            src_access,
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            dst_access,
        );
    };
    transition(
        layout,
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        VK_ACCESS_2_MEMORY_WRITE_BIT,
        VK_ACCESS_2_TRANSFER_WRITE_BIT,
    );
    record_copies(ctx, cmd, buffer, image, copies.regions());
    transition(
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        layout,
        VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_ACCESS_2_MEMORY_READ_BIT,
    );
}

fn record_copy(
    ctx: &VkContext,
    cmd: VkCommandBuffer,
    buffer: VkBuffer,
    image: VkImage,
    offset: (u32, u32),
    size: VkExtent2D,
) {
    record_copies(ctx, cmd, buffer, image, &[region(0, 0, offset, size)]);
}

/// A panel of `size` at `offset` lies inside an `output` picture.
fn fits(offset: (u32, u32), size: VkExtent2D, output: (u32, u32)) -> bool {
    u64::from(offset.0) + u64::from(size.width) <= u64::from(output.0)
        && u64::from(offset.1) + u64::from(size.height) <= u64::from(output.1)
}

/// What a copy of a panel records.
enum Copies {
    Whole(VkBufferImageCopy2),
    Only(Vec<VkBufferImageCopy2>),
}

impl Copies {
    fn regions(&self) -> &[VkBufferImageCopy2] {
        match self {
            Copies::Whole(region) => std::slice::from_ref(region),
            Copies::Only(regions) => regions,
        }
    }
}

/// The copy of a `size` panel at `offset` onto an `output` picture: all of it, or only `regions` (placed from
/// the panel's top-left texel), moved to `offset`; `None` when the picture cannot hold the panel or no region is
/// drawn.
fn copies(
    offset: (u32, u32),
    size: VkExtent2D,
    output: (u32, u32),
    regions: Option<&[VkBufferImageCopy2]>,
) -> Option<Copies> {
    if !fits(offset, size, output) {
        return None;
    }
    match regions {
        None => Some(Copies::Whole(region(0, 0, offset, size))),
        Some([]) => None,
        Some(regions) => Some(Copies::Only(
            regions
                .iter()
                .map(|region| {
                    let mut moved = *region;
                    moved.imageOffset.x += offset.0 as i32;
                    moved.imageOffset.y += offset.1 as i32;
                    moved
                })
                .collect(),
        )),
    }
}

/// A copy of `size` texels from `buffer_offset` in a buffer `row_length` texels wide (0: as wide as `size`)
/// to `offset` in the image.
fn region(buffer_offset: u64, row_length: u32, offset: (u32, u32), size: VkExtent2D) -> VkBufferImageCopy2 {
    VkBufferImageCopy2 {
        sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
        pNext: std::ptr::null(),
        bufferOffset: buffer_offset,
        bufferRowLength: row_length,
        bufferImageHeight: 0,
        imageSubresource: VkImageSubresourceLayers {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            mipLevel: 0,
            baseArrayLayer: 0,
            layerCount: 1,
        },
        imageOffset: VkOffset3D {
            x: offset.0 as i32,
            y: offset.1 as i32,
            z: 0,
        },
        imageExtent: VkExtent3D {
            width: size.width,
            height: size.height,
            depth: 1,
        },
    }
}

/// One copy region a run: its texels in a panel `width` texels wide, to the same place from the panel's
/// top-left texel (`copies` moves them to where the panel goes).
fn run_regions(runs: &[Run], width: u32) -> Vec<VkBufferImageCopy2> {
    runs.iter()
        .map(|run| {
            let texel = u64::from(run.y) * u64::from(width) + u64::from(run.x);
            region(texel * 4, width, (run.x, run.y), VkExtent2D { width: run.width, height: 1 })
        })
        .collect()
}

/// `run_regions` with fewer copies: a run that the row above also has, from the same column and as wide,
/// is one block with it. `runs` come a row at a time, top to bottom.
fn block_regions(runs: &[Run], width: u32) -> Vec<VkBufferImageCopy2> {
    // (x, y, width, height) of each block; `open` are the ones the last row reached.
    let mut blocks: Vec<(u32, u32, u32, u32)> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut at = 0;
    while at < runs.len() {
        let y = runs[at].y;
        let mut reached = Vec::new();
        while at < runs.len() && runs[at].y == y {
            let run = &runs[at];
            let above = open.iter().copied().find(|&block| {
                let (x, top, w, h) = blocks[block];
                x == run.x && w == run.width && top + h == y
            });
            reached.push(match above {
                Some(block) => {
                    blocks[block].3 += 1;
                    block
                }
                None => {
                    blocks.push((run.x, y, run.width, 1));
                    blocks.len() - 1
                }
            });
            at += 1;
        }
        open = reached;
    }
    blocks
        .into_iter()
        .map(|(x, y, w, h)| {
            let texel = u64::from(y) * u64::from(width) + u64::from(x);
            region(texel * 4, width, (x, y), VkExtent2D { width: w, height: h })
        })
        .collect()
}

fn record_copies(ctx: &VkContext, cmd: VkCommandBuffer, buffer: VkBuffer, image: VkImage, regions: &[VkBufferImageCopy2]) {
    let info = VkCopyBufferToImageInfo2 {
        sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
        pNext: std::ptr::null(),
        srcBuffer: buffer,
        dstImage: image,
        dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        regionCount: regions.len() as u32,
        pRegions: regions.as_ptr(),
    };
    // SAFETY: outside a render pass, the buffer holds the regions and the regions are inside the image.
    unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &info) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_that_share_a_table_entry_keep_their_own_texels() {
        let colours: Vec<[u8; 3]> = (0..4096u32).map(|c| [c as u8, (c >> 8) as u8, 0]).collect();
        let shown: Vec<[u8; 3]> = colours.iter().chain(&colours).copied().collect();
        let encode = |[r, g, b]: [u8; 3]| u32::from_be_bytes([255, r, g, b]);
        let mut texels = vec![0; shown.len()];
        encode_pixels(&mut texels, &shown, encode);
        for (texel, colour) in texels.into_iter().zip(shown) {
            assert_eq!(texel, encode(colour), "{colour:?}");
        }
    }

    #[test]
    fn runs_one_under_the_other_are_copied_as_one_block() {
        let run = |x, y, width| Run { x, y, width };
        // Two rows of the same run, a second run beside the lower one, then the same run after a gap.
        let blocks = block_regions(&[run(2, 0, 3), run(2, 1, 3), run(7, 1, 1), run(2, 3, 3)], 10);
        let seen: Vec<_> = blocks
            .iter()
            .map(|b| (b.imageOffset.x, b.imageOffset.y, b.imageExtent.width, b.imageExtent.height, b.bufferOffset, b.bufferRowLength))
            .collect();
        assert_eq!(seen, [(2, 0, 3, 2, 8, 10), (7, 1, 1, 1, 68, 10), (2, 3, 3, 1, 128, 10)]);

        let view = pengvin_loader::keyboard_events::TypingView { word: "GLUTES", typed: 2, lowering: false, waiting: false };
        let (canvas, alpha) = layout::typing_panel((2560, 1440), view);
        let runs = encode::drawn_runs(&alpha, canvas.width);
        let blocks = block_regions(&runs, canvas.width as u32);
        let texels = |regions: &[VkBufferImageCopy2]| regions.iter().map(|r| r.imageExtent.width * r.imageExtent.height).sum::<u32>();
        assert_eq!(texels(&blocks), texels(&run_regions(&runs, canvas.width as u32)), "the blocks hold what the runs do");
        assert!(blocks.len() < runs.len());
    }

    #[test]
    fn benchmark_layer_stages_its_pixels_apart_from_the_performance_hud_slot() {
        // Arrange: the two stores a single present slot uses.
        let mut hud = Hud::new(2);
        // Act: ask for the same slot as the perf HUD and as a benchmark layer.
        let performance = std::ptr::from_mut(
            Hud::upload_store(&mut hud.staging, &mut hud.benchmark_staging, 0, &BenchmarkLayer::None).unwrap(),
        );
        let benchmark = std::ptr::from_mut(
            Hud::upload_store(&mut hud.staging, &mut hud.benchmark_staging, 0, &BenchmarkLayer::Curtain).unwrap(),
        );
        // Assert: distinct buffers, so the benchmark upload cannot destroy or rewrite the perf HUD's copy source.
        assert_ne!(
            performance, benchmark,
            "the benchmark layer shares the performance HUD's staging slot"
        );
    }

    #[test]
    fn mod_overlay_and_performance_hud_do_not_suppress_each_other() {
        // Arrange: a HUD with 2 in-flight slots, a mod overlay panel, and a performance HUD panel.
        let mut hud = Hud::new(2);
        let perf_staging = std::ptr::from_mut(&mut hud.staging[0]);
        let mod_staging = std::ptr::from_mut(&mut hud.mod_staging[0]);
        let bench_staging = std::ptr::from_mut(&mut hud.benchmark_staging[0]);
        assert_ne!(perf_staging, mod_staging, "mod overlay must not share perf HUD staging slot");
        assert_ne!(mod_staging, bench_staging, "mod overlay must not share benchmark staging slot");
        assert_eq!(hud.held.len(), 2);
        assert_eq!(hud.mod_held.len(), 2);

        let output = (1920, 1080);
        let request = Request { level: Level::Fps, output, pq: false, shown: None, made: None };
        let mod_panel = overlay::render(request, &mut hud.mod_images, |d| unsafe {
            (d.rect)(d.ctx, 40.0, 40.0, 20.0, 10.0, 1.0, 0.0, 0.0, 1.0, 0.0);
        })
        .expect("mod overlay renders a panel");
        let mut mod_pixels = vec![0u32; mod_panel.pixels.len()];
        let mod_painted = overlay::for_copy(
            &mod_panel,
            VK_FORMAT_R8G8B8A8_UNORM,
            101,
            &mut mod_pixels,
        )
        .expect("mod overlay encodes for direct copy");

        let perf_layout = layout::lay_out(
            Level::Fps,
            font::atlas_for_rows(output.1),
            &model::Times::default(),
            &layout::Stats::default(),
        );
        let perf_size = VkExtent2D {
            width: perf_layout.canvas.width as u32,
            height: perf_layout.canvas.height as u32,
        };
        let perf_place = Place::Corner {
            corner: Corner::TopLeft,
            margin: panel_margin(perf_layout.scale),
        };
        assert!(perf_place.at(perf_size, output).is_some());
        assert!(mod_painted.place.at(mod_painted.size, output).is_some());

        // Act: collect both panels into HeldPanels as record_held does for framegen / direct copy.
        let both = HeldPanels {
            mod_overlay: Some(Held {
                buffer: mod_painted.buffer,
                place: mod_painted.place,
                size: mod_painted.size,
                regions: mod_painted.regions,
            }),
            perf_hud: Some(Held {
                buffer: 202,
                place: perf_place,
                size: perf_size,
                regions: None,
            }),
        };

        // Assert: both panels are yielded, with mod overlay first and F3 perf HUD on top.
        let buffers: Vec<VkBuffer> = both.iter().map(|h| h.buffer).collect();
        assert_eq!(buffers, [101, 202], "both mod overlay and perf HUD must be copied, perf HUD last");

        // Also check single-panel cases work independently.
        let mod_only = HeldPanels {
            mod_overlay: both.mod_overlay,
            perf_hud: None,
        };
        assert_eq!(mod_only.iter().map(|h| h.buffer).collect::<Vec<_>>(), [101]);

        let perf_only = HeldPanels {
            mod_overlay: None,
            perf_hud: both.perf_hud,
        };
        assert_eq!(perf_only.iter().map(|h| h.buffer).collect::<Vec<_>>(), [202]);
    }

    fn appearance(alpha: Option<f32>, scale: f32, corner: Corner) -> Appearance {
        Appearance { look: Look { alpha, background: 1.0, scale, corner }.bounded(), upscaler: "-", ray_tracing: ("", ""), build: "" }
    }

    #[test]
    fn alpha_premultiplies_the_panel_and_scale_changes_its_footprint() {
        let atlas = font::atlas_for_rows(1080);
        let canvas = paint::Canvas::new(100, 200, paint::Colour(200, 80, 40, 255), atlas);
        let appearance = appearance(Some(0.5), 1.5, Corner::TopLeft);
        for level in [Level::Mini, Level::Fps, Level::Frame, Level::Full, Level::Ultra] {
            let pixels = encode::plane_pixels(&canvas, appearance.opacity(level), appearance.background(), None);
            assert_eq!(pixels[0], [100, 40, 20, 128]);
        }
        let [left, top, right, bottom] = appearance.placement(&canvas, 1.0, (800, 600));
        assert_eq!(((right - left) * 800.0).round(), 150.0);
        assert_eq!(((bottom - top) * 600.0).round(), 300.0);
        let [_, _, right, bottom] = appearance.placement(&canvas, 1.0, (130, 170));
        assert!(right <= 1.0 && bottom <= 1.0);
    }

    #[test]
    fn the_panel_sits_its_margin_in_from_the_corner_it_is_set_to() {
        // Arrange: a 100 x 50 panel at scale 1 (margin 24) on an 800 x 600 picture, and on one only just big enough.
        let atlas = font::atlas_for_rows(1080);
        let canvas = paint::Canvas::new(100, 50, paint::Colour(0, 0, 0, 255), atlas);
        let cases = [
            ("top left", Corner::TopLeft, (800, 600), [24.0, 24.0, 124.0, 74.0]),
            ("top right", Corner::TopRight, (800, 600), [676.0, 24.0, 776.0, 74.0]),
            ("bottom left", Corner::BottomLeft, (800, 600), [24.0, 526.0, 124.0, 576.0]),
            ("bottom right", Corner::BottomRight, (800, 600), [676.0, 526.0, 776.0, 576.0]),
            ("bottom right, a picture that holds the panel and one margin", Corner::BottomRight, (124, 74), [0.0, 0.0, 100.0, 50.0]),
        ];
        for (name, corner, output, want) in cases {
            // Act
            let placed = appearance(None, 1.0, corner).placement(&canvas, 1.0, output);
            // Assert: in pixels of the picture.
            let (w, h) = (output.0 as f32, output.1 as f32);
            let got = [placed[0] * w, placed[1] * h, placed[2] * w, placed[3] * h].map(f32::round);
            assert_eq!(got, want, "case {name}");
        }
    }

    #[test]
    fn a_copied_panel_lands_its_margin_in_from_its_corner_or_not_at_all() {
        let size = VkExtent2D { width: 6, height: 3 };
        let cases = [
            ("top left", Corner::TopLeft, (20, 10), Some((2, 2))),
            ("top right", Corner::TopRight, (20, 10), Some((12, 2))),
            ("bottom left", Corner::BottomLeft, (20, 10), Some((2, 5))),
            ("bottom right", Corner::BottomRight, (20, 10), Some((12, 5))),
            ("bottom right, panel and one margin fill the picture", Corner::BottomRight, (8, 5), Some((0, 0))),
            ("a picture narrower than the panel and its margin", Corner::TopRight, (7, 10), None),
            ("a picture shorter than the panel and its margin", Corner::BottomLeft, (20, 4), None),
        ];
        for (name, corner, output, want) in cases {
            assert_eq!(Place::Corner { corner, margin: 2 }.at(size, output), want, "case {name}");
        }
    }

    #[test]
    fn a_look_out_of_range_is_brought_into_it() {
        let look = |alpha, background, scale| Look { alpha, background, scale, corner: Corner::TopLeft }.bounded();
        let cases = [
            ("in range stays", look(Some(0.4), 0.3, 1.5), (Some(0.4), 0.3, 1.5)),
            ("above the top", look(Some(3.0), 2.0, 9.0), (Some(1.0), 1.0, 2.0)),
            ("below the bottom", look(Some(-1.0), -1.0, 0.1), (Some(0.0), 0.0, 0.5)),
            ("not a number is the default", look(Some(f32::NAN), f32::NAN, f32::INFINITY), (None, 1.0, 1.0)),
        ];
        for (name, got, want) in cases {
            assert_eq!((got.alpha, got.background, got.scale), want, "case {name}");
        }
    }

    #[test]
    fn a_panel_is_copied_only_where_the_picture_holds_it_and_each_texel_lands_under_its_place() {
        // Arrange: a 6 x 3 panel at a margin of 2 that draws the last two columns of its first row and all of
        // its last row.
        let (size, margin) = (VkExtent2D { width: 6, height: 3 }, 2);
        #[rustfmt::skip]
        let alpha = [
            0, 0, 0, 0, 255, 255,
            0, 0, 0, 0, 0, 0,
            255, 255, 255, 255, 255, 255,
        ];
        let runs = encode::drawn_runs(&alpha, 6);
        let drawn = run_regions(&runs, size.width);
        let staging = u64::from(size.width) * u64::from(size.height) * 4;
        let drawn = Some(drawn.as_slice());
        let cases = [
            ("panel and margin fill the picture exactly", (8, 5), drawn, Some(2)),
            ("one pixel too narrow", (7, 5), drawn, None),
            ("one pixel too short", (8, 4), drawn, None),
            ("a whole panel on an odd-sized picture", (9, 7), None, Some(1)),
            ("a whole panel that does not fit", (7, 7), None, None),
            ("no region drawn", (8, 5), Some(&[][..]), None),
        ];
        for (name, output, regions, want) in cases {
            // Act
            let got = copies((margin, margin), size, output, regions);
            // Assert: what is recorded, and that every region reads inside the staging buffer and writes inside
            // the picture, at its panel texel's place under the margin.
            assert_eq!(got.as_ref().map(|copies| copies.regions().len()), want, "case {name}");
            for region in got.as_ref().map_or(&[][..], Copies::regions) {
                let row = if region.bufferRowLength == 0 { region.imageExtent.width } else { region.bufferRowLength };
                let (w, h) = (region.imageExtent.width, region.imageExtent.height);
                let last = region.bufferOffset + (u64::from(h - 1) * u64::from(row) + u64::from(w)) * 4;
                assert!(last <= staging, "case {name}: reads to {last} of {staging} staged bytes");
                let (x, y) = (region.imageOffset.x as u32, region.imageOffset.y as u32);
                assert!(x + w <= output.0 && y + h <= output.1, "case {name}: writes past {output:?}");
                let texel = (region.bufferOffset / 4) as u32;
                assert_eq!((texel % size.width + margin, texel / size.width + margin), (x, y), "case {name}");
            }
        }
    }
}
