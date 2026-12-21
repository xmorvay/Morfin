use super::super::harness::{Runner, SAMPLED};
use super::super::image::NativeImageDesc;
use super::super::retile::cmd_transition_image;
use super::*;

const W: u32 = 128;
const H: u32 = 72;
const HUD_W: u32 = W * 3 / 2;
const HUD_H: u32 = H * 3 / 2;

fn upload(
    ctx: &'static VkContext,
    runner: &Runner,
    desc: NativeImageDesc,
    data: &[u8],
) -> NativeImage {
    let image = runner.texture(desc, data).unwrap();
    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
        cmd_transition_image(
            ctx,
            cmd,
            image.image,
            VK_IMAGE_ASPECT_COLOR_BIT,
            SAMPLED,
            VK_IMAGE_LAYOUT_GENERAL,
            VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT,
            VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
            VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
            VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
        );
        Ok(())
    })
    .unwrap();
    image
}

fn render(
    ctx: &'static VkContext,
    composer: &Composer,
    planes: &[Plane],
    mode: Composition,
    output_dxgi: u32,
) -> Vec<u8> {
    render_with(ctx, composer, output_dxgi, |cmd, output, view, extent| {
        composer.record_composition(
            cmd,
            planes,
            output,
            view,
            extent,
            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            mode,
            None,
            &[],
        );
    })
}

fn target(ctx: &'static VkContext, composer: &Composer, dxgi: u32) -> (NativeImage, VkImageView) {
    let mut desc = NativeImageDesc::tex2d(dxgi, W, H, 1);
    desc.usage |= VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
    let output = NativeImage::create(ctx, desc).unwrap();
    let info = VkImageViewCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        image: output.image,
        viewType: VK_IMAGE_VIEW_TYPE_2D,
        format: composer.format(),
        components: VkComponentMapping::default(),
        subresourceRange: VkImageSubresourceRange {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            baseMipLevel: 0,
            levelCount: 1,
            baseArrayLayer: 0,
            layerCount: 1,
        },
    };
    let mut view = VK_NULL_HANDLE;
    assert_eq!(
        unsafe { (ctx.dev.create_image_view)(ctx.device, &info, std::ptr::null(), &mut view) },
        VK_SUCCESS
    );
    (output, view)
}

/// Runs `record` into a fresh `W`x`H` target, which it leaves in `TRANSFER_SRC_OPTIMAL`, and reads the target back.
fn render_with(
    ctx: &'static VkContext,
    composer: &Composer,
    output_dxgi: u32,
    record: impl FnOnce(VkCommandBuffer, VkImage, VkImageView, VkExtent2D),
) -> Vec<u8> {
    let extent = VkExtent2D { width: W, height: H };
    let (output, view) = target(ctx, composer, output_dxgi);
    let bytes = (extent.width * extent.height * 4) as usize;
    let readback = ctx
        .create_buffer(
            bytes as u64,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            false,
        )
        .unwrap();
    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
        record(cmd, output.image, view, extent);
        let region = VkBufferImageCopy2 {
            sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
            pNext: std::ptr::null(),
            bufferOffset: 0,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
            imageExtent: VkExtent3D {
                width: extent.width,
                height: extent.height,
                depth: 1,
            },
        };
        let copy = VkCopyImageToBufferInfo2 {
            sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
            pNext: std::ptr::null(),
            srcImage: output.image,
            srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            dstBuffer: readback.buffer,
            regionCount: 1,
            pRegions: &region,
        };
        unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
        Ok(())
    })
    .unwrap();
    let data = unsafe { std::slice::from_raw_parts(readback.mapped, bytes) }.to_vec();
    ctx.destroy_buffer_alloc(readback);
    unsafe { (ctx.dev.destroy_image_view)(ctx.device, view, std::ptr::null()) };
    data
}

fn pixel(bytes: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = ((y * W + x) * 4) as usize;
    bytes[at..at + 4].try_into().unwrap()
}

fn hud() -> Vec<u8> {
    (0..HUD_H)
        .flat_map(|y| {
            (0..HUD_W).flat_map(move |x| {
                if (HUD_W / 2..HUD_W * 7 / 8).contains(&x)
                    && (HUD_H / 4..HUD_H * 3 / 4).contains(&y)
                {
                    if x == HUD_W / 2 {
                        [48, 16, 0, 64]
                    } else if (HUD_W * 3 / 4..HUD_W * 3 / 4 + 3).contains(&x) {
                        [255, 255, 255, 255]
                    } else {
                        [96, 32, 0, 128]
                    }
                } else {
                    [0, 0, 0, 0]
                }
            })
        })
        .collect()
}

#[test]
fn the_colour_filter_corrects_only_the_scene_on_direct_and_scaled_outputs() {
    use std::sync::atomic::AtomicBool;

    static ENABLED: AtomicBool = AtomicBool::new(false);
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    let mut composer = Composer::new(ctx, VK_FORMAT_R8G8B8A8_UNORM, Output::Sdr).unwrap();
    composer.colour_filter = &ENABLED;
    let grade = Grade::new(grade::Asked::DEFAULT).unwrap();
    let swatch = |width, height, rgba: [u8; 4]| {
        upload(ctx, &runner, NativeImageDesc::tex2d(28, width, height, 1), &rgba.repeat((width * height) as usize))
    };
    let hud = swatch(W, H, [112, 88, 52, 255]);
    for rgb in [[132u8, 112, 88], [236, 226, 206], [190, 200, 214], [0; 3], [255; 3]] {
        let scene = swatch(W * 2, H * 2, [rgb[0], rgb[1], rgb[2], 255]);
        let planes = [
            Plane { image: &scene, space: Space::Srgb, source: None, placement: None, key: None },
            Plane { image: &hud, space: Space::Srgb, source: None, placement: Some([0.5, 0.0, 1.0, 1.0]), key: None },
        ];
        let want = grade.apply(rgb.map(|c| f32::from(c) / 255.0)).map(|v| (v * 255.0).round() as u8);
        for (enabled, expected) in [(true, want), (false, rgb)] {
            ENABLED.store(enabled, std::sync::atomic::Ordering::SeqCst);
            for mode in [Composition::Direct, Composition::Legacy] {
                let frame = render(ctx, &composer, &planes, mode, 28);
                let scene = pixel(&frame, W / 4, H / 2);
                assert!(
                    scene[..3].iter().zip(expected).all(|(&seen, want)| seen.abs_diff(want) <= 1),
                    "filter={enabled}, scene {rgb:?} became {scene:?}, expected {expected:?}"
                );
                assert_eq!(pixel(&frame, 3 * W / 4, H / 2), [112, 88, 52, 255]);
            }
        }
    }
}

