use super::{backend::*, crumbs};
use crate::host_rt::{
    self,
    parts::{self, Part},
};
use crate::vk::ffi::VkShaderEXT;
use std::sync::OnceLock;

pub(super) const EVALUATE: u32 = 0x86e5_0f87;
const CODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/radiance.raw.spv"));

#[repr(C)]
struct Params {
    probes: u64,
    requests: u64,
    radiance: u64,
    distances: u64,
    bins: u64,
    screen: [u32; 2],
    tile_size: u32,
    columns: u32,
}

const _: () = {
    assert!(size_of::<Params>() == 56);
    assert!(std::mem::offset_of!(Params, screen) == 40);
};

fn words<const N: usize>(addr: u64) -> Option<[u32; N]> {
    let mut data = [0u32; N];
    let bytes =
        unsafe { std::slice::from_raw_parts_mut(data.as_mut_ptr().cast(), size_of::<[u32; N]>()) };
    crumbs::peek(addr, bytes).then_some(data)
}

fn address(desc: &[u32]) -> Option<u64> {
    let va = u64::from(desc[0]) | (u64::from(desc[1] & 0xffff) << 32);
    (va >= 0x10000 && va.is_multiple_of(4)).then_some(va)
}

impl Params {
    fn read(global: u32, pass: u32, groups: u32) -> Option<(Self, u32)> {
        if global < 0x10000 || pass < 0x10000 || (global | pass) & 3 != 0 {
            return None;
        }
        let table = words::<136>(u64::from(pass))?;
        let slot = |index: usize| &table[index * 8..][..4];
        if words::<4>(u64::from(global) + 7 * 32)? != slot(13) {
            return None;
        }
        let view = address(slot(3))?;
        let [w, h] = words(view + 0x44)?.map(f32::from_bits);
        let screen = [w as u32, h as u32];
        if screen.map(|d| d as f32) != [w, h] || !screen.iter().all(|d| (1..=8192).contains(d)) {
            return None;
        }
        let grid = address(&words::<2>(u64::from(global) + 28 * 32)?)?;
        let [cols, probe_rows] = words(grid + 0x704)?;
        let layout = address(slot(16))?;
        let [layers] = words(layout + 0x1f4)?;
        let [pitch] = words(layout + 0x48)?;
        let [columns, rows] = words(layout + 0x90)?;
        let count = cols.checked_mul(probe_rows)?.checked_mul(layers)?;
        if !(1..=65535).contains(&count) || groups != count * 4 || !(1..=8192).contains(&pitch) {
            return None;
        }
        let tile_size = pitch * 16;
        if screen.map(|d| d.div_ceil(tile_size)) != [columns, rows] {
            return None;
        }
        let mut ranges = [(0, 0); 5];
        let mut buffer = |n: usize, at: usize, stride: u32, format: u32, count: u32| {
            let d = slot(at);
            let va = address(d)?;
            let size = count.checked_mul(stride)?;
            let end = va + u64::from(size);
            if d[1] >> 16 != stride
                || d[2] != count
                || d[3] != format
                || end > (1 << 48)
                || ranges[..n].iter().any(|&(a, b)| va < b && end > a)
                || !crate::um::mapped(va as usize, size as usize)
            {
                return None;
            }
            ranges[n] = (va, end);
            Some(crate::um::to_gpu_va(va))
        };
        let rays = count * 128;
        Some((
            Self {
                probes: buffer(0, 4, 12, 0x1101_4fac, count)?,
                requests: buffer(1, 13, 4, 0x1101_4204, rays)?,
                radiance: buffer(2, 12, 4, 0x1101_4204, rays)?,
                distances: buffer(3, 11, 2, 0x1100_d204, rays)?,
                bins: buffer(4, 10, 4, 0x1101_4204, columns * rows * 8)?,
                screen,
                tile_size,
                columns,
            },
            count,
        ))
    }
}

fn shader(vk: &VkBackend) -> Option<VkShaderEXT> {
    static SHADER: OnceLock<Option<VkShaderEXT>> = OnceLock::new();
    *SHADER.get_or_init(|| {
        let words: Vec<_> = CODE
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        let stage = VK_SHADER_STAGE_COMPUTE_BIT;
        let group = vk.shader_object_subgroups(stage, false);
        match vk.create_shader_object(&ShaderObjectDesc {
            stage,
            next_stage: 0,
            flags: group.flags,
            required_subgroup_size: group.required_size,
            code: ShaderCode::Spirv(&words),
        }) {
            Ok(shader) => Some(shader),
            Err(e) => {
                tracing::warn!(reason = %String::from(e), "Radiance cache unavailable");
                None
            }
        }
    })
}

fn barrier(vk: &VkBackend, cmd: VkCommandBuffer) {
    let mem = VkMemoryBarrier2 {
        s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        p_next: std::ptr::null(),
        src_stage_mask: VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
        src_access_mask: VK_ACCESS_2_SHADER_WRITE_BIT,
        dst_stage_mask: VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
        dst_access_mask: VK_ACCESS_2_SHADER_READ_BIT | VK_ACCESS_2_SHADER_WRITE_BIT,
    };
    let dep = VkDependencyInfo {
        s_type: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        p_next: std::ptr::null(),
        dependency_flags: 0,
        memory_barrier_count: 1,
        p_memory_barriers: &mem,
        buffer_memory_barrier_count: 0,
        p_buffer_memory_barriers: std::ptr::null(),
        image_memory_barrier_count: 0,
        p_image_memory_barriers: std::ptr::null(),
    };
    unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dep) };
}

pub(super) fn record(
    vk: &VkBackend,
    cmd: VkCommandBuffer,
    global: u32,
    pass: u32,
    groups: u32,
) -> bool {
    if !crate::settings::settings().radiance_cache
        || !host_rt::ray_tracing()
        || parts::parts_off() & Part::Lighting.bit() != 0
    {
        return false;
    }
    let Some((params, count)) = Params::read(global, pass, groups) else {
        return false;
    };
    let Some(shader) = shader(vk) else {
        return false;
    };
    barrier(vk, cmd);
    vk.cmd_bind_shaders(cmd, &[VK_SHADER_STAGE_COMPUTE_BIT], &[shader]);
    unsafe {
        (vk.fns.cmd_push_constants)(
            cmd,
            vk.pipeline_layout,
            VK_SHADER_STAGE_ALL,
            0,
            size_of::<Params>() as u32,
            std::ptr::from_ref(&params).cast(),
        );
        (vk.fns.cmd_dispatch)(cmd, count, 1, 1);
    }
    barrier(vk, cmd);
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| tracing::info!(probes = count, "In-frame radiance cache active"));
    true
}
