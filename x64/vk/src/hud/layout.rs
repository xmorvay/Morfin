//! where everything of the HUD goes. lengths are in HUD units (a pixel at 1080 rows).

#[cfg(windows)]
use super::Level;

use super::font::{Atlas, Font};
use super::model::Times;
use super::paint::{Align, Canvas, Colour};
use super::theme::{ACCENT, DISABLED, LINE, MUTED, OK, PAGE, TEXT, WARN, WELL};


#[cfg(windows)]
const RAM_LABEL: &str = "Private RAM";
#[cfg(windows)]
const PARTS: [(&str, Colour); 3] = [("Streamed", ACCENT), ("Textures", OK), ("Other", MUTED)];

/// what the host measured, read a few times a second. zero or empty is not known and is left out.
#[derive(Clone, Default)]
pub(crate) struct Stats {
    pub output: (u32, u32),
    pub hdr: bool,
    pub card_busy_percent: Option<u32>,
    pub card_power_w: Option<f32>,
    pub card_mhz: Option<u32>,
    pub vram_used: u64,
    pub vram_total: u64,
    /// allocator origins in the order of [`PARTS`].
    pub vram_parts: [u64; 3],
    pub evicted: u64,
    /// VmRSS: the resident anon, file-backed and shared pages of this process.
    pub ram_used: u64,
    pub adapter: String,
    pub upscaler_configured: &'static str,
    pub upscaler: Option<Upscaler>,
    pub upscaler_active: Option<bool>,
    pub framegen_configured: bool,
    pub framegen_active: Option<bool>,
    /// the frame generation AMD's DLL runs: "FSR 4.0.1" and its method, "ML".
    pub frame_generation: Option<(String, String)>,
    /// `display.ray_tracing` as it is now, "On", "Off" or "Custom", and Custom's traced parts.
    pub ray_tracing: (&'static str, &'static str),
    /// the build's short revision.
    pub build: &'static str,
}

/// the upscaler the title's upscaling runs on, and the sizes of its last upscaling (zero before the first).
#[derive(Clone, Default)]
pub(crate) struct Upscaler {
    /// "FSR 4.1.2".
    pub name: String,
    /// "Quality · FP8".
    pub note: String,
    pub render: (u32, u32),
    pub output: (u32, u32),
}

pub(crate) struct Graph {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    bar: i32,
    /// guide lines: row, label.
    guides: Vec<(i32, String)>,
    right: i32,
}

impl Graph {
    pub(crate) fn columns(&self) -> usize {
        (self.w / self.bar) as usize
    }

    /// drawn over a copy of the static panel every frame.
    pub(crate) fn draw(&self, canvas: &mut Canvas, columns: &[u64], times: &Times, scale: f32) {
        canvas.fill(self.x, self.y, self.w, self.h, WELL);
        let full_ns = f64::from(times.ceiling_ms.max(1.0)) * 1e6;
        let median_ns = f64::from(times.p50_ms) * 1e6;
        let cap = ((1.5 * scale).round() as i32).max(1);
        for (i, &ns) in columns.iter().enumerate() {
            if ns == 0 {
                continue;
            }
            let h = ((ns as f64 / full_ns * f64::from(self.h)).round() as i32).clamp(1, self.h);
            // frames carry the accent; a late frame the warning, the worst of them full white.
            let c = if median_ns > 0.0 && ns as f64 > median_ns * 2.5 {
                TEXT
            } else if median_ns > 0.0 && ns as f64 > median_ns * 1.5 {
                WARN
            } else {
                ACCENT
            };
            let x = self.x + i as i32 * self.bar;
            canvas.rect(x, self.y + self.h - h, self.bar, h, c.alpha(64));
            canvas.rect(x, self.y + self.h - h, self.bar, cap.min(h), c);
        }
        let hair = (scale.round() as i32).max(1);
        for (row, label) in &self.guides {
            canvas.rect(self.x, *row, self.w + (4.0 * scale) as i32, hair, LINE);
            canvas.text(self.right, row + (4.0 * scale) as i32, Font::Caps, label, DISABLED, Align::Right, 0);
        }
    }