#[test]
fn present_direct_keeps_native_sdr_pixels_with_a_visible_hud() {
    let ctx = VkContext::global().unwrap();
    eprintln!("adapter {}", ctx.device_name);
    let runner = Runner::new(ctx).unwrap();
    let composer = Composer::new(ctx, VK_FORMAT_B8G8R8A8_UNORM, Output::Sdr).unwrap();
    let scene_bytes: Vec<_> = (0..H)
        .flat_map(|_| {
            (0..W).flat_map(|x| {
                if x < W / 2 && x % 2 == 0 {
                    [224, 176, 120, 255]
                } else {
                    [40, 80, 120, 255]
                }
            })
        })
        .collect();
    let scene = upload(
        ctx,
        &runner,
        NativeImageDesc::tex2d(28, W, H, 1),
        &scene_bytes,
    );
    let hud = upload(
        ctx,
        &runner,
        NativeImageDesc::tex2d(28, HUD_W, HUD_H, 1),
        &hud(),
    );
    for placement in [None, Some([0.25 + 0.5 / W as f32, 0.125, 0.95, 0.875])] {
        let planes = [
            Plane {
                image: &scene,
                space: Space::Srgb,
                source: None,
                placement: None,
                key: None,
            },
            Plane {
                image: &hud,
                space: Space::Srgb,
                source: None,
                placement,
                key: None,
            },
        ];
        let before = render(ctx, &composer, &planes, Composition::Legacy, 87);
        let after = render(ctx, &composer, &planes, Composition::PreserveNativeSdr, 87);
        let mut mislabeled = planes.each_ref().map(|p| Plane {
            image: p.image,
            space: p.space,
            source: p.source,
            placement: p.placement,
            key: None,
        });
        mislabeled[1].space = Space::Pq;
        assert_eq!(
            render(ctx, &composer, &mislabeled, Composition::Legacy, 87),
            render(
                ctx,
                &composer,
                &mislabeled,
                Composition::PreserveNativeSdr,
                87
            ),
            "even an RGBA8 source of a PQ plane must stay on the grid"
        );
        let mut changed = 0;
        for y in 0..H {
            for x in 0..W / 4 {
                let [r, g, b, a] = pixel(&scene_bytes, x, y);
                assert_eq!(pixel(&after, x, y), [b, g, r, a], "uncovered scene {x},{y}");
                changed += usize::from(pixel(&before, x, y) != [b, g, r, a]);
            }
        }
        assert!(
            changed > 0,
            "the legacy grid must exercise the scene resampling"
        );
        let got = pixel(&after, W * 5 / 8 + 3, H / 2);
        let want = [60u8, 72, 116, 255];
        assert!(
            got.into_iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1),
            "HUD blend: {got:?}"
        );
        eprintln!(
            "SDR placement {placement:?}: legacy changed {changed} uncovered pixels, direct changed 0; HUD BGRA={got:?}"
        );
    }
}

#[test]
fn present_mixed_sdr_pq_keeps_the_existing_grid_path() {
    let ctx = VkContext::global().unwrap();
    eprintln!("adapter {}", ctx.device_name);
    let runner = Runner::new(ctx).unwrap();
    let hud = upload(
        ctx,
        &runner,
        NativeImageDesc::tex2d(28, HUD_W, HUD_H, 1),
        &hud(),
    );
    let pq = (0..H * 3 / 4)
        .flat_map(|y| {
            (0..W * 3 / 4).flat_map(move |x| {
                let code = if (x + y) % 2 == 0 { 520u32 } else { 768 };
                let alpha = if x > W / 2 && y < H / 2 { 1 } else { 3 };
                (code | (code << 10) | (code << 20) | (alpha << 30)).to_le_bytes()
            })
        })
        .collect::<Vec<_>>();
    let scene = upload(
        ctx,
        &runner,
        NativeImageDesc::tex2d(24, W * 3 / 4, H * 3 / 4, 1),
        &pq,
    );
    let planes = [
        Plane {
            image: &hud,
            space: Space::Srgb,
            source: None,
            placement: None,
            key: None,
        },
        Plane {
            image: &scene,
            space: Space::Pq,
            source: None,
            placement: None,
            key: None,
        },
    ];
    for (vk_format, dxgi) in [
        (VK_FORMAT_B8G8R8A8_UNORM, 87),
        (VK_FORMAT_A2B10G10R10_UNORM_PACK32, 24),
    ] {
        let composer = Composer::new(ctx, vk_format, Output::Sdr).unwrap();
        let before = render(ctx, &composer, &planes, Composition::Legacy, dxgi);
        let after = render(
            ctx,
            &composer,
            &planes,
            Composition::PreserveNativeSdr,
            dxgi,
        );
        assert_eq!(before, after, "mixed SDR/PQ stays on the existing path");
        let forced = render(ctx, &composer, &planes, Composition::Direct, dxgi);
        let changes = before
            .as_chunks::<4>().0.iter()
            .zip(forced.as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            changes > 0,
            "the test must distinguish forced direct from the grid"
        );
        eprintln!(
            "mixed SDR/PQ output {dxgi}: forced direct changes {changes} pixels; default changes 0"
        );
    }
}

