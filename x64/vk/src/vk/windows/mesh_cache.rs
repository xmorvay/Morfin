//! Live mesh pipelines use the same descriptor layout, push range, sample
//! count (1), topology (3), and depth format (D32S8) on one VkContext.
//! Keep successful pipelines until that device goes idle at shutdown.
use super::{DrawProgram, FixedState, Linker, VkError, VkPipeline};
use std::sync::Mutex;

#[derive(PartialEq, Eq)]
struct StateKey {
    raster: [u32; 8],
    tests: [u32; 8],
    faces: [[u32; 7]; 2],
    blend: Vec<[u32; 8]>,
}
impl From<&FixedState> for StateKey {
    fn from(s: &FixedState) -> Self {
        let [a, b, c] = s.bias.map(f32::to_bits);
        Self {
            raster: [
                s.wireframe.into(),
                s.conservative.into(),
                s.cull,
                s.front,
                s.clamp.into(),
                a,
                b,
                c,
            ],
            tests: [
                s.sample_mask,
                s.alpha_coverage.into(),
                s.depth_test.into(),
                s.depth_write.into(),
                s.compare,
                s.bounds.into(),
                s.stencil.into(),
                s.attachments.len() as u32,
            ],
            faces: s.faces,
            blend: s
                .attachments
                .iter()
                .map(|v| {
                    [
                        v.blendEnable,
                        v.srcColorBlendFactor,
                        v.dstColorBlendFactor,
                        v.colorBlendOp,
                        v.srcAlphaBlendFactor,
                        v.dstAlphaBlendFactor,
                        v.alphaBlendOp,
                        v.colorWriteMask,
                    ]
                })
                .collect(),
        }
    }
}

struct Entry {
    state: StateKey,
    colors: [u32; 6],
    written: u8,
    stages: Vec<(morfin_shader::spirv::ShaderStage, Vec<u32>)>,
    handle: VkPipeline,
}

#[derive(Default)]
pub(in crate::vk) struct Cache(Mutex<Vec<Entry>>);

impl Cache {
    pub(in crate::vk) fn drain(&mut self) -> impl Iterator<Item = VkPipeline> + '_ {
        self.0
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .map(|e| e.handle)
    }
    // The second result says whether the device owns the pipeline. Once
    // full, preserve all live handles and let the caller own any new ones.
    pub(super) fn resolve(
        &self,
        link: &Linker<'_>,
        program: &DrawProgram,
        colors: [u32; 6],
        state: FixedState,
    ) -> Result<(VkPipeline, bool, bool), VkError> {
        let key = StateKey::from(&state);
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(item) = cache.iter().find(|e| {
            e.state == key
                && e.colors == colors
                && e.written == program.written
                && e.stages
                    .iter()
                    .map(|(stage, code)| (*stage, code.as_slice()))
                    .eq(program.stages())
        }) {
            return Ok((item.handle, true, true));
        }
        let handle = link.build(program, &colors, 20, 1, 3, state)?;
        let keep = cache.len() < 32
            && program.stages().map(|(_, code)| code.len()).sum::<usize>() <= 256 * 1024;
        if keep {
            cache.push(Entry {
                state: key,
                colors,
                written: program.written,
                stages: program
                    .stages()
                    .map(|(s, code)| (s, code.to_vec()))
                    .collect(),
                handle,
            });
        }
        Ok((handle, keep, false))
    }
}