    pub(crate) fn row_bounds(&self, canvas: &Canvas, scale: f32) -> (usize, usize) {
        let mut y0 = self.y;
        let mut y1 = self.y + self.h;
        let hair = (scale.round() as i32).max(1);
        let label_offset = (4.0 * scale) as i32;
        for (row, label) in &self.guides {
            y0 = y0.min(*row);
            y1 = y1.max(*row + hair);
            let (ly0, ly1) = canvas.text_row_bounds(row + label_offset, Font::Caps, label);
            if ly0 < ly1 {
                y0 = y0.min(ly0 as i32);
                y1 = y1.max(ly1 as i32);
            }
        }
        let lo = y0.clamp(0, canvas.height as i32) as usize;
        let hi = y1.clamp(0, canvas.height as i32) as usize;
        if lo >= hi { (0, 0) } else { (lo, hi) }
    }
}

pub(crate) struct Layout {
    pub canvas: Canvas,
    pub graph: Option<Graph>,
    /// right edge and baseline of the frame number.
    pub frame_at: Option<(i32, i32)>,
    pub scale: f32,
    pub tracking_64: i32,
    /// how much of each canvas pixel is drawn, for a level with no panel behind it; `None` draws all of it.
    pub alpha: Option<Vec<u8>>,
}

/// the `Mini` level's dark edge around its figures.
const EDGE: Colour = Colour(0, 0, 0, 255);

/// the `Mini` level: the frame rate, the frames shown with frame generation in brackets, and the
/// frame time, on one line in a small type with no panel. the canvas is the edge's colour with the
/// figures drawn over it; `alpha` keeps the figures and a dark edge around them and leaves the rest of
/// the picture as it is, so the line reads over bright and dark scenes.
fn mini(atlas: &'static Atlas, times: &Times) -> Layout {
    let scale = atlas.scale_milli as f32 / 1000.0;
    let px = |units: f32| (units * scale).round() as i32;
    let edge = px(2.0).max(1);
    let font = Font::Value;
    let mut parts = vec![(format!("{:.0}", times.fps), TEXT)];
    if let Some(shown) = times.shown_fps {
        parts.extend([(" (".to_owned(), MUTED), (format!("{shown:.0}"), ACCENT), (")".to_owned(), MUTED)]);
    }
    if let Some(made) = times.made_fps {
        parts.extend([(" [".to_owned(), MUTED), (format!("{made:.0}"), TEXT), ("]".to_owned(), MUTED)]);
    }
    parts.extend([(format!("  {}", short(times.frame_ms)), TEXT), (" ms".to_owned(), MUTED)]);

    let probe = Canvas::new(1, 1, EDGE, atlas);
    let line: String = parts.iter().map(|(text, _)| text.as_str()).collect();
    // room for the widest figures, so the line keeps its size as they change.
    let widest = (0..10)
        .map(|d| {
            let d = char::from(b'0' + d);
            let mut room = format!("{d}{d}{d}");
            if times.shown_fps.is_some() {
                room.push_str(&format!(" ({d}{d}{d})"));
            }
            if times.made_fps.is_some() {
                room.push_str(&format!(" [{d}{d}{d}]"));
            }
            room.push_str(&format!("  {d}{d}.{d} ms"));
            probe.text_width(font, &room, 0)
        })
        .max()
        .unwrap_or(0);
    // brackets only with the made count: they reach lower than the digits and would size every panel.
    let brackets = if times.made_fps.is_some() { "[]" } else { "" };
    let glyphs = || "0123456789().ms".chars().chain(brackets.chars()).chain(line.chars()).map(|ch| atlas.glyph(font, ch));
    let ascent = glyphs().map(|g| -i32::from(g.top)).max().unwrap_or(0);
    let descent = glyphs().map(|g| i32::from(g.top) + i32::from(g.h)).max().unwrap_or(0);
    let width = widest.max(probe.text_width(font, &line, 0)) + 2 * edge;
    let height = ascent + descent + 2 * edge;
    let baseline = edge + ascent;

    let mut c = Canvas::new(width as usize, height as usize, EDGE, atlas);
    // the figures' coverage alone, white on black, for the edge.
    let mut ink = Canvas::new(width as usize, height as usize, EDGE, atlas);
    let mut x = edge;
    for (text, colour) in &parts {
        c.text(x, baseline, font, text, *colour, Align::Left, 0);
        x += ink.text(x, baseline, font, text, Colour(255, 255, 255, 255), Align::Left, 0);
    }
    let alpha = outline(&ink, edge);
    Layout { canvas: c, graph: None, frame_at: None, scale, tracking_64: 0, alpha: Some(alpha) }
}