#[test]
fn moving_hud_uses_the_presented_pair_and_leaves_no_copy_at_the_real_position() {
    use floating::{Element, Layout, publish};
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    let composer = Composer::new(ctx, VK_FORMAT_B8G8R8A8_UNORM, Output::Sdr).unwrap();
    let extent = VkExtent2D { width: W, height: H };
    let texture = |data: &[u8]| upload(ctx, &runner, NativeImageDesc::tex2d(28, W, H, 1), data);
    let scene = texture(&[0, 0, 0, 255].repeat((W * H) as usize));
    let mut pixels = vec![0; (W * H * 4) as usize];
    for x in [57, 91, 109] {
        let start = ((36 * W + x) * 4) as usize;
        pixels[start..start + 4].fill(128);
    }
    let hud = texture(&pixels);
    let planes = [&scene, &hud].map(|image| Plane { image, space: Space::Srgb, source: None, placement: None, key: None });
    let mut over = composer.split(&planes, extent, true).unwrap();
    composer.cache_layer(&mut over, extent, false).unwrap();
    let layout = |x: f32| Layout {
        canvas: [128.0, 72.0],
        image: hud.image,
        elements: vec![
            Element { key: (1, 0), center: [64.0, 36.0], size: [128.0, 72.0] },
            Element { key: (2, 0), center: [x + 6.0, 36.0], size: [12.0, 8.0] },
            Element { key: (3, 0), center: [92.0, 36.0], size: [8.0, 8.0] },
            Element { key: (3, 0), center: [110.0, 36.0], size: [8.0, 8.0] },
        ],
    };
    publish(501, layout(29.0));
    publish(502, layout(53.0));
    publish(503, layout(71.0));
    over.track_hud(502, extent, planes.len());

    let draw = |remaining| render_with(ctx, &composer, 87, |cmd, output, view, extent| {
        composer.record_layer(cmd, extent, &over, Overlays::default(), &[], remaining);
        composer.combine_layer(cmd, (scene.default_view, VK_IMAGE_LAYOUT_GENERAL),
            (output, view, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL), extent, &over);
    });
    for (remaining, expected) in [(2.0/3.0, 41), (1.0/3.0, 49), (0.0, 57)] {
        let shown = draw(remaining);
        let lit: Vec<_> = (0..W).filter(|&x| pixel(&shown, x, 36)[0] > 0).collect();
        assert_eq!(lit, [expected, 91, 109], "remaining {remaining}");
    }
    let half_pixel = draw(0.5 / 24.0);
    for x in [56, 57] {
        assert!(pixel(&half_pixel, x, 36)[0].abs_diff(64) <= 1, "subpixel motion at {x}");
    }
    over.track_hud(508, extent, planes.len());
    assert!(!over.moving(), "a reused history slot cannot carry motion into a later frame");
}

#[test]
fn a_frame_shown_after_generation_holds_what_the_composer_draws_whole() {
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    let composer = Composer::new(ctx, VK_FORMAT_B8G8R8A8_UNORM, Output::Sdr).unwrap();
    let scene_bytes: Vec<_> = (0..H)
        .flat_map(|y| (0..W).flat_map(move |x| [(x * 2) as u8, (y * 3) as u8, ((x + y) % 251) as u8, 255]))
        .collect();
    let scene = upload(ctx, &runner, NativeImageDesc::tex2d(28, W, H, 1), &scene_bytes);
    let hud = upload(ctx, &runner, NativeImageDesc::tex2d(28, HUD_W, HUD_H, 1), &hud());
    let extent = VkExtent2D { width: W, height: H };
    for placement in [None, Some([0.25 + 0.5 / W as f32, 0.125, 0.95, 0.875])] {
        let planes = [
            Plane { image: &scene, space: Space::Srgb, source: None, placement: None, key: None },
            Plane { image: &hud, space: Space::Srgb, source: None, placement, key: None },
        ];
        let whole = render(ctx, &composer, &planes, Composition::PreserveNativeSdr, 87);
        let over = composer.split(&planes, extent, true).expect("two SDR planes over a whole-screen scene split");
        let (frame, frame_view) = target(ctx, &composer, 87);
        let shown = render_with(ctx, &composer, 87, |cmd, output, view, extent| {
            composer.record_scene(cmd, &planes, frame.image, frame_view, extent, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL);
            composer.record_shown(
                cmd,
                (frame.image, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL),
                (output, view, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL),
                extent,
                &over,
                None,
                &[],
                false,
            );
        });
        unsafe { (ctx.dev.destroy_image_view)(ctx.device, frame_view, std::ptr::null()) };
        assert_eq!(shown, whole, "placement {placement:?}");
        let mut pq = planes;
        pq[1].space = Space::Pq;
        assert!(composer.split(&pq, extent, true).is_none(), "a PQ plane is composed whole, before generation");
        assert!(composer.split(&planes, extent, false).is_none(), "an HDR10 output is composed whole, before generation");
    }
}

/// `W`x`H` of R10G10B10A2 PQ codes, opaque: each texel's code for its column, per channel.
fn pq_columns(ctx: &'static VkContext, runner: &Runner, column: impl Fn(u32) -> [u32; 3]) -> NativeImage {
    let bytes: Vec<u8> = (0..H)
        .flat_map(|_| (0..W).flat_map(|x| {
            let [r, g, b] = column(x);
            (r | g << 10 | b << 20 | 3 << 30).to_le_bytes()
        }))
        .collect();
    upload(ctx, runner, NativeImageDesc::tex2d(24, W, H, 1), &bytes)
}

fn rgb10(bytes: &[u8], x: u32) -> [u32; 3] {
    let packed = u32::from_le_bytes(pixel(bytes, x, H / 2));
    [packed & 0x3ff, (packed >> 10) & 0x3ff, (packed >> 20) & 0x3ff]
}

/// What the splash's probe reads of an HDR title: its PQ codes as the sRGB an SDR plane beside it in HDR10 shows
/// (SDR white at 203 nits, the settings' default), drawn on the card.
#[test]
fn a_pq_plane_on_an_sdr_output_reads_as_the_srgb_it_shows_beside_sdr_planes() {
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    // PQ 10-bit codes: 594 is 203 nits (SDR white), 520 is 100 nits (linear 0.49 of it).
    let bands = [("SDR white", [594; 3], [255, 255, 255]), ("100 nits", [520; 3], [187, 187, 187]), ("black", [0; 3], [0, 0, 0]), ("BT.2020 red", [594, 0, 0], [255, 0, 0])];
    let image = pq_columns(ctx, &runner, |x| bands[(x * 4 / W) as usize].1);
    let composer = Composer::new(ctx, VK_FORMAT_R8G8B8A8_UNORM, Output::Sdr).unwrap();
    let plane = Plane { image: &image, space: Space::Pq, source: None, placement: None, key: None };
    let got = render_with(ctx, &composer, 28, |cmd, output, view, extent| {
        composer.record_alone(cmd, &[plane], (output, view), extent, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    });
    for (i, (what, _, want)) in bands.into_iter().enumerate() {
        let [r, g, b, _] = pixel(&got, W * i as u32 / 4 + W / 8, H / 2);
        let near = [r, g, b].iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 2);
        assert!(near, "{what}: {:?}, want {want:?}", [r, g, b]);
    }
}

