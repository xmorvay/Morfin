use super::backend::{NativeImageHandle, PresentPlane, VkViewport};
use super::descriptors::native::decode_vsharp_range;
use super::pipeline::PipelineState;
use crate::vk::compose::{
    Space,
    floating::{self, Element, Layout},
};
use pengvin_linux::title::read;
use pengvin_probe::Mutex;

// The title draws into the next UI image while the previous one is being
// presented. Keep the draw constants with their render target until PresentX.
struct Batch {
    image: u64,
    frame: u64,
    elements: Vec<Element>,
}

static BATCHES: Mutex<Vec<Batch>> = Mutex::new(Vec::new());

pub(super) fn present(planes: &[PresentPlane], frame: u64) {
    let [first, second] = planes else { return };
    let ui = if second.space == Space::Pq {
        first
    } else {
        second
    };
    let Some(image) = &ui.image else { return };
    if let Some(elements) = take(&mut BATCHES.lock().unwrap(), image.image, frame) {
        let canvas = [image.desc.width as f32, image.desc.height as f32];
        floating::publish(
            frame,
            Layout {
                image: image.image,
                canvas,
                elements,
            },
        );
    }
}

fn take(batches: &mut Vec<Batch>, image: u64, frame: u64) -> Option<Vec<Element>> {
    batches.retain(|b| frame.saturating_sub(b.frame) <= 1);
    let index = batches
        .iter()
        .position(|b| b.image == image && b.frame <= frame)?;
    Some(batches.swap_remove(index).elements)
}

pub(super) fn draw(
    pso: &PipelineState,
    image: NativeImageHandle,
    viewport: VkViewport,
    table: u32,
    vertex: [u32; 4],
    count: u32,
) {
    let Some((_, shader, _)) = pso.graphics_programs().and_then(|p| p.first()) else {
        return;
    };
    // Scaleform's packed shapes use a colour transform followed by two
    // clip-space rows. The texture descriptors precede the constant buffer.
    let program = shader.program_id();
    let textures = match (program, vertex[1] >> 16) {
        (0xe58f_701e, 12) => 3, // depth-tested world markers
        (0xcc5e_dfab, 12) => 2,
        (0x0e08_8a3f, 12) => 1,
        (0x417d_49da, 16) => 0,
        _ => return,
    };
    if !crate::frame_generation_running() || table == 0 {
        return;
    }
    let table = table as usize;
    let Some(cb) = read::<[u32; 4]>(table + textures * 32) else {
        return;
    };
    if cb[3] != 0x2403c || !matches!(cb[2], 4 | 6) {
        return;
    }
    let Some((address, _, 16)) = decode_vsharp_range(cb) else {
        return;
    };
    let Some(rows) = read::<[f32; 8]>(address as usize + 32) else {
        return;
    };
    // The leading texture identifies the sprite. Solid shapes instead
    // use their index count. Repeated shapes also have to match spatially.
    let texture = if textures == 0 {
        count
    } else {
        let Some(id) = read::<u32>(table) else { return };
        id
    };
    let (center, size) = bounds(viewport, rows);
    if !center.into_iter().chain(size).all(f32::is_finite) || size[0] <= 2.0 || size[1] <= 2.0 {
        return;
    }
    let element = Element {
        key: (program, texture),
        center,
        size,
    };
    let frame = crate::frame::current();
    let mut batches = BATCHES.lock().unwrap();
    if let Some(batch) = batches.iter_mut().find(|b| b.image == image.image) {
        if frame.saturating_sub(batch.frame) > 1 {
            batch.elements.clear();
        }
        batch.frame = frame;
        if batch.elements.len() < 512 {
            batch.elements.push(element);
        }
    } else if batches.len() < 8 {
        batches.push(Batch {
            image: image.image,
            frame,
            elements: vec![element],
        });
    }
}

fn bounds(v: VkViewport, m: [f32; 8]) -> ([f32; 2], [f32; 2]) {
    // The local shape spans -32765..32764. Include the filtered edge.
    let axis = |start: f32, span: f32, a: f32, b: f32, translation: f32| {
        let center = start + (1.0 + translation) * span * 0.5;
        let size = (a.abs() + b.abs()) * span.abs() * 32765.0 + 2.0;
        (center, size)
    };
    let (x, w) = axis(v.x, v.width, m[0], m[1], m[3]);
    let (y, h) = axis(v.y, v.height, m[4], m[5], m[7]);
    ([x, y], [w, h])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn present_takes_the_draw_for_its_image_even_when_the_next_hud_is_ready() {
        let batch = |image, frame| Batch {
            image,
            frame,
            elements: Vec::new(),
        };
        let mut batches = vec![batch(10, 7), batch(20, 8), batch(30, 6)];
        assert!(take(&mut batches, 10, 8).is_some());
        assert!(take(&mut batches, 10, 8).is_none());
        assert!(
            take(&mut batches, 30, 8).is_none(),
            "discard old image contents"
        );
        assert!(take(&mut batches, 20, 9).is_some());
    }

    #[test]
    fn marker_transform_maps_to_the_ui_target_with_a_flipped_viewport() {
        let viewport = VkViewport {
            y: 2160.0,
            width: 3840.0,
            height: -2160.0,
            ..Default::default()
        };
        // One marker from a 4K camera pan, before rasterisation.
        let rows = [
            4.145017e-7,
            -1.4043938e-14,
            0.0,
            -0.43518218,
            0.0,
            -7.368919e-7,
            0.0,
            0.038749967,
        ];
        let (center, size) = bounds(viewport, rows);
        assert!((center[0] - 1084.45).abs() < 0.01 && (center[1] - 1038.15).abs() < 0.01);
        assert!(size.into_iter().all(|px| (54.0..54.3).contains(&px)));
    }
}