/// each pixel's alpha: the most coverage within `radius` of it, doubled, so the figures keep a dark edge
/// and the thin strokes of a small type, which never cover a whole pixel, are not see-through.
fn outline(ink: &Canvas, radius: i32) -> Vec<u8> {
    let (w, h) = (ink.width as i32, ink.height as i32);
    let reach = radius * radius + radius;
    let mut alpha = vec![0u8; ink.pixels.len()];
    for y in 0..h {
        for x in 0..w {
            let mut most = 0;
            for dy in -radius..=radius {
                for dx in -radius..=radius {
                    let (sx, sy) = (x + dx, y + dy);
                    if dx * dx + dy * dy <= reach && (0..w).contains(&sx) && (0..h).contains(&sy) {
                        most = most.max(ink.pixels[(sy * w + sx) as usize][0]);
                    }
                }
            }
            alpha[(y * w + x) as usize] = most.saturating_mul(2);
        }
    }
    alpha
}

/// 9.7, 25.5, 174.
fn short(v: f32) -> String {
    if v >= 99.95 { format!("{v:.0}") } else { format!("{v:.1}") }
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1u32 << 30)
}


/// the left edge of a row's bar: after the label column, and after a longer name.
fn bar_start(c: &Canvas, ix: i32, label_w: i32, gap: i32, name: &str) -> i32 {
    (ix + label_w).max(ix + c.text_width(Font::Label, name, 0) + gap)
}