fn image_fetches(shader: &[u32]) -> usize {
    let mut words = &shader[5..];
    let mut fetches = 0;
    while let Some(&instruction) = words.first() {
        assert_ne!(instruction >> 16, 0);
        fetches += usize::from(instruction as u16 == op::IMAGE_FETCH);
        words = &words[(instruction >> 16) as usize..];
    }
    fetches
}

#[test]
fn hdr_grid_reads_one_texel_only_for_pixel_aligned_planes() {
    let ctx = VkContext::global().unwrap();
    let image = NativeImage::create(ctx, NativeImageDesc::tex2d(24, 16, 16, 1)).unwrap();
    let shape = Shape { width: 16, height: 16, source: None, placement: None };
    let aligned = place(&[shape], VkExtent2D { width: 16, height: 16 })[0].unwrap();
    let mut shifted = aligned;
    shifted.viewport.x = 0.5;
    let mut lower = aligned;
    lower.viewport.y = 0.5;
    let scaled = place(&[shape], VkExtent2D { width: 32, height: 32 })[0].unwrap();

    for (placed, reads) in [(aligned, 1), (shifted, 4), (lower, 4), (scaled, 4)] {
        let index = plane_filter(true, &image, &placed);
        let filter = plane_filters(true).nth(index).unwrap();
        let shader = fragment_spirv(false, false, filter, Transfer::DecodePq, None);
        assert_eq!(image_fetches(&shader), reads, "{placed:?}");
    }
}

/// The splash over an HDR title: SDR planes alone compose in HDR10 at UI white, and a PQ plane keyed with an sRGB
/// colour is keyed by what it shows as SDR.
#[test]
fn an_hdr10_output_takes_sdr_planes_alone_and_keys_a_pq_plane_by_its_sdr_colour() {
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    static FILTER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let mut composer = Composer::new(ctx, VK_FORMAT_A2B10G10R10_UNORM_PACK32, Output::Hdr10).unwrap();
    composer.colour_filter = &FILTER;
    let fill = |rgba: [u8; 4]| upload(ctx, &runner, NativeImageDesc::tex2d(28, W, H, 1), &rgba.repeat((W * H) as usize));
    let compose = |planes: &[Plane]| {
        render_with(ctx, &composer, 24, |cmd, output, view, extent| {
            let composition = composer.prepare_hdr10(planes, extent).expect("an HDR10 composition");
            composer.record_prepared_hdr10(
                cmd,
                &composition,
                output,
                view,
                VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                None,
                &[],
            );
        })
    };
    let near = |got: [u32; 3], want: u32| got.iter().all(|c| c.abs_diff(want) <= 3);

    let white = fill([255, 255, 255, 255]);
    let sdr = Plane { image: &white, space: Space::Srgb, source: None, placement: None, key: None };
    let warm = fill([132, 112, 88, 255]);
    let planes = [Plane { image: &warm, ..sdr }];
    let original = compose(&planes);
    FILTER.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(original == compose(&planes), "the SDR colour filter changed HDR10 pixels");
    let got = rgb10(&compose(&[sdr]), W / 2);
    assert!(near(got, 594), "SDR white alone is 203 nits (PQ 594): {got:?}");

    let black = fill([0, 0, 0, 255]);
    let transparent = fill([255, 255, 255, 0]);
    let shown = compose(&[
        Plane { image: &black, ..sdr },
        Plane { image: &transparent, space: Space::Pq, ..sdr },
    ]);
    let got = rgb10(&shown, W / 2);
    assert!(near(got, 0), "a transparent PQ plane left light over black: {got:?}");

    let frame = pq_columns(ctx, &runner, |x| if x < W / 2 { [594; 3] } else { [520; 3] });
    let planes = [
        Plane { image: &black, ..sdr },
        Plane { image: &frame, space: Space::Pq, source: None, placement: None, key: Some([1.0, 1.0, 1.0, 0.03]) },
    ];
    let shown = compose(&planes);
    let (keyed, kept) = (rgb10(&shown, W / 4), rgb10(&shown, W * 3 / 4));
    assert!(near(keyed, 0), "PQ SDR white keyed out by an sRGB white key: {keyed:?}");
    assert!(near(kept, 520), "PQ 100 nits kept: {kept:?}");
}

