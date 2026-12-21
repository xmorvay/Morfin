use super::{
    bridge::{Dispatch, Op, View},
    programs::{Kernel, Program},
    *,
};
use crate::vk::compose::{Spirv, op, spv};

pub(super) const OUTPUT: usize = usize::MAX;

pub(super) struct Motion {
    pub input: usize,
    pub depth: usize,
    pub grid: [u32; 3],
    splat: [f32; 2],
    reconstruct: [f32; 2],
}

fn buffer(d: &Dispatch, binding: u32) -> Option<usize> {
    d.kernel
        .program
        .bindings
        .iter()
        .zip(&d.views)
        .find_map(|(&(slot, kind), view)| {
            (slot == binding && kind == VK_DESCRIPTOR_TYPE_STORAGE_BUFFER).then_some(view.index)
        })
}

impl Motion {
    pub fn split(ops: &mut [Op]) -> Result<(&[Op], &mut [Op], Self), String> {
        let at = ops
            .iter()
            .position(|op| matches!(op, Op::Run(d) if matches!(d.kernel.program.id, 7456 | 7463)))
            .ok_or("XeFG: missing motion projection")?;
        let (shared, frames) = ops.split_at_mut(at);
        let [Op::Run(splat), Op::Run(reconstruct), ..] = frames else {
            return Err("XeFG: missing reconstruction".into());
        };
        if !matches!(
            (splat.kernel.program.id, reconstruct.kernel.program.id),
            (7456, 7444 | 7423) | (7463, 7420 | 7417) | (_, 7421 | 7430)
        ) {
            return Err("XeFG: unsupported reconstruction kernels".into());
        }
        let input = reconstruct.views[0].index;
        let depth = buffer(splat, 64).ok_or("XeFG: missing projected depth")?;
        let p = &reconstruct.push;
        let resolved = matches!(shared.last(), Some(Op::Run(d)) if d.kernel.program.id == 7470 && buffer(d, 64) == Some(input));
        let cleared = shared
            .iter()
            .any(|op| matches!(op, Op::Clear(i) if *i == depth));
        if !resolved
            || !cleared
            || buffer(reconstruct, 8) != Some(depth)
            || p[50] != 0.5f32.to_bits()
            || p[36] == 0
            || p[37] == 0
            || p[36] > p[46]
        {
            return Err("XeFG: unsupported multi-frame graph".into());
        }
        let motion = Self {
            input,
            depth,
            grid: [p[36], p[37], p[46]],
            splat: [splat.push[4], splat.push[5]].map(f32::from_bits),
            reconstruct: [p[20], p[21]].map(f32::from_bits),
        };
        Ok((shared, frames, motion))
    }

    pub fn bytes(&self) -> u64 {
        let [_, height, stride] = self.grid;
        (u64::from(height) * u64::from(stride)).saturating_mul(8)
    }

    pub fn pass(&self) -> Op {
        static PROGRAM: OnceLock<Program> = OnceLock::new();
        let program = PROGRAM.get_or_init(|| Program {
            id: u32::MAX,
            words: shader(),
            push: 16,
            bindings: vec![
                (0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER),
                (1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER),
            ],
        });
        let kernel = Arc::new(Kernel {
            program,
            slots: Vec::new(),
            sampler: None,
        });
        let [w, h, _] = self.grid;
        let mut push = [0; 64];
        push[..3].copy_from_slice(&self.grid);
        Op::Run(Box::new(Dispatch {
            kernel,
            groups: [w.div_ceil(8), h.div_ceil(8), 1],
            views: [self.input, OUTPUT]
                .map(|index| View {
                    index,
                    array: false,
                })
                .into_iter()
                .collect(),
            push,
        }))
    }

    pub fn position(&self, frames: &mut [Op], pass: &mut Op, t: f32) {
        let ([Op::Run(splat), Op::Run(reconstruct), ..], Op::Run(flow)) = (frames, pass) else {
            unreachable!()
        };
        let scale = |v: f32| (v * (2.0 * (1.0 - t))).to_bits();
        splat.push[4..6].copy_from_slice(&self.splat.map(scale));
        reconstruct.push[20..22].copy_from_slice(&self.reconstruct.map(scale));
        reconstruct.push[50] = t.to_bits();
        reconstruct.views[0].index = if t == 0.5 { self.input } else { OUTPUT };
        flow.push[3] = t.to_bits();
    }
}