/// the panel for `level` (never `Off`), its static part drawn.
pub(crate) fn lay_out(level: Level, atlas: &'static Atlas, times: &Times, stats: &Stats) -> Layout {
    if level == Level::Mini {
        return mini(atlas, times);
    }
    let scale = atlas.scale_milli as f32 / 1000.0;
    let px = |units: f32| (units * scale).round() as i32;
    let (pad, hair) = (px(16.0), px(1.0).max(1));
    let panel_w = px(match level {
        Level::Fps => 336.0,
        Level::Ultra => 430.0,
        _ => 372.0,
    });
    // drawn into a tall canvas, cut to the height the sections took.
    let mut c = Canvas::panel(panel_w as usize, px(1000.0) as usize, PAGE, atlas);
    let (ix, iw) = (pad, panel_w - 2 * pad);
    let right = ix + iw;
    let tracking = (11.0 * 0.09 * 64.0 * scale).round() as i32;
    let (row, label_w) = (px(21.0), px(92.0));
    let mut y = pad;

    // the frame rate, the frame time beside it, and the 1% and 0.1% lows under that, on one line.
    let head = y + px(34.0);
    let fps_w = c.text(ix - px(1.0), head, Font::Display, &format!("{:.0}", times.fps), TEXT, Align::Left, 0);
    // with frame generation, the frames shown a second sit over "FPS": the title's rate (shown).
    if let Some(shown) = times.shown_fps {
        let mut x = ix + fps_w + px(8.0);
        x += c.text(x, head - px(18.0), Font::Label, "(", DISABLED, Align::Left, 0);
        x += c.text(x, head - px(18.0), Font::Label, &format!("{shown:.0}"), ACCENT, Align::Left, 0);
        x += c.text(x, head - px(18.0), Font::Label, ")", DISABLED, Align::Left, 0);
        // the frames made a second, real and generated: over the shown count, the screen dropped the rest.
        if let Some(made) = times.made_fps {
            x += c.text(x, head - px(18.0), Font::Label, " [", DISABLED, Align::Left, 0);
            x += c.text(x, head - px(18.0), Font::Label, &format!("{made:.0}"), TEXT, Align::Left, 0);
            c.text(x, head - px(18.0), Font::Label, "]", DISABLED, Align::Left, 0);
        }
    }
    c.text(ix + fps_w + px(8.0), head, Font::Caps, "FPS", DISABLED, Align::Left, tracking);
    let ms_w = c.text(right, head - px(18.0), Font::Label, " ms", DISABLED, Align::Right, 0);
    c.text(right - ms_w, head - px(18.0), Font::Figure, &short(times.frame_ms), TEXT, Align::Right, 0);
    // each low gets the room of the widest figure `short` gives below 1000, so the names and the
    // divider stay put as the figures change.
    let slot = (0..10)
        .flat_map(|d| [format!("{d}{d}.{d}"), format!("{d}{d}{d}")])
        .map(|s| c.text_width(Font::Value, &s, 0))
        .max()
        .unwrap_or(0);
    let mut x = right - c.text(right, head, Font::Label, " FPS", DISABLED, Align::Right, 0);
    for (i, (name, fps)) in [("0.1%", times.low_01_fps), ("1%", times.low_fps)].into_iter().enumerate() {
        if i > 0 {
            x -= px(8.0) + c.text(x - px(8.0), head, Font::Label, "|", DISABLED, Align::Right, 0) + px(8.0);
        }
        let label = if fps > 0.0 { short(fps) } else { "-".to_owned() };
        c.text(x, head, Font::Value, &label, TEXT, Align::Right, 0);
        x -= slot + px(6.0);
        x -= c.text(x, head, Font::Caps, name, DISABLED, Align::Right, tracking);
    }
    y = head + px(14.0);

    let section = |c: &mut Canvas, y: &mut i32, title: &str| {
        *y += px(22.0);
        c.text(ix, *y, Font::Caps, title, DISABLED, Align::Left, tracking);
        *y += px(7.0);
        c.rect(ix, *y, iw, hair, LINE);
        *y += px(6.0);
    };
    // a name and its amount, the unit quieter, at the right edge.
    let amount = |c: &mut Canvas, y: &mut i32, name: &str, value: &str, unit: &str, colour: Colour| {
        let base = *y + px(15.0);
        c.text(ix, base, Font::Label, name, MUTED, Align::Left, 0);
        let unit_w = c.text(right, base, Font::Label, unit, DISABLED, Align::Right, 0);
        c.text(right - unit_w, base, Font::Value, value, colour, Align::Right, 0);
        *y += row;
    };
    let bar_x = |c: &Canvas, name: &str| bar_start(c, ix, label_w, px(8.0), name);
    let bar = |c: &mut Canvas, y: i32, name: &str, room: f32, parts: &[(f64, Colour)]| {
        let bx = bar_x(c, name);
        let bw = right - px(room) - bx;
        c.rect(bx, y + px(8.0), bw, px(6.0), LINE);
        let at = |fraction: f64| (f64::from(bw) * fraction.clamp(0.0, 1.0)).round() as i32;
        let mut upto = 0.0;
        for &(fraction, colour) in parts {
            c.rect(bx + at(upto), y + px(8.0), at(upto + fraction) - at(upto), px(6.0), colour);
            upto += fraction;
        }
    };

    let mut graph = None;
    let mut frame_at = None;
    if level >= Level::Frame {
        let bar_w = ((1.5 * scale).round() as i32).max(2);
        let (gx, gy, gh) = (ix, y, px(64.0));
        let gw = (iw - px(30.0)) / bar_w * bar_w;
        let full = if times.ceiling_ms > 0.0 { times.ceiling_ms } else { 33.33 };
        // up to three lines of the scale, from the top: 144, 60, 30 and 15 frames a second first.
        let guides = [1000.0, 500.0, 200.0, 100.0, 66.67, 33.33, 16.67, 6.94f32]
            .into_iter()
            .filter(|&g| g <= full * 1.001 && g > full * 0.2)
            .take(3)
            .map(|g| (gy.max(gy + gh - (gh as f32 * g / full).round() as i32), short(g)))
            .collect();
        graph = Some(Graph { x: gx, y: gy, w: gw, h: gh, bar: bar_w, guides, right });
        y += gh + px(6.0);
        let percentiles = [("P50", times.p50_ms), ("P95", times.p95_ms), ("P99", times.p99_ms), ("MAX", times.max_ms)];
        for (i, (name, ms)) in percentiles.into_iter().enumerate() {
            let cx = ix + i as i32 * iw / 4;
            let name_w = c.text(cx, y + px(13.0), Font::Caps, name, DISABLED, Align::Left, tracking);
            c.text(cx + name_w + px(6.0), y + px(13.0), Font::Value, &short(ms), TEXT, Align::Left, 0);
        }
        y += px(21.0);

        if let Some(busy) = stats.card_busy_percent {
            section(&mut c, &mut y, "CARD");
            bar(
                &mut c,
                y,
                "Busy",
                62.0,
                &[(f64::from(busy) / 100.0, if busy >= 90 { WARN } else { ACCENT })],
            );
            amount(&mut c, &mut y, "Busy", &busy.to_string(), " %", TEXT);
            if let Some(power) = stats.card_power_w {
                amount(&mut c, &mut y, "Power", &format!("{power:.0}"), " W", TEXT);
            }
            if let Some(mhz) = stats.card_mhz {
                amount(&mut c, &mut y, "Shader clock", &mhz.to_string(), " MHz", TEXT);
            }
        }
    }

    if level >= Level::Full {
        if stats.output.0 > 0 {
            section(&mut c, &mut y, "DISPLAY");
            let size = |(w, h): (u32, u32)| format!("{w} \u{d7} {h}");
            let mut line = |c: &mut Canvas, name: &str, value: &str, note: &str| {
                let base = y + px(15.0);
                c.text(ix, base, Font::Label, name, MUTED, Align::Left, 0);
                c.text(ix + label_w, base, Font::Value, value, TEXT, Align::Left, 0);
                c.text(right, base, Font::Label, note, DISABLED, Align::Right, 0);
                y += row;
            };
            let range = if stats.hdr { "HDR" } else { "SDR" };
            // the title's output is `display.output`; the picture on the screen is larger where the window
            // or the monitor scales it, and then both are shown.
            match stats.upscaler.as_ref().map(|upscaler| upscaler.output).filter(|&output| output.0 > 0 && output != stats.output) {
                Some(output) => {
                    line(&mut c, "Output", &size(output), range);
                    line(&mut c, "Display", &size(stats.output), "scaled");
                }
                None => line(&mut c, "Output", &size(stats.output), range),
            }
            if let Some(upscaler) = &stats.upscaler {
                if upscaler.render.0 > 0 && upscaler.output.1 > 0 {
                    let percent = format!("{:.0}%", f64::from(upscaler.render.1) * 100.0 / f64::from(upscaler.output.1));
                    line(&mut c, "Render", &size(upscaler.render), &percent);
                }
                line(&mut c, "Upscaler", &upscaler.name, &upscaler.note);
            }
            if let Some((name, method)) = &stats.frame_generation {
                line(&mut c, "Frame gen", name, method);
            }
            if !stats.ray_tracing.0.is_empty() {
                line(&mut c, "Ray tracing", stats.ray_tracing.0, stats.ray_tracing.1);
            }
            if !stats.build.is_empty() {
                line(&mut c, "Build", stats.build, "");
            }
        }
        if stats.vram_used > 0 || stats.ram_used > 0 || level == Level::Ultra {
            section(&mut c, &mut y, "MEMORY");
            if level == Level::Ultra {
                let resident = if stats.vram_total > 0 {
                    format!("{:.2} / {:.1} GiB", gib(stats.vram_used), gib(stats.vram_total))
                } else {
                    "-".into()
                };
                amount(&mut c, &mut y, "VRAM resident", &resident, "", TEXT);
            } else if stats.vram_used > 0 && stats.vram_total > 0 {
                let total = stats.vram_total as f64;
                bar(&mut c, y, "VRAM resident", 122.0, &[(stats.vram_used as f64 / total, ACCENT)]);
                let value = format!("{:.2} / {:.1}", gib(stats.vram_used), gib(stats.vram_total));
                amount(&mut c, &mut y, "VRAM resident", &value, " GiB", TEXT);
                if stats.vram_parts != [0; 3] {
                    c.text(ix, y + px(13.0), Font::Label, "Tracked allocations", DISABLED, Align::Left, 0);
                    y += px(18.0);
                    let (cell, chip, key_row) = ((iw - px(24.0)) / 2, px(8.0), px(19.0));
                    for (i, ((name, colour), bytes)) in PARTS.into_iter().zip(stats.vram_parts).enumerate() {
                        let (cx, base) = (ix + (i as i32 % 2) * (cell + px(24.0)), y + (i as i32 / 2) * key_row + px(13.0));
                        c.rect(cx, base - chip, chip, chip, colour);
                        c.text(cx + chip + px(8.0), base, Font::Label, name, MUTED, Align::Left, 0);
                        c.text(cx + cell, base, Font::Value, &format!("{:.2}", gib(bytes)), TEXT, Align::Right, 0);
                    }
                    y += 2 * key_row + px(4.0);
                }
            }
            if stats.evicted >= 16 << 20 {
                let mib = format!("{:.0}", stats.evicted as f64 / f64::from(1u32 << 20));
                amount(&mut c, &mut y, "Evicted", &mib, " MB", WARN);
            }
            if stats.ram_used > 0 {
                amount(&mut c, &mut y, RAM_LABEL, &format!("{:.1}", gib(stats.ram_used)), " GiB", TEXT);
            }
        }
    }


    if level >= Level::Frame {
        // the card the figures are from, beside the frame number.
        let room = iw - c.text_width(Font::Caps, "FRAME 000000", tracking) - px(16.0);
        let id = stats.adapter.to_uppercase();
        c.rect(ix, y + px(2.0), iw, hair, LINE);
        if c.text_width(Font::Caps, &id, tracking) <= room {
            c.text(ix, y + px(20.0), Font::Caps, &id, DISABLED, Align::Left, tracking);
        }
        frame_at = Some((right, y + px(20.0)));
        y += px(22.0);
    }

    let height = (y + pad - px(4.0)).min(c.height as i32);
    c.cut(height as usize);
    for (x, yy, w, h) in [
        (0, 0, panel_w, hair),
        (0, height - hair, panel_w, hair),
        (0, hair, hair, height - 2 * hair),
        (panel_w - hair, hair, hair, height - 2 * hair),
    ] {
        c.rect(x, yy, w, h, LINE);
    }
    Layout { canvas: c, graph, frame_at, scale, tracking_64: tracking, alpha: None }
}

/// "FRAME 021650": six figures, more when the run is that long.
pub(crate) fn frame_number(canvas: &mut Canvas, at: (i32, i32), tracking_64: i32, frame: u64) {
    canvas.text(at.0, at.1, Font::Caps, &format!("FRAME {frame:06}"), DISABLED, Align::Right, tracking_64);
}

pub(crate) fn frame_number_row_bounds(canvas: &Canvas, at: (i32, i32)) -> (usize, usize) {
    canvas.text_row_bounds(at.1, Font::Caps, "FRAME 0123456789")
}




/// the typing test's letters to come, and its typed ones.
const TYPING_LIGHT: Colour = Colour(255, 255, 255, 255);
const TYPING_DIM: Colour = Colour(150, 150, 150, 255);