#[test]
fn an_hdr10_composition_draws_a_layered_overlay_on_the_grid() {
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    let composer =
        Composer::new(ctx, VK_FORMAT_A2B10G10R10_UNORM_PACK32, Output::Hdr10).unwrap();
    let fill = |rgba: [u8; 4]| {
        upload(
            ctx,
            &runner,
            NativeImageDesc::tex2d(28, W, H, 1),
            &rgba.repeat((W * H) as usize),
        )
    };
    let black = fill([0, 0, 0, 255]);
    let white = fill([255, 255, 255, 255]);
    let overlay = PerfHud {
        plane: Plane {
            image: &white,
            space: Space::Srgb,
            source: None,
            placement: Some([0.25, 0.25, 0.75, 0.75]),
            key: None,
        },
        query: None,
    };
    let near = |got: [u32; 3], want: u32| got.iter().all(|c| c.abs_diff(want) <= 3);
    let black_plane = Plane {
        image: &black,
        space: Space::Srgb,
        source: None,
        placement: None,
        key: None,
    };
    let grid = render_with(ctx, &composer, 24, |cmd, output, view, extent| {
        let composition = composer
            .prepare_hdr10(&[black_plane], extent)
            .expect("an HDR10 grid composition");
        composer.record_prepared_hdr10(
            cmd,
            &composition,
            output,
            view,
            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            Some(overlay),
            &[],
        );
    });
    let got = rgb10(&grid, W / 2);
    assert!(
        near(got, 594),
        "SDR white overlay on an HDR10 grid is 203 nits (PQ 594): {got:?}"
    );
    let edge = rgb10(&grid, W / 8);
    assert!(
        near(edge, 0),
        "outside the overlay placement stays black: {edge:?}"
    );

    let scene = pq_columns(ctx, &runner, |_| [520; 3]);
    let scene_plane = Plane {
        image: &scene,
        space: Space::Pq,
        source: None,
        placement: None,
        key: None,
    };
    let unchanged = render_with(ctx, &composer, 24, |cmd, output, view, extent| {
        let composition = HdrComposition {
            planes: vec![scene_plane],
            extent,
            hdr: Hdr::Unchanged,
        };
        composer.record_prepared_hdr10(
            cmd,
            &composition,
            output,
            view,
            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            Some(overlay),
            &[],
        );
    });
    let got = rgb10(&unchanged, W / 2);
    assert!(
        near(got, 594),
        "layered overlay promotes Hdr::Unchanged to the grid: {got:?}"
    );
    let edge = rgb10(&unchanged, W / 8);
    assert!(
        near(edge, 520),
        "outside the overlay keeps the 100-nit PQ scene (PQ 520): {edge:?}"
    );
}

#[test]
fn a_layered_overlay_blends_once_on_combined_and_direct_shown_frames() {
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    let composer = Composer::new(ctx, VK_FORMAT_B8G8R8A8_UNORM, Output::Sdr).unwrap();
    let black = upload(
        ctx,
        &runner,
        NativeImageDesc::tex2d(28, W, H, 1),
        &[0, 0, 0, 255].repeat((W * H) as usize),
    );
    let overlay = upload(
        ctx,
        &runner,
        NativeImageDesc::tex2d(28, W, H, 1),
        &[128, 128, 128, 128].repeat((W * H) as usize),
    );
    let extent = VkExtent2D { width: W, height: H };
    let scene_plane = Plane {
        image: &black,
        space: Space::Srgb,
        source: None,
        placement: None,
        key: None,
    };
    let layered = PerfHud {
        plane: Plane {
            image: &overlay,
            space: Space::Srgb,
            source: None,
            placement: Some([0.0, 0.0, 1.0, 1.0]),
            key: None,
        },
        query: None,
    };
    let once = [128u8, 128, 128, 255];
    let near_once = |bytes: &[u8], what: &str| {
        let got = pixel(bytes, W / 2, H / 2);
        assert!(
            got.iter().zip(once).all(|(&a, b)| a.abs_diff(b) <= 2),
            "{what}: {got:?}, want ~{once:?}"
        );
    };

    let mut over = composer
        .split(&[scene_plane], extent, true)
        .expect("full-screen SDR scene splits");
    composer
        .cache_layer(&mut over, extent, false)
        .expect("an SDR cached layer");
    let (frame, frame_view) = target(ctx, &composer, 87);
    let combined = render_with(ctx, &composer, 87, |cmd, output, view, extent| {
        composer.record_scene(
            cmd,
            &[scene_plane],
            frame.image,
            frame_view,
            extent,
            VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        );
        composer
            .record_layer(cmd, extent, &over, Overlays { layered: Some(layered), ..Default::default() }, &[], 0.0)
            .expect("cached layer");
        composer.combine_layer(
            cmd,
            (frame_view, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL),
            (output, view, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL),
            extent,
            &over,
        );
    });
    unsafe { (ctx.dev.destroy_image_view)(ctx.device, frame_view, std::ptr::null()) };
    near_once(&combined, "combine_layer");

    let (frame, frame_view) = target(ctx, &composer, 87);
    let direct_over = composer
        .split(&[scene_plane], extent, true)
        .expect("full-screen SDR scene splits");
    let shown = render_with(ctx, &composer, 87, |cmd, output, view, extent| {
        composer.record_scene(
            cmd,
            &[scene_plane],
            frame.image,
            frame_view,
            extent,
            VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        );
        composer.record_shown(
            cmd,
            (frame.image, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL),
            (output, view, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL),
            extent,
            &direct_over,
            Some(layered),
            &[],
            false,
        );
    });
    unsafe { (ctx.dev.destroy_image_view)(ctx.device, frame_view, std::ptr::null()) };
    near_once(&shown, "record_shown direct");
}

#[test]
fn a_layered_overlay_with_a_clipped_source_matches_the_normal_plane_render() {
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    let composer = Composer::new(ctx, VK_FORMAT_B8G8R8A8_UNORM, Output::Sdr).unwrap();
    let scene = upload(
        ctx,
        &runner,
        NativeImageDesc::tex2d(28, W, H, 1),
        &[0, 0, 0, 255].repeat((W * H) as usize),
    );
    let mut overlay_bytes = Vec::with_capacity(4 * 4 * 4);
    for _ in 0..4 {
        for _ in 0..2 {
            overlay_bytes.extend_from_slice(&[255, 0, 0, 255]);
        }
        for _ in 0..2 {
            overlay_bytes.extend_from_slice(&[0, 0, 255, 255]);
        }
    }
    let overlay = upload(
        ctx,
        &runner,
        NativeImageDesc::tex2d(28, 4, 4, 1),
        &overlay_bytes,
    );
    let scene_plane = Plane {
        image: &scene,
        space: Space::Srgb,
        source: None,
        placement: None,
        key: None,
    };
    let overlay_plane = Plane {
        image: &overlay,
        space: Space::Srgb,
        source: Some([2, 0, 4, 4]),
        placement: Some([0.0, 0.0, 0.5, 1.0]),
        key: None,
    };
    let layered = PerfHud {
        plane: overlay_plane,
        query: None,
    };
    let whole = render(
        ctx,
        &composer,
        &[scene_plane, overlay_plane],
        Composition::PreserveNativeSdr,
        87,
    );
    let cropped = render_with(ctx, &composer, 87, |cmd, output, view, extent| {
        composer.record(
            cmd,
            &[scene_plane],
            output,
            view,
            extent,
            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            true,
            Some(layered),
            &[],
        );
    });
    assert_eq!(
        cropped, whole,
        "clipped-source overlay must crop, not squeeze"
    );
}

