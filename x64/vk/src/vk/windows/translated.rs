//! run a known GFX10 program with the same PengVIn translator target selected for this card.
use super::{VkContext, VkError, ffi::*, policy::wave_lanes};
use morfin_shader::{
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
    /// different lane inputs catch accidentally broadcasting the first half of a paired wave.
    pub fn verify_translated_compute(&self, wave64: bool) -> Result<usize, VkError> {
        let instruction = assemble(
            "v_fma_f32",
            Some(Arg::V(0)),
            &[Arg::V(1), Arg::V(2), Arg::V(3)],
            Mods::default(),
        )
        .ok_or_else(|| VkError::InvalidArgument("missing v_fma_f32".into()))?;
        let code = program(&[instruction]);
        let mut wave = Wave::new(0);
        wave.s[126] = u32::MAX;
        wave.s[127] = if wave64 { u32::MAX } else { 0 };
        for lane in 0..if wave64 { 64 } else { 32 } {
            wave.v[1][lane] = (lane as f32).to_bits();
            wave.v[2][lane] = 2f32.to_bits();
            wave.v[3][lane] = 1f32.to_bits();
        }
        self.run_probe(wave64, &code, &wave, &[], None, |record, lane| {
            let expected = (2.0 * lane as f32 + 1.0).to_bits();
            record.vector(lane, 0) == Some(expected)
        })
    }

    pub(in crate::vk) fn run_probe(
        &self,
        wave64: bool,
        code: &[u8],
        wave: &Wave,
        arena: &[u8],
        expected_view: Option<u32>,
        matches: impl Fn(&Record<'_>, usize) -> bool,
    ) -> Result<usize, VkError> {
        let guest = Program::new(code, wave64)
            .map_err(|e| VkError::InvalidArgument(e.to_string()))?
            .with_vgprs(16);
        let layout = Layout::of(&guest);
        let options = ShaderOptions {
            target: self.target,
            wave64,
            vgprs: 16,
            workgroup_size: [layout.lanes as u32, 1, 1],
            harness: Some(Mode::default()),
            float_srv_only: !arena.is_empty(),
            compact_feedback: expected_view.is_some(),
            ..ShaderOptions::default()
        };
        let input = layout.input(wave);
        let offset = input.len().next_multiple_of(64);
        let scratch = (offset + layout.out_dwords()).next_multiple_of(64);
        let feedback_start = ((scratch + 1024) * 4 + arena.len()).next_multiple_of(4);
        let feedback_len = if expected_view.is_some() {
            morfin_shader::indexed_abi::COMPACT_FEEDBACK_BYTES as usize
        } else {
            0
        };
        let bytes = feedback_start + feedback_len;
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
            let compiled = translate_gfx10_to_spirv(code, &options)
                .map_err(|e| VkError::Unsupported(e.to_string()))?;
            let low = base + (scratch * 4) as u64;
            let trash = low + arena.len() as u64;
            // SAFETY: the bounded test arena starts at scratch and precedes the trash page.
            if !arena.is_empty() {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        arena.as_ptr(),
                        buf.mapped.cast::<u8>().add(scratch * 4),
                        arena.len(),
                    );
                }
            }
            let mut push = [0u32; PUSH_DWORDS as usize];
            for (slot, addr) in [
                (PUSH_IN, base),
                (PUSH_OUT, base + (offset * 4) as u64),
                (PUSH_LOW, low),
                (
                    PUSH_HIGH,
                    if arena.is_empty() {
                        trash + 4096
                    } else {
                        trash
                    },
                ),
                (PUSH_TRASH, trash),
                (
                    morfin_shader::harness::PUSH_TRACE,
                    if expected_view.is_some() {
                        base + feedback_start as u64
                    } else {
                        0
                    },
                ),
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
                if !matches(&record, lane) || record.strayed(lane).is_some() {
                    return Err(VkError::Unsupported(format!(
                        "wave{} lane {lane}: unexpected value or invalid read",
                        layout.lanes
                    )));
                }
            }
            if let Some(index) = expected_view {
                // SAFETY: the word-aligned tail follows the scratch and trash pages.
                // the dispatch and its compute -> host barrier have completed.
                let bits = unsafe {
                    std::slice::from_raw_parts(
                        buf.mapped.cast::<u32>().add(feedback_start / 4),
                        feedback_len / 4,
                    )
                };
                for (i, &word) in bits.iter().enumerate() {
                    let expected = if i == (index / 32) as usize {
                        1u32 << (index % 32)
                    } else {
                        0
                    };
                    if word != expected {
                        return Err(VkError::Unsupported(format!(
                            "heap feedback mismatch for {index} at word {i}"
                        )));
                    }
                }
            }
            Ok(layout.lanes)
        })();
        self.destroy_buffer_alloc(buf);
        check
    }
}