fn shader() -> Vec<u32> {
    const COMPUTE: u32 = 5;
    const LOCAL_SIZE: u32 = 17;
    const GLOBAL_ID: u32 = 28;
    const STORAGE_BUFFER: u32 = 12;
    const ARRAY_STRIDE: u32 = 6;
    const TYPE_RUNTIME_ARRAY: u16 = 29;
    const I_MUL: u16 = 132;
    const ALL: u16 = 155;
    const PACK_HALF: u32 = 58;
    const UNPACK_HALF: u32 = 62;

    let (mut s, glsl, main, vars) = Spirv::new(COMPUTE, 4);
    let [id, src, dst, params] = vars[..] else {
        unreachable!()
    };
    s.op(op::EXECUTION_MODE, &[main, LOCAL_SIZE, 8, 8, 1]);
    s.op(op::DECORATE, &[id, spv::BUILT_IN, GLOBAL_ID]);
    for (var, binding) in [(src, 0), (dst, 1)] {
        s.op(op::DECORATE, &[var, spv::DESCRIPTOR_SET, 0]);
        s.op(op::DECORATE, &[var, spv::BINDING, binding]);
    }
    let tiles = s.id();
    let buffer = s.id();
    let push = s.id();
    s.op(op::DECORATE, &[tiles, ARRAY_STRIDE, 8]);
    for block in [buffer, push] {
        s.op(op::DECORATE, &[block, spv::BLOCK]);
        s.op(op::MEMBER_DECORATE, &[block, 0, spv::OFFSET, 0]);
    }
    s.op(op::MEMBER_DECORATE, &[push, 1, spv::OFFSET, 8]);
    s.op(op::MEMBER_DECORATE, &[push, 2, spv::OFFSET, 12]);

    let void = s.def(op::TYPE_VOID, &[]);
    let function = s.def(op::TYPE_FUNCTION, &[void]);
    let boolean = s.def(op::TYPE_BOOL, &[]);
    let int = s.def(op::TYPE_INT, &[32, 1]);
    let uint = s.def(op::TYPE_INT, &[32, 0]);
    let float = s.def(op::TYPE_FLOAT, &[32]);
    let b2 = s.def(op::TYPE_VECTOR, &[boolean, 2]);
    let i2 = s.def(op::TYPE_VECTOR, &[int, 2]);
    let i3 = s.def(op::TYPE_VECTOR, &[int, 3]);
    let u2 = s.def(op::TYPE_VECTOR, &[uint, 2]);
    let f2 = s.def(op::TYPE_VECTOR, &[float, 2]);
    let f4 = s.def(op::TYPE_VECTOR, &[float, 4]);
    s.op(TYPE_RUNTIME_ARRAY, &[tiles, u2]);
    s.op(op::TYPE_STRUCT, &[buffer, tiles]);
    s.op(op::TYPE_STRUCT, &[push, i2, int, float]);
    let tile_ptr = s.def(op::TYPE_POINTER, &[STORAGE_BUFFER, u2]);
    let buffer_ptr = s.def(op::TYPE_POINTER, &[STORAGE_BUFFER, buffer]);
    let params_ptr = s.def(op::TYPE_POINTER, &[spv::PUSH_CONSTANT, push]);
    let id_ptr = s.def(op::TYPE_POINTER, &[spv::INPUT, i3]);
    s.op(op::VARIABLE, &[id_ptr, id, spv::INPUT]);
    s.op(op::VARIABLE, &[buffer_ptr, src, STORAGE_BUFFER]);
    s.op(op::VARIABLE, &[buffer_ptr, dst, STORAGE_BUFFER]);
    s.op(op::VARIABLE, &[params_ptr, params, spv::PUSH_CONSTANT]);
    let zero = s.val(op::CONSTANT, int, &[0]);
    let one = s.val(op::CONSTANT, int, &[1]);
    let offsets = [[zero, zero], [one, zero], [zero, one], [one, one]]
        .map(|v| s.val(op::CONSTANT_COMPOSITE, i2, &v));
    let half = s.float(float, 0.5);
    let two = s.float(float, 2.0);
    let active = s.id();
    let end = s.id();
    s.op(op::FUNCTION, &[void, main, 0, function]);
    s.def(op::LABEL, &[]);
    let invocation = s.val(op::LOAD, i3, &[id]);
    let p = s.val(op::VECTOR_SHUFFLE, i2, &[invocation, invocation, 0, 1]);
    let args = s.val(op::LOAD, push, &[params]);
    let size = s.val(op::COMPOSITE_EXTRACT, i2, &[args, 0]);
    let stride = s.val(op::COMPOSITE_EXTRACT, int, &[args, 1]);
    let time = s.val(op::COMPOSITE_EXTRACT, float, &[args, 2]);
    let last = s.val(op::I_SUB, i2, &[size, offsets[3]]);
    let inside = s.val(op::S_LESS_THAN_EQUAL, b2, &[p, last]);
    let both = s.val(ALL, boolean, &[inside]);
    s.op(op::SELECTION_MERGE, &[end, 0]);
    s.op(op::BRANCH_CONDITIONAL, &[both, active, end]);
    s.op(op::LABEL, &[active]);

    let address = |s: &mut Spirv, base, xy| {
        let x = s.val(op::COMPOSITE_EXTRACT, int, &[xy, 0]);
        let y = s.val(op::COMPOSITE_EXTRACT, int, &[xy, 1]);
        let row = s.val(I_MUL, int, &[y, stride]);
        let index = s.val(op::I_ADD, int, &[row, x]);
        s.val(op::ACCESS_CHAIN, tile_ptr, &[base, zero, index])
    };
    let read = |s: &mut Spirv, xy| {
        let ptr = address(s, src, xy);
        let packed = s.val(op::LOAD, u2, &[ptr]);
        let pair = [0, 1].map(|i| {
            let word = s.val(op::COMPOSITE_EXTRACT, uint, &[packed, i]);
            s.val(op::EXT_INST, f2, &[glsl, UNPACK_HALF, word])
        });
        s.val(op::COMPOSITE_CONSTRUCT, f4, &pair)
    };
    let directions = |s: &mut Spirv, flow| {
        [0, 2].map(|i| s.val(op::VECTOR_SHUFFLE, f2, &[flow, flow, i, i + 1]))
    };
    let origin = s.val(op::CONVERT_S_TO_F, f2, &[p]);
    let shift = s.val(op::F_SUB, float, &[half, time]);
    let mut flow = read(&mut s, p);
    for _ in 0..2 {
        let [previous, current] = directions(&mut s, flow);
        let delta = s.val(op::F_SUB, f2, &[current, previous]);
        let offset = s.val(op::VECTOR_TIMES_SCALAR, f2, &[delta, shift]);
        let point = s.val(op::F_ADD, f2, &[origin, offset]);
        let floor = s.val(op::EXT_INST, f2, &[glsl, spv::FLOOR, point]);
        let base = s.val(op::CONVERT_F_TO_S, i2, &[floor]);
        let frac = s.val(op::F_SUB, f2, &[point, floor]);
        let [x, y] = [0, 1].map(|i| s.val(op::VECTOR_SHUFFLE, f4, &[frac, frac, i, i, i, i]));
        let [a, b, c, d] = offsets.map(|v| {
            let tap = s.val(op::I_ADD, i2, &[base, v]);
            let xy = s.val(
                op::EXT_INST,
                i2,
                &[glsl, spv::SCLAMP, tap, offsets[0], last],
            );
            read(&mut s, xy)
        });
        let top = s.val(op::EXT_INST, f4, &[glsl, spv::FMIX, a, b, x]);
        let bottom = s.val(op::EXT_INST, f4, &[glsl, spv::FMIX, c, d, x]);
        flow = s.val(op::EXT_INST, f4, &[glsl, spv::FMIX, top, bottom, y]);
    }
    let [previous, current] = directions(&mut s, flow);
    let from_start = s.val(op::F_MUL, float, &[two, time]);
    let to_end = s.val(op::F_SUB, float, &[two, from_start]);
    let words = [(previous, from_start), (current, to_end)].map(|(vector, scale)| {
        let scaled = s.val(op::VECTOR_TIMES_SCALAR, f2, &[vector, scale]);
        s.val(op::EXT_INST, uint, &[glsl, PACK_HALF, scaled])
    });
    let packed = s.val(op::COMPOSITE_CONSTRUCT, u2, &words);
    let ptr = address(&mut s, dst, p);
    s.op(op::STORE, &[ptr, packed]);
    s.op(op::BRANCH, &[end]);
    s.op(op::LABEL, &[end]);
    s.op(op::RETURN, &[]);
    s.op(op::FUNCTION_END, &[]);
    s.finish()
}