#[test]
fn three_to_two_preserves_both_phases_of_linear_light_coverage() {
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    let composer = Composer::new(ctx, VK_FORMAT_R8G8B8A8_UNORM, Output::Sdr).unwrap();
    // In every group of three, the middle texel straddles the output boundary.
    let stripes: Vec<u8> = (0..HUD_H)
        .flat_map(|y| {
            (0..HUD_W).flat_map(move |x| {
                [
                    if x % 3 == 0 { 255 } else { 0 },
                    if x % 3 == 1 { 255 } else { 0 },
                    if y % 3 == 2 { 255 } else { 0 },
                    255,
                ]
            })
        })
        .collect();
    let image = upload(ctx, &runner, NativeImageDesc::tex2d(28, HUD_W, HUD_H, 1), &stripes);
    let plane = Plane { image: &image, space: Space::Srgb, source: None, placement: None, key: None };

    let pixels = render(ctx, &composer, &[plane], Composition::Direct, 28);

    // One third and two thirds of white in linear light encode to 156 and 213.
    for y in 0..H {
        for x in 0..W {
            let want = [if x % 2 == 0 { 213 } else { 0 }, 156, if y % 2 == 1 { 213 } else { 0 }, 255];
            let got = pixel(&pixels, x, y);
            assert!(got.into_iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1), "{x},{y}: {got:?}");
        }
    }
}

#[test]
fn aligned_reductions_fetch_only_texels_with_coverage() {
    let shape = Shape { width: 3840, height: 2160, source: None, placement: None };
    for (width, height, reads) in [
        (1920, 1080, 4),
        (1280, 720, 9),
        (960, 540, 16),
        (2560, 1440, 4),
        (2880, 1620, 4),
        (3072, 1728, 4),
        (3200, 1800, 4),
        // At 12:5 the third pixel covers [4.8, 7.2), which touches four texels.
        (1600, 900, 16),
    ] {
        let placed = place(&[shape], VkExtent2D { width, height })[0].unwrap();
        let index = reduction([shape.width, shape.height], &placed);
        let shader = fragment_spirv(false, true, FILTERS[index], Transfer::Sdr, None);
        assert_eq!(image_fetches(&shader), reads, "{width}x{height}");
    }
}

#[test]
fn cropped_or_misaligned_planes_keep_the_extra_tap() {
    let placed = Placed {
        viewport: VkViewport { x: 0.0, y: 0.0, width: 10.0, height: 10.0, minDepth: 0.0, maxDepth: 1.0 },
        uv: [0.0, 0.0, 1.0, 1.0],
        footprint: [1.5, 1.5],
    };
    let mut shifted = placed;
    shifted.viewport.x = 0.125;
    let mut cropped = placed;
    cropped.uv[2] = 0.75;
    let uneven = Placed { footprint: [1.5, 1.4], ..placed };
    for (size, p, want) in [
        ([15, 15], placed, Filter::Aligned(2)),
        ([15, 15], shifted, Filter::Area(3)),
        ([20, 15], cropped, Filter::Area(3)),
        ([15, 14], uneven, Filter::Area(3)),
    ] {
        let index = reduction(size, &p);
        for hdr in [false, true] {
            assert_eq!(plane_filters(hdr).nth(index), Some(want), "{p:?}");
        }
    }
}

#[test]
fn reduced_hud_coverage_matches_counting_equal_subpixels() {
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    let composer = Composer::new(ctx, VK_FORMAT_R8G8B8A8_UNORM, Output::Sdr).unwrap();
    let blue = [0, 0, 255, 255].repeat((W * H) as usize);
    let scene = upload(ctx, &runner, NativeImageDesc::tex2d(28, W, H, 1), &blue);
    let base = Plane { image: &scene, space: Space::Srgb, source: None, placement: None, key: None };

    for (m, d) in [(2, 1), (3, 1), (4, 1), (4, 3), (5, 4), (6, 5), (5, 2), (7, 2)] {
        // Two groups in each direction exercise every phase and the next group's origin.
        let alpha = |x: u32, y: u32| ((x * 71 + y * 113) % 256) as u8;
        let marks: Vec<u8> = (0..2 * m)
            .flat_map(|y| (0..2 * m).flat_map(move |x| {
                let a = alpha(x, y);
                [a, 0, 0, a]
            }))
            .collect();
        let hud = upload(ctx, &runner, NativeImageDesc::tex2d(28, 2 * m, 2 * m, 1), &marks);
        let side = (2 * d) as f32;
        let placement = Some([0.0, 0.0, side / W as f32, side / H as f32]);
        let planes = [base, Plane { image: &hud, placement, ..base }];

        let pixels = render(ctx, &composer, &planes, Composition::PreserveNativeSdr, 28);

        // Expand each texel to d x d identical subpixels, then average m x m per output pixel.
        for y in 0..2 * d {
            for x in 0..2 * d {
                let mut sum = 0;
                for j in y * m..(y + 1) * m {
                    for i in x * m..(x + 1) * m {
                        sum += u32::from(alpha(i / d, j / d));
                    }
                }
                let red = ((sum + m * m / 2) / (m * m)) as u8;
                let got = pixel(&pixels, x, y);
                let want = [red, 0, 255 - red, 255];
                assert!(got.into_iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1),
                    "{m}:{d} at {x},{y}: {got:?}, want {want:?}");
            }
        }
    }
}

