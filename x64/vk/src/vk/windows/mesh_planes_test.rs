//! end-to-end synthetic GFX10 exports. the reference is computed on the CPU
//! without reusing the Vulkan packing, blending or visibility code.
use super::*;
use crate::vk::world::DrawProgram;
use morfin_shader::{
    ShaderOptions,
    spirv::{MeshTopology, ShaderStage},
    translate_gfx10_to_spirv,
};

fn bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

impl VkContext {
    pub(in crate::vk) fn verify_mesh_planes(
        &self,
        device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    ) -> Result<(), VkError> {
        #[cfg(test)]
        frame_geometry::check(self, device)?;
        #[cfg(test)]
        frame_textures::check(self, device)?;
        // emit one triangle across the top-left half. each lane writes a
        // separate vertex and primitive, with all but primitive 0 culled.
        let mesh = bytes(&[
            0xbefc_03ff,
            0x0002_0020, // m0 = 32 vertices, 32 primitives
            0xbf90_0009, // GS_ALLOC_REQ
            0x7e06_02f2, // v3 = +1
            0x7e0c_02f3, // v6 = -1
            0x7e04_02f0, // z = 0.5
            0x7e08_02ff,
            0x8020_0400, // indices 0,1,2 + cull bit
            0x7e0a_02ff,
            0x0020_0400,
            0x7d84_0080, // lane == 0
            0x0208_0b04, // v4 = vcc ? v5 : v4
            0x0202_0cf2, // y = vcc ? -1 : +1
            0x7d84_0082, // lane == 2
            0x0200_06f3, // x = vcc ? +1 : -1
            0xf800_08cf,
            0x0302_0100, // pos0
            0xf800_0141,
            0x0000_0004, // prim
            0xbf81_0000,
        ]);
        let ms = translate_gfx10_to_spirv(
            &mesh,
            &ShaderOptions {
                target: self.target,
                stage: ShaderStage::Mesh,
                wave64: false,
                workgroup_size: [32, 1, 1],
                mesh_max_vertices: 32,
                mesh_max_primitives: 32,
                mesh_topology: MeshTopology::Triangles,
                ..ShaderOptions::default()
            },
        )
        .map_err(|e| VkError::InvalidArgument(e.to_string()))?;
        const N: usize = 16 * 16;
        for colors in [
            vec![87, 87],
            vec![29, 28, 28, 28, 28, 28],
            vec![29, 28, 28, 28, 34, 28],
        ] {
            let count = colors.len();
            // v0=0, v1=1. distinct RGB bit patterns identify each export.
            let mut words = vec![0x7e00_0280, 0x7e02_02f2];
            for i in 0..count {
                let c = (i + 1) as u32;
                words.push(
                    0xf800_000f | ((i as u32) << 4) | if i + 1 == count { 0x1800 } else { 0 },
                );
                words.push(0x0100_0000 | (c & 1) | ((c & 2) << 7) | ((c & 4) << 14));
            }
            words.push(0xbf81_0000);
            let code = bytes(&words);
            let ps = translate_gfx10_to_spirv(
                &code,
                &ShaderOptions {
                    target: self.target,
                    stage: ShaderStage::Pixel,
                    wave64: false,
                    ..ShaderOptions::default()
                },
            )
            .map_err(|e| VkError::InvalidArgument(e.to_string()))?;
            for reversed in [false, true] {
                // depth alternates in stripes across the scissor. only one
                // stripe can pass per compare direction. stencil encodes which
                // pixels passed without relying on an unchanged color value.
                let mut before = vec![0u8; N * (5 + 4 * count)];
                for i in 0..N {
                    let z = if i % 2 == 0 { 0.25f32 } else { 0.75 };
                    before[4 * i..4 * i + 4].copy_from_slice(&z.to_le_bytes());
                }
                let mut reference = before.clone();
                for y in 0..7 {
                    for x in 0..8 {
                        if (x % 2 == 0) != reversed {
                            continue;
                        }
                        let i = y * 16 + x;
                        reference[4 * i..4 * i + 4].copy_from_slice(&0.5f32.to_le_bytes());
                        reference[4 * N + i] = 0x5a;
                        for (j, fmt) in colors.iter().enumerate() {
                            let c = j + 1;
                            let (r, g, b) = (
                                (c & 1) as u8 * 255,
                                ((c >> 1) & 1) as u8 * 255,
                                ((c >> 2) & 1) as u8 * 255,
                            );
                            let rgba = match fmt {
                                87 => [b, g, r, 255],
                                34 => [
                                    0,
                                    if r == 0 { 0 } else { 0x3c },
                                    0,
                                    if g == 0 { 0 } else { 0x3c },
                                ],
                                _ => [r, g, b, 255],
                            };
                            let start = (5 + j * 4) * N + i * 4;
                            reference[start..start + 4].copy_from_slice(&rgba);
                        }
                    }
                }
                let packet = |previous, clip, z: f32, tag, planes| {
                    let mut d = test_packet(20, code.clone());
                    d.vertex = mesh.clone();
                    d.viewport.clip = clip;
                    d.viewport.near = z - 0.25;
                    d.viewport.far = z + 0.25;
                    d.state.attachments.resize(count, d.state.attachments[0]);
                    d.state.depth_test = true;
                    d.state.depth_write = true;
                    d.state.stencil = true;
                    d.state.compare = if reversed { 4 } else { 1 }; // GREATER / LESS
                    d.state.faces = [[0, 2, 0, 7, 255, 255, tag]; 2]; // KEEP, REPLACE, KEEP, ALWAYS
                    d.mesh_depth = Some(MeshDepth {
                        colors: colors.clone(),
                        groups: 1,
                        resident: None,
                        planes,
                        following: Vec::new(),
                        previous,
                    });
                    d
                };
                let heap = DeviceTextureHeap::new(self);
                let programs = |_: &DirectDraw| {
                    Ok((
                        Arena {
                            bytes: vec![0; 4096],
                            push: [0; 64],
                        },
                        DrawProgram {
                            geometry: ms.clone(),
                            pixel: Some(ps.clone()),
                            per_sample: false,
                            written: (1 << count) - 1,
                            rectangle: None,
                        },
                    ))
                };
                let submit = |d| {
                    let result = self.draw_prepared(d, None, None, &heap, &programs);
                    assert_eq!(heap.images(), 0, "image still bound after mesh retirement");
                    result
                };
                let draw =
                    |previous, clip, z, tag, planes| submit(packet(previous, clip, z, tag, planes));
                let render = |previous, clip, z, tag| draw(previous, clip, z, tag, None);
                if count == 6 {
                    // separate scissor columns share a single set of freshly cleared
                    // targets, including the depth buffer. no imported planes.
                    let draws = (0..8)
                        .map(|x| packet(vec![], [x, 0, x + 1, 7], 0.5, 0x5a, None))
                        .collect();
                    let output = self.frame_with(draws, true, false, &programs)?;
                    // alternate both auxiliary formats. a clear on re-entry
                    // would erase every previously drawn column.
                    let mixed = (0..8)
                        .map(|x| {
                            let mut v = packet(vec![], [x, 0, x + 1, 7], 0.5, 0x5a, None);
                            v.mesh_depth.as_mut().unwrap().colors[4] =
                                if x % 2 == 0 { 28 } else { 34 };
                            v
                        })
                        .collect();
                    let switched = self.frame_with(mixed, true, false, &programs)?;
                    assert_eq!(switched.commands, 8);
                    assert_eq!(output.rgba, switched.rgba);
                    assert_eq!(output.commands, 8);
                    assert_eq!(output.size, [16, 16]);
                    for (i, pixel) in output.rgba.unwrap().chunks_exact(4).enumerate() {
                        let expected = if i % 16 < 8 && i / 16 < 7 {
                            [255, 0, 0, 255]
                        } else {
                            [0; 4]
                        };
                        assert_eq!(pixel, expected, "pixel {i}");
                    }
                    // a nearer depth-only write hides the left half of a
                    // subsequent colour draw, in either depth convention.
                    let z = if reversed { 0.7 } else { 0.3 };
                    let mut occluder = packet(vec![], [0, 0, 4, 7], z, 0, None);
                    for a in &mut occluder.state.attachments {
                        a.colorWriteMask = 0;
                    }
                    let mut surface = packet(vec![], [0, 0, 8, 7], 0.5, 0, None);
                    surface.mesh_depth.as_mut().unwrap().colors[4] = 34;
                    occluder.mesh_depth.as_mut().unwrap().colors[4] = 28;
                    let mut invalid = packet(vec![], [0, 0, 8, 7], 0.5, 0, None);
                    invalid.mesh_depth.as_mut().unwrap().groups = 0;
                    let check =
                        self.frame_with(vec![occluder, invalid, surface], true, false, &programs)?;
                    assert_eq!(check.commands, 2);
                    assert_eq!(check.rejected.len(), 1);
                    assert_eq!(check.rejected[0].0, 1);
                    for (i, pixel) in check.rgba.unwrap().chunks_exact(4).enumerate() {
                        let expected = if (4..8).contains(&(i % 16)) && i / 16 < 7 {
                            [255, 0, 0, 255]
                        } else {
                            [0; 4]
                        };
                        assert_eq!(pixel, expected, "occlusion pixel {i}");
                    }
                    let imported = packet(before.clone(), [0, 0, 8, 7], 0.5, 0, None);
                    assert!(
                        self.frame_with(vec![imported], false, false, &programs)
                            .is_err()
                    );
                    let mut other = packet(vec![], [0, 0, 8, 7], 0.5, 0, None);
                    other.size = [8, 16];
                    let first = packet(vec![], [0, 0, 8, 7], 0.5, 0, None);
                    assert!(
                        self.frame_with(vec![first, other], false, false, &programs)
                            .is_err()
                    );
                    for verify in [true, false] {
                        crate::vk::composition_test::check_shared_planes(
                            device,
                            &before,
                            &reference,
                            verify,
                            |planes| {
                                draw(Vec::new(), [0, 0, 8, 7], 0.5, 0x5a, Some(planes))
                                    .map(|r| r.pixels)
                                    .map_err(|e| e.to_string())
                            },
                        )
                        .map_err(VkError::InvalidArgument)?;
                    }
                }
                let result = render(before.clone(), [0, 0, 8, 7], 0.5, 0x5a)?;
                let blocks = heap.stats().blocks;
                let allocated = heap.driver_calls().allocated();
                let different = render(before.clone(), [3, 0, 8, 7], 0.5, 0x6b)?;
                assert_ne!(different.pixels, result.pixels);
                let again = render(before.clone(), [0, 0, 8, 7], 0.5, 0x5a)?;
                assert_eq!(
                    again.pixels, result.pixels,
                    "stale contents after reusing heap"
                );
                if blocks > 0 && heap.stats().own == 0 {
                    assert_eq!(heap.stats().blocks, blocks);
                    assert_eq!(heap.driver_calls().allocated(), allocated);
                }
                let check = result
                    .compare_color(&before, &reference, [16, 16], count)
                    .ok_or_else(|| unsupported("test plane shape"))?;
                if result.default_table
                    || !check.verified()
                    || check.written.iter().any(|&v| v != 28)
                {
                    return Err(VkError::InvalidArgument(format!(
                        "G-buffer {colors:?} reversed={reversed}, differences {:?}, writes {:?}, expected {:?}",
                        check.differences, check.changed, check.written
                    )));
                }

                // overlap two tagged draws, reusing the first draw's actual
                // planes as input to the second. near wins regardless of order.
                let (background, near, far) = if reversed {
                    (0.0f32, 0.75, 0.25)
                } else {
                    (1.0f32, 0.25, 0.75)
                };
                let mut initial = vec![0u8; before.len()];
                for z in initial[..4 * N].chunks_exact_mut(4) {
                    z.copy_from_slice(&background.to_le_bytes());
                }
                let front = |prev| render(prev, [0, 0, 5, 7], near, 1);
                let back = |prev| render(prev, [3, 0, 8, 7], far, 2);
                let a = front(back(initial.clone())?.pixels)?;
                let b = back(front(initial.clone())?.pixels)?;
                if count == 6 {
                    for order in [false, true] {
                        for verify in [true, false] {
                            crate::vk::composition_test::check_shared_planes(
                                device,
                                &initial,
                                &a.pixels,
                                verify,
                                |planes| {
                                    let mut draws = vec![
                                        packet(Vec::new(), [0, 0, 5, 7], near, 1, None),
                                        packet(Vec::new(), [3, 0, 8, 7], far, 2, None),
                                    ];
                                    if order {
                                        draws.reverse();
                                    }
                                    let mut first = draws.remove(0);
                                    let depth = first.mesh_depth.as_mut().unwrap();
                                    depth.planes = Some(planes);
                                    depth.following = draws;
                                    submit(first).map(|r| r.pixels).map_err(|e| e.to_string())
                                },
                            )
                            .map_err(VkError::InvalidArgument)?;
                        }
                    }
                    // equal-depth overlap must retain the first draw's tag.
                    let mut first = packet(initial.clone(), [0, 0, 5, 7], near, 1, None);
                    first.mesh_depth.as_mut().unwrap().following = (2..=4)
                        .map(|tag| packet(Vec::new(), [0, 0, 5, 7], near, tag, None))
                        .collect();
                    if submit(first)?.pixels != front(initial.clone())?.pixels {
                        return Err(unsupported("batch changed draw order"));
                    }
                    let mut invalid = packet(initial.clone(), [0, 0, 5, 7], near, 1, None);
                    let mut extra = packet(Vec::new(), [0, 0, 5, 7], far, 2, None);
                    extra.size[0] += 1;
                    invalid.mesh_depth.as_mut().unwrap().following.push(extra);
                    if submit(invalid).is_ok() {
                        return Err(unsupported("mixed batch extent accepted"));
                    }
                }
                if a.pixels != b.pixels {
                    return Err(unsupported("order-dependent opaque mesh output"));
                }
                for i in 0..N {
                    let (x, y) = (i % 16, i / 16);
                    let (tag, z) = if y >= 7 || x >= 8 {
                        (0, background)
                    } else if x < 5 {
                        (1, near)
                    } else {
                        (2, far)
                    };
                    if a.pixels[4 * N + i] != tag || a.pixels[4 * i..4 * i + 4] != z.to_le_bytes() {
                        return Err(VkError::InvalidArgument(format!(
                            "visibility mismatch at {x},{y} reversed={reversed}"
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}
