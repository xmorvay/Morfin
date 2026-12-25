//! a GPU-only verification, independent of a game installation or a desktop.
use super::interop::{Presenter, Surface};
use std::{mem::ManuallyDrop, ptr::null_mut};
use windows::{
    Win32::Graphics::{
        Direct3D::D3D_FEATURE_LEVEL_12_0,
        Direct3D12::*,
        Dxgi::{Common::*, *},
    },
    core::Interface,
};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn buffer(
    device: &ID3D12Device,
    bytes: u64,
    upload: bool,
) -> windows::core::Result<ID3D12Resource> {
    let mut resource = None;
    // SAFETY: plain row-major transfer buffer on an upload or readback heap.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: if upload {
                    D3D12_HEAP_TYPE_UPLOAD
                } else {
                    D3D12_HEAP_TYPE_READBACK
                },
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            },
            if upload {
                D3D12_RESOURCE_STATE_GENERIC_READ
            } else {
                D3D12_RESOURCE_STATE_COPY_DEST
            },
            None,
            &mut resource,
        )?;
    }
    Ok(resource.unwrap())
}

fn location(res: &ID3D12Resource, surface: Option<Surface>) -> D3D12_TEXTURE_COPY_LOCATION {
    // SAFETY: the location is a borrowed COM reference and never drops it.
    let ptr: ManuallyDrop<Option<ID3D12Resource>> = unsafe { std::mem::transmute_copy(res) };
    if let Some(s) = surface {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: ptr,
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT(s.dxgi_format as i32),
                        Width: s.width,
                        Height: s.height,
                        Depth: 1,
                        RowPitch: s.width * 4,
                    },
                },
            },
        }
    } else {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: ptr,
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        }
    }
}

