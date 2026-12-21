//! Run a known GFX10 program with the same PengVIn translator target selected for this card.
use super::{VkContext, VkError, ffi::*, policy::wave_lanes};
use pengvin_shader::{
    ShaderOptions,
    gfx10::exec::{Program, Wave},
    harness::{
        Layout, Mode, PUSH_BUDGET, PUSH_DWORDS, PUSH_HIGH, PUSH_IN, PUSH_LOW, PUSH_OUT, PUSH_TRASH,
        Record,
        asm::{Arg, Mods, assemble, program},
    },
    translate_gfx10_to_spirv,
};

impl VkContext {
    /// Different lane inputs catch accidentally broadcasting the first half of a paired wave.
    pub fn verify_translated_compute(&self, wave64: bool) -> Result<usize, VkError> {
        let instruction = assemble(
            "v_fma_f32",
            Some(Arg::V(0)),
            &[Arg::V(1), Arg::V(2), Arg::V(3)],
            Mods::default(),
        )
        .ok_or_else(|| VkError::InvalidArgument("missing v_fma_f32".into()))?;
        let code = program(&[instruction]);
        let guest = Program::new(&code, wave64)
            .map_err(|e| VkError::InvalidArgument(e.to_string()))?
            .with_vgprs(16);
        let layout = Layout::of(&guest);
        let options = ShaderOptions {
            target: self.target,
            wave64,
            vgprs: 16,
            workgroup_size: [layout.lanes as u32, 1, 1],
            harness: Some(Mode::default()),
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &options)
            .map_err(|e| VkError::Unsupported(e.to_string()))?;
        let mut wave = Wave::new(0);
        wave.s[126] = u32::MAX;
        wave.s[127] = if wave64 { u32::MAX } else { 0 };
        for lane in 0..layout.lanes {
            wave.v[1][lane] = (lane as f32).to_bits();
            wave.v[2][lane] = 2f32.to_bits();
            wave.v[3][lane] = 1f32.to_bits();
        }
        let input = layout.input(&wave);
        let offset = input.len().next_multiple_of(64);
        let scratch = (offset + layout.out_dwords()).next_multiple_of(64);
        let bytes = (scratch + 1024) * 4;
        let buf = self.create_shared_buffer(
            bytes as u64,
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            true,
        )?;
        let check = (|| {
            if buf.device_address == 0 || buf.mapped.is_null() {
                return Err(VkError::Unsupported("shader readback buffer".into()));
            }
            // SAFETY: input, output and scratch are disjoint ranges of this host-coherent allocation.
            unsafe {
                std::ptr::write_bytes(buf.mapped, 0, bytes);
                std::ptr::copy_nonoverlapping(input.as_ptr(), buf.mapped.cast(), input.len());
            }
            let base = buf.device_address;
            let trash = base + (scratch * 4) as u64;
            let mut push = [0u32; PUSH_DWORDS as usize];
            for (slot, addr) in [
                (PUSH_IN, base),
                (PUSH_OUT, base + (offset * 4) as u64),
                (PUSH_LOW, trash),
                (PUSH_HIGH, trash + 4096),
                (PUSH_TRASH, trash),
            ] {
                push[slot as usize] = addr as u32;
                push[slot as usize + 1] = (addr >> 32) as u32;
            }
            push[PUSH_BUDGET as usize] = 4096;
            super::ftz_probe::dispatch(
                self,
                &compiled.words,
                &push,
                Some(wave_lanes(wave64, self.target.wave64)),
            )?;
            // SAFETY: the dispatch has finished with a compute -> host memory barrier.
            let words = unsafe {
                std::slice::from_raw_parts(
                    buf.mapped.cast::<u32>().add(offset),
                    layout.out_dwords(),
                )
            };
            let record = Record {
                layout: &layout,
                words,
            };
            for lane in 0..layout.lanes {
                let expected = (2.0 * lane as f32 + 1.0).to_bits();
                let actual = record.vector(lane, 0);
                if actual != Some(expected) || record.strayed(lane).is_some() {
                    return Err(VkError::Unsupported(format!(
                        "wave{} lane {lane}: expected {expected:#x}, got {actual:x?}",
                        layout.lanes
                    )));
                }
            }
            Ok(layout.lanes)
        })();
        self.destroy_buffer_alloc(buf);
        check
    }
}
