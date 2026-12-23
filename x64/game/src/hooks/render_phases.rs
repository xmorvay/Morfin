use super::{Check, Checks, Function};

/// retail `frame_render_phase_invoke` detour and phase labels.
/// ported from gamingwithhomie/larp.
#[derive(Debug, Clone, Copy)]
pub struct RenderPhases {
    /// `frame_render_phase_invoke(phase)`: calls a phase's function on the thread recording it.
    pub invoke: Function,
    /// offset of the 32-bit phase number in the phase record passed to `invoke`.
    pub id: usize,
    /// strictly sorted, unique `(phase_id, label)` pairs for known retail phases.
    pub names: &'static [(u32, &'static str)],
}

impl Checks for RenderPhases {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        self.invoke.push(group, "invoke", out);
    }
}