pub fn verify() -> Result<String, String> {
    // SAFETY: only accesses resources on the chosen adapter. all uploads and
    // outputs remain live through completion and readbacks are strictly bounded.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory1().map_err(err)?;
        let adapter: IDXGIAdapter1 = factory
            .EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            .map_err(err)?;
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
        let d = device.unwrap();
        let q: ID3D12CommandQueue = d
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
            .map_err(err)?;
        let done: ID3D12Fence = d.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
        let mut count = 0;
        let mut report = String::new();
        for (w, h, scale) in [(1920, 1080, 0), (1920, 1080, 2), (1280, 720, 1)] {
            let base = Surface {
                width: w,
                height: h,
                dxgi_format: 28,
            };
            let mut shapes = vec![base];
            if scale != 0 {
                shapes.push(Surface {
                    width: w * scale,
                    height: h * scale,
                    ..base
                })
            }
            let world = scale == 0 && std::env::var_os("MORFIN_CHECK_MESH").is_some();
            let map = Surface {
                width: 64,
                height: 64,
                dxgi_format: 28,
            };
            let mut presenter = if world {
                Presenter::with_world(&d, &shapes, false, Some(map))?
            } else {
                Presenter::new(&d, &shapes)?
            };
            if report.is_empty() {
                report = format!(
                    "Morfin Vulkan | {} | shared D3D12 images and timeline fence",
                    presenter.adapter()
                )
            }
            let mut flights = Vec::new();
            let mut colours = [[0, 0, 255, 255], [0, 255, 0, 255], [255, 0, 0, 255]];
            colours.rotate_left(scale as usize);
            let extra = world.then_some(colours[2]);
            for (sample, colour) in colours.into_iter().chain(extra).enumerate() {
                let mut uploads = Vec::new();
                for (i, &shape) in shapes.iter().enumerate() {
                    let pixels = (shape.width * shape.height) as usize;
                    let upload = buffer(&d, pixels as u64 * 4, true).map_err(err)?;
                    let mut dst = null_mut();
                    upload.Map(0, None, Some(&mut dst)).map_err(err)?;
                    let frame = std::slice::from_raw_parts_mut(dst.cast::<[u8; 4]>(), pixels);
                    if i == 0 {
                        frame.fill(colour)
                    } else {
                        for row in frame.chunks_exact_mut(shape.width as usize) {
                            let (left, right) = row.split_at_mut(shape.width as usize / 2);
                            left.fill([0; 4]);
                            right.fill([128, 0, 0, 128]);
                        }
                    }
                    upload.Unmap(0, None);
                    uploads.push(upload);
                }
                if world && sample != 2 {
                    // a far-away camera, local triangle at z=0, translation
                    // to z=-2 in the camera-relative TLAS. the second packet
                    // looks away. the third frame has no TLAS at all.
                    let packet =
                        buffer(&d, super::interop::WORLD_PACKET_BYTES, true).map_err(err)?;
                    let mut ptr = null_mut();
                    packet.Map(0, None, Some(&mut ptr)).map_err(err)?;
                    let a = std::slice::from_raw_parts_mut(ptr.cast::<f32>(), 1024);
                    a.fill(0.);
                    a[0] = f32::from_bits(if sample == 3 {
                        super::interop::WORLD_GROUPS + 1
                    } else {
                        1
                    });
                    a[4] = 1.;
                    a[9] = 1.;
                    a[14] = if sample == 0 { 1. } else { -1. };
                    a[16] = 1200.;
                    a[20..24].copy_from_slice(&[1., 1., 0.1, 100.]);
                    a[512] = 1.;
                    a[517] = 1.;
                    a[522] = 1.;
                    a[523] = -2.;
                    a[524] = f32::from_bits(1);
                    a[528..537].copy_from_slice(&[-1., -1., 0., 1., -1., 0., 0., 1., 0.]);
                    packet.Unmap(0, None);
                    let albedo = buffer(&d, 64 * 64 * 4, true).map_err(err)?;
                    let mut texels = null_mut();
                    albedo.Map(0, None, Some(&mut texels)).map_err(err)?;
                    for row in std::slice::from_raw_parts_mut(texels.cast::<[u8; 4]>(), 64 * 64)
                        .chunks_exact_mut(64)
                    {
                        row[..30].fill([6, 188, 15, 255]);
                        row[30..34].fill([188, 15, 6, 255]);
                        row[34..].fill([15, 6, 188, 255]);
                    }
                    albedo.Unmap(0, None);
                    if !presenter.queue_world(
                        std::sync::Arc::new(packet),
                        Some((map, std::sync::Arc::new(albedo))),
                    ) {
                        return Err("mesh input rejected".into());
                    }
                }
                let output = presenter.compose(
                    &d,
                    &q,
                    |list, inputs| {
                        for ((img, up), s) in inputs.iter().zip(&uploads).zip(&shapes) {
                            list.CopyTextureRegion(
                                &location(img.texture(), None),
                                0,
                                0,
                                0,
                                &location(up, Some(*s)),
                                None,
                            );
                        }
                    },
                    |list, f, n| {
                        q.ExecuteCommandLists(&[Some(list.cast()?)]);
                        q.Signal(f, n)
                    },
                )?;
                let alloc: ID3D12CommandAllocator = d
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .map_err(err)?;
                let list: ID3D12GraphicsCommandList = d
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                    .map_err(err)?;
                let down = buffer(&d, u64::from(w * h * 4), false).map_err(err)?;
                list.CopyTextureRegion(
                    &location(&down, Some(base)),
                    0,
                    0,
                    0,
                    &location(&output, None),
                    None,
                );
                list.Close().map_err(err)?;
                q.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
                count += 1;
                q.Signal(&done, count).map_err(err)?;
                flights.push((uploads, output, alloc, list, down, colour));
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while done.GetCompletedValue() < count {
                if std::time::Instant::now() >= deadline {
                    // the driver still owns the resources. this standalone check
                    // must exit without waiting on potentially stalled queues.
                    std::mem::forget(flights);
                    std::mem::forget(presenter);
                    return Err("composition queue timeout".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(1))
            }
            if done.GetCompletedValue() == u64::MAX {
                return Err("D3D12 device removed".into());
            }
            let checked = presenter.verify_indexed(scale == 1, false)?;
            let again = presenter.verify_indexed(scale == 1, false)?;
            if checked.reused
                || checked.geometry_upload_bytes == 0
                || !again.reused
                || again.geometry_upload_bytes != 0
                || again.rgb_min != checked.rgb_min
                || again.rgb_max != checked.rgb_max
                || again.covered != checked.covered
            {
                return Err("scene resource reuse mismatch".into());
            }
            let changed = presenter.verify_indexed(scale == 1, true)?;
            if !changed.reused
                || changed.geometry_upload_bytes == 0
                || changed.covered.abs_diff(checked.covered / 2) > 244
            {
                return Err(format!(
                    "stale local geometry after index update: {changed:?}"
                ));
            }
            let rgb = &colours[2][..3];
            if checked.triangles != 4
                || !checked
                    .depth_range
                    .iter()
                    .all(|z| (*z - 0.05).abs() < 0.0001)
                || checked.depth_range != again.depth_range
                || checked.covered != 244 * 244
                || checked.rgb_min != rgb
                || checked.rgb_max != rgb
            {
                return Err(format!(
                    "indexed texture mismatch: {checked:?}, expected {rgb:?}"
                ));
            }
            report.push_str(&format!(
                "\nIndexed geometry, {} covered pixels, RGB {rgb:?}, D32 {:.3}, repeat upload {} bytes",
                checked.covered, checked.depth_range[0], again.geometry_upload_bytes
            ));
            for (sample, (_, _, _, _, down, colour)) in flights.into_iter().enumerate() {
                let mut ptr = null_mut();
                down.Map(0, None, Some(&mut ptr)).map_err(err)?;
                let read = std::slice::from_raw_parts(ptr.cast::<[u8; 4]>(), (w * h) as usize);
                if world && sample < 2 {
                    // reference for world.frag and the shared, linearly filtered
                    // UNORM map. adjacent texels blend before lighting and fog.
                    let key =
                        0.60f32 / (0.47f32.powi(2) + 0.65f32.powi(2) + 0.60f32.powi(2)).sqrt();
                    let fog = 1.0 - (-0.004f32).exp();
                    let reference: Vec<[u8; 3]> = (0..w)
                        .map(|x| {
                            let u = (x as f32 + 0.5) * 64. / w as f32 - 0.5;
                            let texel = |i: i32| match i {
                                ..=29 => [6., 188., 15.],
                                30..=33 => [188., 15., 6.],
                                _ => [15., 6., 188.],
                            };
                            let left = texel(u.floor() as i32);
                            let right = texel(u.floor() as i32 + 1);
                            std::array::from_fn(|c| {
                                let base = left[c] + (right[c] - left[c]) * (u - u.floor());
                                let light = [0.53, 0.59, 0.68][c] + [0.90, 0.78, 0.63][c] * key;
                                let lit = base * light.powf(1. / 2.2);
                                (lit * (1. - fog) + 255. * [0.91, 0.90, 0.88][c] * fog).round()
                                    as u8
                            })
                        })
                        .collect();
                    let mut covered = 0usize;
                    for (at, pixel) in read.iter().enumerate() {
                        // each stripe and either blend has one dark channel.
                        // the procedural sky has none.
                        if pixel[..3].iter().all(|&v| v >= 30) {
                            continue;
                        }
                        covered += 1;
                        let expected = reference[at % w as usize];
                        if pixel[3] != 255 || (0..3).any(|c| pixel[c].abs_diff(expected[c]) > 2) {
                            let actual = *pixel;
                            down.Unmap(0, None);
                            return Err(format!(
                                "mesh texel {at}: got {actual:?}, expected {expected:?}"
                            ));
                        }
                    }
                    let center = read[((h / 2) * w + w / 2) as usize];
                    let patches = [w / 2 - w / 16, w / 2, w / 2 + w / 16]
                        .map(|x| read[((h / 2) * w + x) as usize]);
                    down.Unmap(0, None);
                    if sample == 0 {
                        report.push_str(&format!("\nMesh material RGB patches {patches:?}"));
                    }
                    let expect = if sample == 0 { (w * h / 8) as usize } else { 0 };
                    if covered.abs_diff(expect) > w as usize
                        || (sample == 0 && (center[0] < 140 || center[1] > 30 || center[2] > 30))
                    {
                        return Err(format!(
                            "mesh test {sample}: covered {covered}, center {center:?}"
                        ));
                    }
                    report.push_str(&format!(
                        "\nVulkan mesh sample {sample}: {covered} pixels, centre {center:?}"
                    ));
                    continue;
                }
                let mut mismatch = None;
                for (index, &pixel) in read.iter().enumerate() {
                    let x = index as u32 % w;
                    let wanted = if x >= w / 2 && scale > 0 {
                        [128 + colour[0] / 2, colour[1] / 2, colour[2] / 2, 255]
                    } else {
                        colour
                    };
                    if pixel
                        .iter()
                        .zip(wanted)
                        .any(|(&got, want)| got.abs_diff(want) > 1)
                    {
                        mismatch = Some(format!(
                            "scale {scale}, ({x},{}): {pixel:?} expected {wanted:?}",
                            index as u32 / w
                        ));
                        break;
                    }
                }
                down.Unmap(0, None);
                if let Some(e) = mismatch {
                    return Err(e);
                }
            }
            report.push_str(&format!(
                "\n{w}x{h}, UI {scale}x, {} frames, {} pixels verified",
                3 + u32::from(world),
                (3 + u32::from(world)) * w * h
            ));
        }
        // check real NT-handle import and image-view creation through the last
        // 1x1 mip, including BC block tails. no title assets or window required.
        for (id, vk) in [
            (29, super::ffi::VK_FORMAT_R8G8B8A8_SRGB),
            (65, super::ffi::VK_FORMAT_R8_UNORM),
            (83, super::ffi::VK_FORMAT_BC5_UNORM_BLOCK),
            (99, super::ffi::VK_FORMAT_BC7_SRGB_BLOCK),
        ] {
            let shape = Surface {
                width: 256,
                height: 128,
                dxgi_format: id,
            };
            let image = super::interop::SceneTexture::sampled(&d, shape, 9)?;
            let desc = image.resource().GetDesc();
            if desc.MipLevels != 9
                || desc.Format.0 != id as i32
                || image.0.format_info.vk_format != vk
                || image.0.default_view == 0
                || image.0.format_info.is_srgb != matches!(id, 29 | 99)
            {
                return Err(format!("mip chain import failed for DXGI {id}"));
            }
            if super::interop::SceneTexture::sampled(&d, shape, 10).is_ok() {
                return Err("accepted excessive mip count".into());
            }
        }
        report.push_str(
            "\nMaterial views imported: RGBA8 sRGB, A8, BC5 and BC7 sRGB, 9 mip levels each\n",
        );
        let strip = Surface {
            width: 256,
            height: 1,
            dxgi_format: 41,
        };
        let line = super::interop::SceneTexture::sampled_1d(&d, strip, 9)?;
        let desc = line.resource().GetDesc();
        if line.0.dimension != super::interop::Dimension::Line
            || line.0.default_view == 0
            || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE1D
            || desc.MipLevels != 9
            || line.0.format_info.vk_format != super::ffi::VK_FORMAT_R32_SFLOAT
            || super::interop::SceneTexture::sampled_1d(&d, Surface { height: 2, ..strip }, 1)
                .is_ok()
        {
            return Err("1D material view".into());
        }
        let lut = Surface {
            width: 2051,
            height: 1,
            dxgi_format: 29,
        };
        let palette = super::interop::SceneTexture::sampled_1d(&d, lut, 1)?;
        let desc = palette.resource().GetDesc();
        if desc.Width != 2051
            || desc.Height != 1
            || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE1D
            || palette.0.default_view == 0
            || !palette.0.format_info.is_srgb
            || palette.0.format_info.vk_format != super::ffi::VK_FORMAT_R8G8B8A8_SRGB
        {
            return Err("wide 1D material lookup".into());
        }
        report.push_str("Material 1D imported: R32 FLOAT, 256 texels, 9 mip levels\n");
        report.push_str("Material 1D imported: RGBA8 sRGB, 2051 texels\n");
        #[cfg(test)]
        {
            line.0.ctx.verify_sparse_heap().map_err(err)?;
            report.push_str("Translated sparse heap loads verified on GPU\n");
            line.0.ctx.verify_quad_pixels().map_err(err)?;
            line.0.ctx.verify_mesh_planes(&d).map_err(err)?;
            report.push_str("Translated mesh + pixel exports verified on GPU, 3 target layouts, depth in both directions, stencil and overlapping object IDs in both orders\n");
            report.push_str(
                "Translated pixel shader verified on GPU, all 16 quad masks, linear and sRGB\n",
            );
        }
        let volume_shape = Surface {
            width: 16,
            height: 8,
            dxgi_format: 28,
        };
        let volume = super::interop::SceneTexture::sampled_3d(&d, volume_shape, 6, 32)?;
        let desc = volume.resource().GetDesc();
        if volume.0.dimension != super::interop::Dimension::Volume(32)
            || volume.0.layers != 1
            || volume.0.default_view == 0
            || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE3D
            || desc.DepthOrArraySize != 32
            || desc.MipLevels != 6
            || super::interop::SceneTexture::sampled_3d(&d, volume_shape, 7, 32).is_ok()
            || super::interop::SceneTexture::sampled_3d(&d, volume_shape, 1, 0).is_ok()
            || super::interop::SceneTexture::sampled_3d(&d, volume_shape, 1, 129).is_ok()
        {
            return Err("3D material view".into());
        }
        report.push_str("Material 3D imported: RGBA8, 16x8x32, 6 mip levels\n");
        let array = super::interop::SceneTexture::sampled_array(
            &d,
            Surface {
                width: 64,
                height: 64,
                dxgi_format: 56,
            },
            1,
            32,
        )?;
        if array.0.default_view == 0
            || array.resource().GetDesc().DepthOrArraySize != 32
            || array.0.format_info.vk_format != super::ffi::VK_FORMAT_R16_UNORM
        {
            return Err("material array view".into());
        }
        report.push_str("Material array imported: R16 UNORM, 32 layers\n");
        let bc7 = Surface {
            width: 512,
            height: 512,
            dxgi_format: 98,
        };
        let atlas = super::interop::SceneTexture::sampled_array(&d, bc7, 10, 32)?;
        let desc = atlas.resource().GetDesc();
        if desc.DepthOrArraySize != 32
            || desc.MipLevels != 10
            || atlas.0.default_view == 0
            || atlas.0.format_info.is_srgb
            || super::interop::shared_array_supported(513, 512, 98)
            || super::interop::shared_array_supported(512, 512, 2)
        {
            return Err("layered BC7 material".into());
        }
        report.push_str("Material array imported: BC7 512x512, 32 layers, 10 levels\n");
        Ok(report)
    }
}

/// exercise both directions through a real, non-tightly-packed D3D12
/// allocation. no game, desktop capture or swap chain is involved.
#[cfg(test)]
pub(super) fn check_shared_planes(
    device: &ID3D12Device,
    before: &[u8],
    expected: &[u8],
    verify: bool,
    render: impl FnOnce(super::interop::MeshPlanes) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    const SIDE: usize = 16;
    const LEN: usize = SIDE * SIDE * 29;
    if before.len() != LEN || expected.len() != LEN {
        return Err("invalid plane fixture".into());
    }
    let gpu = super::interop::MeshPlanes::new(device, [SIDE as u32; 2], verify)?;
    let shared = gpu.resource().clone();
    let mut rows = Vec::new();
    let mut packed = 0;
    for i in 0..8 {
        let (a, pitch) = gpu.plane(i, false).unwrap();
        let (b, _) = gpu.plane(i, true).unwrap();
        let row = SIDE * if i == 1 { 1 } else { 4 };
        for y in 0..SIDE {
            let offset = y as u64 * u64::from(pitch);
            rows.push((packed, a + offset, b + offset, row as u64));
            packed += row as u64;
        }
    }
    assert_eq!(packed, LEN as u64);
    // SAFETY: D3D12 buffers implicitly promote from COMMON for copies and
    // decay at submission boundaries. each list retires before changing APIs.
    unsafe {
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
            .map_err(err)?;
        let done: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
        let up = buffer(device, packed, true).map_err(err)?;
        let down = buffer(device, packed, false).map_err(err)?;
        let mut ptr = null_mut();
        up.Map(0, None, Some(&mut ptr)).map_err(err)?;
        std::ptr::copy_nonoverlapping(before.as_ptr(), ptr.cast::<u8>(), LEN);
        up.Unmap(0, None);
        let copy = |read: bool| -> Result<(), String> {
            let ty = D3D12_COMMAND_LIST_TYPE_DIRECT;
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(ty).map_err(err)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, ty, &alloc, None).map_err(err)?;
            for &(pos, src, dst, n) in &rows {
                if read {
                    list.CopyBufferRegion(&down, pos, &shared, dst, n);
                } else {
                    list.CopyBufferRegion(&shared, src, &up, pos, n);
                }
            }
            list.Close().map_err(err)?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
            let fence = if read { 2 } else { 1 };
            queue.Signal(&done, fence).map_err(err)?;
            let start = std::time::Instant::now();
            loop {
                match done.GetCompletedValue() {
                    u64::MAX => return Err("device lost in shared mesh test".into()),
                    n if n >= fence => break,
                    _ if start.elapsed().as_secs() > 10 => return Err("shared mesh timeout".into()),
                    _ => std::thread::yield_now(),
                }
            }
            Ok(())
        };
        copy(false)?;
        let result = render(gpu)?;
        if (verify && result != expected) || (!verify && !result.is_empty()) {
            return Err("unexpected mesh readback".into());
        }
        copy(true)?;
        down.Map(0, None, Some(&mut ptr)).map_err(err)?;
        let actual = std::slice::from_raw_parts(ptr.cast::<u8>(), LEN);
        let mismatch = actual.iter().zip(expected).position(|(a, b)| a != b);
        down.Unmap(0, None);
        if let Some(pos) = mismatch {
            return Err(format!("shared mesh result differs at byte {pos}"));
        }
    }
    Ok(())
}