#[test]
fn three_to_two_places_translucent_hud_details_over_a_native_scene() {
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    let composer = Composer::new(ctx, VK_FORMAT_R8G8B8A8_UNORM, Output::Sdr).unwrap();
    let blue = [0, 0, 255, 255].repeat((W * H) as usize);
    let mut marks = vec![0; (HUD_W * HUD_H * 4) as usize];
    for (x, y) in [(0, 0), (HUD_W / 2 + 1, HUD_H / 2 + 1), (HUD_W - 1, HUD_H - 1)] {
        let start = ((y * HUD_W + x) * 4) as usize;
        marks[start..start + 4].copy_from_slice(&[135, 0, 0, 135]);
    }
    // A green glow with no alpha still adds light at the top right.
    let glow = ((HUD_W - 1) * 4) as usize;
    marks[glow + 1] = 135;
    let scene = upload(ctx, &runner, NativeImageDesc::tex2d(28, W, H, 1), &blue);
    let hud = upload(ctx, &runner, NativeImageDesc::tex2d(28, HUD_W, HUD_H, 1), &marks);
    let planes = [&scene, &hud].map(|image| Plane {
        image, space: Space::Srgb, source: None, placement: None, key: None,
    });

    let pixels = render(ctx, &composer, &planes, Composition::PreserveNativeSdr, 28);

    // Each corner covers 4/9 of one pixel. The middle mark covers 1/9 of each of four.
    for y in 0..H {
        for x in 0..W {
            let red = if (x, y) == (0, 0) || (x, y) == (W - 1, H - 1) {
                60
            } else if (W / 2..W / 2 + 2).contains(&x) && (H / 2..H / 2 + 2).contains(&y) {
                15
            } else {
                0
            };
            let got = pixel(&pixels, x, y);
            let green = if (x, y) == (W - 1, 0) { 60 } else { 0 };
            let want = [red, green, 255 - red, 255];
            assert!(got.into_iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1), "{x},{y}: {got:?}");
        }
    }
}

#[test]
fn mod_overlay_composites_after_frame_generation_in_sdr_and_hdr10() {
    use std::sync::Arc;

    fn provide_studio_frame(width: u32, height: u32) -> Option<crate::mod_overlay::ExternalFrame> {
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for y in height / 4..(height * 3) / 4 {
            for x in width / 4..(width * 3) / 4 {
                let i = ((y * width + x) * 4) as usize;
                // Premultiplied translucent magenta panel over the center of the screen.
                rgba[i..i + 4].copy_from_slice(&[128, 0, 128, 128]);
            }
        }
        Some(crate::mod_overlay::ExternalFrame {
            width,
            height,
            generation: 1,
            rgba_premul: Arc::from(rgba),
            placement: [0.0, 0.0, 1.0, 1.0],
        })
    }

    fn provide_second_mod_frame(width: u32, height: u32) -> Option<crate::mod_overlay::ExternalFrame> {
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for y in (height * 7) / 8..height {
            for x in 0..width / 8 {
                let i = ((y * width + x) * 4) as usize;
                rgba[i..i + 4].copy_from_slice(&[0, 128, 128, 128]);
            }
        }
        Some(crate::mod_overlay::ExternalFrame {
            width,
            height,
            generation: 1,
            rgba_premul: Arc::from(rgba),
            placement: [0.0, 0.0, 1.0, 1.0],
        })
    }

    crate::mod_overlay::register_external_overlay_provider(provide_studio_frame);
    crate::mod_overlay::register_external_overlay_provider(provide_second_mod_frame);
    crate::mod_overlay::register_external_overlay_provider(provide_studio_frame); // dedup
    let ctx = VkContext::global().unwrap();
    let runner = Runner::new(ctx).unwrap();
    let mut mod_overlays = crate::mod_overlay::ModOverlays::new(2);

    // SDR: verify AMD FSR FG (record_shown) and DLSS-G/Apex NR/XeFG (record_layer + combine_layer)
    // both match non-FG composition, while record_scene excludes the mod overlay from interpolation.
    let sdr = Composer::new(ctx, VK_FORMAT_B8G8R8A8_UNORM, Output::Sdr).unwrap();
    let scene_bytes: Vec<_> = (0..H)
        .flat_map(|y| (0..W).flat_map(move |x| [20u8, ((x + y) % 180) as u8, 60u8, 255]))
        .collect();
    let scene = upload(ctx, &runner, NativeImageDesc::tex2d(28, W, H, 1), &scene_bytes);
    let mut hud_bytes = vec![0u8; (W * H * 4) as usize];
    for y in 0..H / 8 {
        for x in 0..W / 8 {
            let i = ((y * W + x) * 4) as usize;
            hud_bytes[i..i + 4].copy_from_slice(&[0, 100, 0, 100]);
        }
    }
    let hud_img = upload(ctx, &runner, NativeImageDesc::tex2d(28, W, H, 1), &hud_bytes);
    let base_planes = [
        Plane { image: &scene, space: Space::Srgb, source: None, placement: None, key: None },
        Plane { image: &hud_img, space: Space::Srgb, source: None, placement: None, key: None },
    ];

    let whole_sdr = render_with(ctx, &sdr, 87, |cmd, output, view, extent| {
        let overlays = mod_overlays.prepare(ctx, cmd, 0, extent);
        assert_eq!(overlays.len(), 2, "both registered mod overlay planes must compose");
        let combined: Vec<_> = base_planes.into_iter().chain(overlays).collect();
        sdr.record(cmd, &combined, output, view, extent, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, true, None, &[]);
    });

    let scene_only = render_with(ctx, &sdr, 87, |cmd, output, view, extent| {
        let overlays = mod_overlays.prepare(ctx, cmd, 1, extent);
        assert!(!overlays.is_empty(), "external mod overlay plane");
        let combined: Vec<_> = base_planes.into_iter().chain(overlays).collect();
        sdr.record_scene(cmd, &combined, output, view, extent, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    });
    assert_ne!(
        pixel(&scene_only, W / 2, H / 2),
        pixel(&whole_sdr, W / 2, H / 2),
        "scene fed to frame generation must not contain the mod overlay"
    );

    let (frame, frame_view) = target(ctx, &sdr, 87);
    let amd_sdr = render_with(ctx, &sdr, 87, |cmd, output, view, extent| {
        let overlays = mod_overlays.prepare(ctx, cmd, 0, extent);
        assert!(!overlays.is_empty(), "external mod overlay plane");
        let combined: Vec<_> = base_planes.into_iter().chain(overlays).collect();
        let mut over = sdr.split(&combined, extent, true).expect("SDR split with mod overlay");
        sdr.cache_layer(&mut over, extent, true).expect("AMD SDR cache_layer");
        sdr.record_scene(cmd, &combined, frame.image, frame_view, extent, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL);
        sdr.record_layer(cmd, extent, &over, Overlays::default(), &[], 0.0);
        sdr.record_shown(
            cmd,
            (frame.image, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL),
            (output, view, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL),
            extent,
            &over,
            None,
            &[],
            false,
        );
    });
    let within = |a: &[u8], b: &[u8], tol: u8, what: &str| {
        for y in 0..H {
            for x in 0..W {
                let pa = pixel(a, x, y);
                let pb = pixel(b, x, y);
                assert!(
                    pa.into_iter().zip(pb).all(|(u, v)| u.abs_diff(v) <= tol),
                    "{what} mismatch at ({x},{y}): got={pa:?} want={pb:?}"
                );
            }
        }
    };
    within(&amd_sdr, &whole_sdr, 1, "AMD FSR FG SDR shown frame");

    let dlssg_sdr = render_with(ctx, &sdr, 87, |cmd, output, view, extent| {
        let overlays = mod_overlays.prepare(ctx, cmd, 1, extent);
        assert!(!overlays.is_empty(), "external mod overlay plane");
        let combined: Vec<_> = base_planes.into_iter().chain(overlays).collect();
        let mut over = sdr.split(&combined, extent, true).expect("SDR split with mod overlay");
        sdr.cache_layer(&mut over, extent, false).expect("DLSS-G/Apex NR/XeFG SDR cache_layer");
        sdr.record_scene(cmd, &combined, frame.image, frame_view, extent, VK_IMAGE_LAYOUT_GENERAL);
        sdr.record_layer(cmd, extent, &over, Overlays::default(), &[], 0.0);
        sdr.combine_layer(
            cmd,
            (frame_view, VK_IMAGE_LAYOUT_GENERAL),
            (output, view, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL),
            extent,
            &over,
        );
    });
    unsafe { (ctx.dev.destroy_image_view)(ctx.device, frame_view, std::ptr::null()) };
    within(&dlssg_sdr, &whole_sdr, 1, "DLSS-G/Apex NR/XeFG SDR combined frame");

    // HDR10: verify AMD FSR FG HDR10 (record_layer onto grid + record_shown) matches prepare_hdr10.
    let hdr = Composer::new(ctx, VK_FORMAT_A2B10G10R10_UNORM_PACK32, Output::Hdr10).unwrap();
    let pq_scene = pq_columns(ctx, &runner, |_| [420, 420, 420]);
    let hdr_base = [
        Plane { image: &pq_scene, space: Space::Pq, source: None, placement: None, key: None },
        Plane { image: &hud_img, space: Space::Srgb, source: None, placement: None, key: None },
    ];

    let whole_hdr = render_with(ctx, &hdr, 24, |cmd, output, view, extent| {
        let overlays = mod_overlays.prepare(ctx, cmd, 0, extent);
        assert!(!overlays.is_empty(), "external mod overlay plane");
        let combined: Vec<_> = hdr_base.into_iter().chain(overlays).collect();
        let comp = hdr.prepare_hdr10(&combined, extent).expect("HDR10 composition with mod overlay");
        hdr.record_prepared_hdr10(cmd, &comp, output, view, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, None, &[]);
    });

    let (hdr_frame, hdr_frame_view) = target(ctx, &hdr, 24);
    let amd_hdr = render_with(ctx, &hdr, 24, |cmd, output, view, extent| {
        let overlays = mod_overlays.prepare(ctx, cmd, 1, extent);
        assert!(!overlays.is_empty(), "external mod overlay plane");
        let combined: Vec<_> = hdr_base.into_iter().chain(overlays).collect();
        let mut over = hdr.split(&combined, extent, false).expect("HDR10 split with mod overlay");
        hdr.cache_layer(&mut over, extent, true).expect("AMD HDR10 cache_layer");
        hdr.record_scene(cmd, &combined, hdr_frame.image, hdr_frame_view, extent, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL);
        hdr.record_layer(cmd, extent, &over, Overlays::default(), &[], 0.0);
        hdr.record_shown(
            cmd,
            (hdr_frame.image, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL),
            (output, view, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL),
            extent,
            &over,
            None,
            &[],
            false,
        );
    });
    unsafe { (ctx.dev.destroy_image_view)(ctx.device, hdr_frame_view, std::ptr::null()) };
    for x in [W / 8, W / 2, (W * 7) / 8] {
        let got = rgb10(&amd_hdr, x);
        let want = rgb10(&whole_hdr, x);
        assert!(
            got.into_iter().zip(want).all(|(u, v)| u.abs_diff(v) <= 2),
            "AMD FSR FG HDR10 mismatch at x={x}: got={got:?} want={want:?}"
        );
    }

    mod_overlays.destroy(ctx);
}

#[test]
fn overlays_keep_mod_overlay_perf_hud_and_layered_together_in_draw_order() {
    let mut empty: Overlays<&str> = Overlays::default();
    assert!(empty.is_empty());
    assert!(empty.take_in_order().next().is_none());

    // When both mod overlay and F3 perf HUD are present, neither suppresses the other,
    // and F3 perf HUD draws after (above) the mod overlay so it remains readable.
    let mut mod_and_perf = Overlays {
        mod_overlay: Some("mod"),
        perf_hud: Some("perf"),
        layered: None,
    };
    assert!(!mod_and_perf.is_empty());
    assert_eq!(
        mod_and_perf.take_in_order().collect::<Vec<_>>(),
        [(OverlayKind::ModOverlay, "mod"), (OverlayKind::PerfHud, "perf")]
    );
    assert!(mod_and_perf.is_empty(), "draining on the HDR grid prevents a second draw on the target");

    // All three overlays coexist in bottom-to-top draw order.
    let mut all_three = Overlays {
        mod_overlay: Some("mod"),
        perf_hud: Some("perf"),
        layered: Some("layered"),
    };
    assert_eq!(
        all_three.take_in_order().collect::<Vec<_>>(),
        [
            (OverlayKind::ModOverlay, "mod"),
            (OverlayKind::PerfHud, "perf"),
            (OverlayKind::Layered, "layered"),
        ]
    );
    assert!(all_three.is_empty());
}