/// optional real-adapter integration test. never starts the launcher or a title.
#[cfg(test)]
#[test]
#[ignore = "requires matching D3D12 and Vulkan adapters"]
fn headless_material_import() {
    let report = verify().expect("offscreen composition and material sharing");
    println!("{report}");
}

#[cfg(test)]
pub(super) fn fill_frame_buffer(
    device: &ID3D12Device,
    resource: &ID3D12Resource,
    bytes: &[u8],
) -> Result<(), String> {
    // SAFETY: buffers decay to COMMON on completion. keep both allocations
    // and all command objects alive until the direct queue reaches the fence.
    unsafe {
        let desc = resource.GetDesc();
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER || desc.Width < bytes.len() as u64 {
            return Err("frame fixture buffer too small".into());
        }
        let src = buffer(device, bytes.len() as u64, true).map_err(err)?;
        let mut mapped = null_mut();
        src.Map(0, None, Some(&mut mapped)).map_err(err)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.cast(), bytes.len());
        src.Unmap(0, None);
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
            .map_err(err)?;
        let ty = D3D12_COMMAND_LIST_TYPE_DIRECT;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(ty).map_err(err)?;
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, ty, &allocator, None)
            .map_err(err)?;
        let done: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
        list.CopyBufferRegion(resource, 0, &src, 0, bytes.len() as u64);
        list.Close().map_err(err)?;
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
        queue.Signal(&done, 1).map_err(err)?;
        let start = std::time::Instant::now();
        loop {
            match done.GetCompletedValue() {
                u64::MAX => return Err("frame upload device lost".into()),
                n if n >= 1 => return Ok(()),
                _ if start.elapsed().as_secs() > 10 => return Err("frame upload timeout".into()),
                _ => std::thread::yield_now(),
            }
        }
    }
}
