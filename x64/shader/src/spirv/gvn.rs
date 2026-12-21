//! Dominator-tree global value numbering (CSE) for pure SPIR-V instructions.
//!
//! `SpirvBuilder::in_block` only reuses pure instructions inside a single basic block, so every
//! structured guard diamond (`selection_merge` -> `then` -> `merge`) clears it and forces the
//! dominated merge block to recompute identical `OpBitwiseAnd`, `OpBitcast`, `OpSelect`,
//! `OpIEqual`/`OpINotEqual`, and `OpCompositeConstruct`/`OpCompositeExtract` sequences.
//!
//! Walking each function's dominator tree lets any block reuse an identical, side-effect-free,
//! decoration-compatible instruction defined in a strictly dominating block while never reusing
//! across non-dominating sibling paths.

use std::collections::HashMap;

use super::dead_code::instructions;
use super::ops::*;

/// Key identifying a pure, deterministic SPIR-V instruction and its exact decoration signature.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ExprKey {
    op: u32,
    res_ty: u32,
    operands: Vec<u32>,
    decs: Vec<Vec<u32>>,
}

/// Pure, deterministic instructions safe to reuse across dominating blocks.
///
/// Mirrors `SpirvBuilder::reusable_in_block`: excludes `OpLoad` and float-to-int conversions
/// (`OpConvertFToU` / `OpConvertFToS`), whose out-of-range results are undefined.
fn is_gvn_pure(op: u32, a: &[u32], glsl: Option<u32>) -> bool {
    match op {
        OP_EXT_INST => {
            a.len() >= 4
                && Some(a[2]) == glsl
                && matches!(
                    a[3],
                    GLSL_U_MIN
                        | GLSL_S_MIN
                        | GLSL_U_MAX
                        | GLSL_S_MAX
                        | GLSL_S_CLAMP
                        | GLSL_F_ABS
                        | GLSL_S_ABS
                        | GLSL_F_MIN
                        | GLSL_F_MAX
                        | GLSL_N_MIN
                        | GLSL_N_MAX
                        | GLSL_F_CLAMP
                        | GLSL_N_CLAMP
                        | GLSL_FMA
                        | GLSL_FIND_I_LSB
                        | GLSL_FIND_U_MSB
                        | GLSL_FIND_S_MSB
                        | GLSL_PACK_HALF_2X16
                        | GLSL_UNPACK_HALF_2X16
                )
        }
        OP_ACCESS_CHAIN
        | OP_COMPOSITE_CONSTRUCT
        | OP_COMPOSITE_EXTRACT
        | OP_COMPOSITE_INSERT
        | OP_VECTOR_EXTRACT_DYNAMIC
        | OP_VECTOR_SHUFFLE
        | OP_SELECT
        | OP_BITCAST
        | OP_U_CONVERT
        | OP_S_CONVERT
        | OP_I_ADD
        | OP_I_SUB
        | OP_I_MUL
        | OP_I_ADD_CARRY
        | OP_I_SUB_BORROW
        | OP_U_MUL_EXTENDED
        | OP_S_MUL_EXTENDED
        | OP_S_NEGATE
        | OP_NOT
        | OP_SHIFT_RIGHT_LOGICAL
        | OP_SHIFT_RIGHT_ARITHMETIC
        | OP_SHIFT_LEFT_LOGICAL
        | OP_BITWISE_OR
        | OP_BITWISE_XOR
        | OP_BITWISE_AND
        | OP_BITFIELD_INSERT
        | OP_BITFIELD_S_EXTRACT
        | OP_BITFIELD_U_EXTRACT
        | OP_BIT_REVERSE
        | OP_BIT_COUNT
        | OP_I_EQUAL
        | OP_I_NOT_EQUAL
        | OP_U_GREATER_THAN
        | OP_S_GREATER_THAN
        | OP_U_GREATER_THAN_EQUAL
        | OP_S_GREATER_THAN_EQUAL
        | OP_U_LESS_THAN
        | OP_S_LESS_THAN
        | OP_U_LESS_THAN_EQUAL
        | OP_S_LESS_THAN_EQUAL
        | OP_LOGICAL_EQUAL
        | OP_LOGICAL_NOT_EQUAL
        | OP_LOGICAL_OR
        | OP_LOGICAL_AND
        | OP_LOGICAL_NOT
        | OP_F_ADD
        | OP_F_SUB
        | OP_F_MUL
        | OP_F_DIV
        | OP_F_NEGATE
        | OP_F_CONVERT
        | OP_CONVERT_S_TO_F
        | OP_CONVERT_U_TO_F
        | OP_IS_NAN
        | OP_IS_INF
        | OP_F_ORD_EQUAL
        | OP_F_UNORD_EQUAL
        | OP_F_ORD_NOT_EQUAL
        | OP_F_UNORD_NOT_EQUAL
        | OP_F_ORD_LESS_THAN
        | OP_F_UNORD_LESS_THAN
        | OP_F_ORD_GREATER_THAN
        | OP_F_UNORD_GREATER_THAN
        | OP_F_ORD_LESS_THAN_EQUAL
        | OP_F_UNORD_LESS_THAN_EQUAL
        | OP_F_ORD_GREATER_THAN_EQUAL
        | OP_F_UNORD_GREATER_THAN_EQUAL => true,
        _ => false,
    }
}

/// Integer and logical binary ops whose result is bit-identical under operand swap.
/// Float ops are intentionally excluded so NaN payload bits remain unchanged.
fn is_commutative_int_or_bool(op: u32) -> bool {
    matches!(
        op,
        OP_I_ADD
            | OP_I_MUL
            | OP_BITWISE_AND
            | OP_BITWISE_OR
            | OP_BITWISE_XOR
            | OP_I_EQUAL
            | OP_I_NOT_EQUAL
            | OP_LOGICAL_AND
            | OP_LOGICAL_OR
            | OP_LOGICAL_EQUAL
            | OP_LOGICAL_NOT_EQUAL
    )
}

/// Decorations safe to compare structurally on a pure SSA value.
fn allowed_value_decoration(dec: u32) -> bool {
    dec == DEC_NO_CONTRACTION
}

/// Visit every value-ID operand position in a function instruction `a = &words[at + 1..at + len]`.
///
/// Returns `false` if `op` is unrecognized so the caller can conservatively pin all of its words
/// against replacement rather than risk leaving a dangling ID or rewriting a literal.
pub(super) fn visit_value_operands(op: u32, a: &mut [u32], mut f: impl FnMut(&mut u32)) -> bool {
    match op {
        OP_FUNCTION
        | OP_FUNCTION_PARAMETER
        | OP_FUNCTION_END
        | OP_LABEL
        | OP_SELECTION_MERGE
        | OP_LOOP_MERGE
        | OP_BRANCH
        | OP_RETURN
        | OP_UNREACHABLE
        | OP_EMIT_VERTEX
        | OP_END_PRIMITIVE
        | OP_DEMOTE_TO_HELPER_INVOCATION
        | OP_IS_HELPER_INVOCATION_EXT
        | OP_GROUP_NON_UNIFORM_ELECT
        | OP_READ_CLOCK_KHR => true,

        OP_RETURN_VALUE
        | OP_BRANCH_CONDITIONAL
        | OP_SWITCH
        | OP_RAY_QUERY_TERMINATE_KHR
        | OP_RAY_QUERY_CONFIRM_INTERSECTION_KHR => {
            if let Some(w) = a.first_mut() {
                f(w);
            }
            true
        }
        OP_STORE | OP_MEMORY_BARRIER | OP_SET_MESH_OUTPUTS_EXT => {
            for w in a.iter_mut().take(2) {
                f(w);
            }
            true
        }
        OP_CONTROL_BARRIER => {
            for w in a.iter_mut().take(3) {
                f(w);
            }
            true
        }
        OP_EMIT_MESH_TASKS_EXT | OP_RAY_QUERY_INITIALIZE_KHR => {
            for w in a.iter_mut() {
                f(w);
            }
            true
        }

        // Result-producing ops with literal trailing or middle operands:
        OP_VARIABLE => {
            for w in a.iter_mut().skip(3) {
                f(w);
            }
            true
        }
        OP_LOAD | OP_COMPOSITE_EXTRACT => {
            if let Some(w) = a.get_mut(2) {
                f(w);
            }
            true
        }
        OP_COMPOSITE_INSERT | OP_VECTOR_SHUFFLE => {
            for w in a.iter_mut().skip(2).take(2) {
                f(w);
            }
            true
        }
        OP_FUNCTION_CALL => {
            for w in a.iter_mut().skip(3) {
                f(w);
            }
            true
        }
        OP_EXT_INST => {
            for w in a.iter_mut().skip(4) {
                f(w);
            }
            true
        }
        OP_PHI => {
            let mut i = 2;
            while i < a.len() {
                f(&mut a[i]);
                i += 2;
            }
            true
        }
        // GroupNonUniform reductions/scans: a[2] = scope ID, a[3] = literal GroupOperation, a[4..] = value IDs.
        OP_GROUP_NON_UNIFORM_BALLOT_BIT_COUNT
        | OP_GROUP_NON_UNIFORM_I_ADD
        | OP_GROUP_NON_UNIFORM_S_MIN
        | OP_GROUP_NON_UNIFORM_U_MIN
        | OP_GROUP_NON_UNIFORM_S_MAX
        | OP_GROUP_NON_UNIFORM_U_MAX
        | OP_GROUP_NON_UNIFORM_BITWISE_AND
        | OP_GROUP_NON_UNIFORM_BITWISE_OR
        | OP_GROUP_NON_UNIFORM_BITWISE_XOR => {
            if let Some(w) = a.get_mut(2) {
                f(w);
            }
            for w in a.iter_mut().skip(4) {
                f(w);
            }
            true
        }
        // Image ops with optional literal ImageOperands bitmask at a[4]:
        OP_IMAGE_SAMPLE_IMPLICIT_LOD
        | OP_IMAGE_SAMPLE_EXPLICIT_LOD
        | OP_IMAGE_FETCH
        | OP_IMAGE_READ => {
            for w in a.iter_mut().skip(2).take(2) {
                f(w);
            }
            for w in a.iter_mut().skip(5) {
                f(w);
            }
            true
        }
        // Image ops with optional literal ImageOperands bitmask at a[5]:
        OP_IMAGE_SAMPLE_DREF_IMPLICIT_LOD
        | OP_IMAGE_SAMPLE_DREF_EXPLICIT_LOD
        | OP_IMAGE_GATHER
        | OP_IMAGE_DREF_GATHER => {
            for w in a.iter_mut().skip(2).take(3) {
                f(w);
            }
            for w in a.iter_mut().skip(6) {
                f(w);
            }
            true
        }
        // OpImageWrite: a[0..3] = image, coord, texel; a[3] = optional literal ImageOperands; a[4..] = IDs.
        OP_IMAGE_WRITE => {
            for w in a.iter_mut().take(3) {
                f(w);
            }
            for w in a.iter_mut().skip(4) {
                f(w);
            }
            true
        }

        // Result-producing ops where every word in a[2..] is an ID:
        OP_ACCESS_CHAIN
        | OP_COMPOSITE_CONSTRUCT
        | OP_VECTOR_EXTRACT_DYNAMIC
        | OP_COPY_OBJECT
        | OP_SAMPLED_IMAGE
        | OP_IMAGE_TEXEL_POINTER
        | OP_IMAGE_QUERY_SIZE_LOD
        | OP_IMAGE_QUERY_SIZE
        | OP_IMAGE_QUERY_LOD
        | OP_IMAGE_QUERY_LEVELS
        | OP_IMAGE_QUERY_SAMPLES
        | OP_CONVERT_F_TO_U
        | OP_CONVERT_F_TO_S
        | OP_CONVERT_S_TO_F
        | OP_CONVERT_U_TO_F
        | OP_U_CONVERT
        | OP_S_CONVERT
        | OP_F_CONVERT
        | OP_CONVERT_U_TO_PTR
        | OP_CONVERT_U_TO_ACCELERATION_STRUCTURE_KHR
        | OP_BITCAST
        | OP_S_NEGATE
        | OP_F_NEGATE
        | OP_I_ADD
        | OP_F_ADD
        | OP_I_SUB
        | OP_F_SUB
        | OP_I_MUL
        | OP_F_MUL
        | OP_U_DIV
        | OP_F_DIV
        | OP_U_MOD
        | OP_I_ADD_CARRY
        | OP_I_SUB_BORROW
        | OP_U_MUL_EXTENDED
        | OP_S_MUL_EXTENDED
        | OP_IS_NAN
        | OP_IS_INF
        | OP_LOGICAL_EQUAL
        | OP_LOGICAL_NOT_EQUAL
        | OP_LOGICAL_OR
        | OP_LOGICAL_AND
        | OP_LOGICAL_NOT
        | OP_SELECT
        | OP_I_EQUAL
        | OP_I_NOT_EQUAL
        | OP_U_GREATER_THAN
        | OP_S_GREATER_THAN
        | OP_U_GREATER_THAN_EQUAL
        | OP_S_GREATER_THAN_EQUAL
        | OP_U_LESS_THAN
        | OP_S_LESS_THAN
        | OP_U_LESS_THAN_EQUAL
        | OP_S_LESS_THAN_EQUAL
        | OP_F_ORD_EQUAL
        | OP_F_UNORD_EQUAL
        | OP_F_ORD_NOT_EQUAL
        | OP_F_UNORD_NOT_EQUAL
        | OP_F_ORD_LESS_THAN
        | OP_F_UNORD_LESS_THAN
        | OP_F_ORD_GREATER_THAN
        | OP_F_UNORD_GREATER_THAN
        | OP_F_ORD_LESS_THAN_EQUAL
        | OP_F_UNORD_LESS_THAN_EQUAL
        | OP_F_ORD_GREATER_THAN_EQUAL
        | OP_F_UNORD_GREATER_THAN_EQUAL
        | OP_SHIFT_RIGHT_LOGICAL
        | OP_SHIFT_RIGHT_ARITHMETIC
        | OP_SHIFT_LEFT_LOGICAL
        | OP_BITWISE_OR
        | OP_BITWISE_XOR
        | OP_BITWISE_AND
        | OP_NOT
        | OP_BITFIELD_INSERT
        | OP_BITFIELD_S_EXTRACT
        | OP_BITFIELD_U_EXTRACT
        | OP_BIT_REVERSE
        | OP_BIT_COUNT
        | OP_ATOMIC_EXCHANGE
        | OP_ATOMIC_COMPARE_EXCHANGE
        | OP_ATOMIC_I_ADD
        | OP_ATOMIC_I_SUB
        | OP_ATOMIC_S_MIN
        | OP_ATOMIC_U_MIN
        | OP_ATOMIC_S_MAX
        | OP_ATOMIC_U_MAX
        | OP_ATOMIC_AND
        | OP_ATOMIC_OR
        | OP_ATOMIC_XOR
        | OP_GROUP_NON_UNIFORM_ANY
        | OP_GROUP_NON_UNIFORM_BROADCAST
        | OP_GROUP_NON_UNIFORM_BROADCAST_FIRST
        | OP_GROUP_NON_UNIFORM_BALLOT
        | OP_GROUP_NON_UNIFORM_INVERSE_BALLOT
        | OP_GROUP_NON_UNIFORM_BALLOT_FIND_LSB
        | OP_GROUP_NON_UNIFORM_BALLOT_FIND_MSB
        | OP_GROUP_NON_UNIFORM_SHUFFLE
        | OP_GROUP_NON_UNIFORM_SHUFFLE_XOR
        | OP_GROUP_NON_UNIFORM_QUAD_BROADCAST
        | OP_GROUP_NON_UNIFORM_QUAD_SWAP
        | OP_RAY_QUERY_PROCEED_KHR
        | OP_RAY_QUERY_GET_INTERSECTION_TYPE_KHR
        | OP_RAY_QUERY_GET_INTERSECTION_T_KHR
        | OP_RAY_QUERY_GET_INTERSECTION_INSTANCE_CUSTOM_INDEX_KHR
        | OP_RAY_QUERY_GET_INTERSECTION_INSTANCE_ID_KHR
        | OP_RAY_QUERY_GET_INTERSECTION_INSTANCE_SBT_OFFSET_KHR
        | OP_RAY_QUERY_GET_INTERSECTION_GEOMETRY_INDEX_KHR
        | OP_RAY_QUERY_GET_INTERSECTION_PRIMITIVE_INDEX_KHR
        | OP_RAY_QUERY_GET_INTERSECTION_BARYCENTRICS_KHR
        | OP_RAY_QUERY_GET_INTERSECTION_FRONT_FACE_KHR
        | OP_RAY_QUERY_GET_INTERSECTION_TRIANGLE_VERTEX_POSITIONS_KHR
        | OP_RAY_QUERY_GET_INTERSECTION_OBJECT_TO_WORLD_KHR => {
            for w in a.iter_mut().skip(2) {
                f(w);
            }
            true
        }

        _ => false,
    }
}

struct BlockRange {
    inst_start: usize,
    inst_end: usize,
    succs: Vec<usize>,
}

/// Compute immediate dominators for reachable blocks of a function via Cooper-Harvey-Kennedy.
///
/// Returns `(dom_children, rpo_order)` where `dom_children[b]` lists the blocks immediately
/// dominated by `b` in deterministic RPO order.
fn compute_dom_tree(blocks: &[BlockRange]) -> Vec<Vec<usize>> {
    let n = blocks.len();
    if n == 0 {
        return Vec::new();
    }

    // Iterative DFS from entry block 0 to compute postorder -> RPO.
    let mut visited = vec![false; n];
    let mut postorder = Vec::with_capacity(n);
    let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
    visited[0] = true;
    while let Some((b, next_idx)) = stack.last_mut() {
        let b = *b;
        if *next_idx < blocks[b].succs.len() {
            let succ = blocks[b].succs[*next_idx];
            *next_idx += 1;
            if !visited[succ] {
                visited[succ] = true;
                stack.push((succ, 0));
            }
        } else {
            postorder.push(b);
            stack.pop();
        }
    }
    postorder.reverse();
    let rpo = postorder;
    let rpo_len = rpo.len();
    let mut rpo_num = vec![usize::MAX; n];
    for (idx, &b) in rpo.iter().enumerate() {
        rpo_num[b] = idx;
    }

    // Build reachable predecessor lists indexed by RPO number.
    let mut preds_rpo: Vec<Vec<usize>> = vec![Vec::new(); rpo_len];
    for (u_rpo, &u) in rpo.iter().enumerate() {
        for &v in &blocks[u].succs {
            let v_rpo = rpo_num[v];
            if v_rpo != usize::MAX {
                preds_rpo[v_rpo].push(u_rpo);
            }
        }
    }

    // Cooper-Harvey-Kennedy iterative dominators in RPO index space.
    let mut idom = vec![usize::MAX; rpo_len];
    idom[0] = 0;
    let intersect = |mut b1: usize, mut b2: usize, idom: &[usize]| -> usize {
        while b1 != b2 {
            while b1 > b2 {
                b1 = idom[b1];
            }
            while b2 > b1 {
                b2 = idom[b2];
            }
        }
        b1
    };

    let mut changed = true;
    while changed {
        changed = false;
        for b in 1..rpo_len {
            let mut new_idom = usize::MAX;
            for &p in &preds_rpo[b] {
                if idom[p] != usize::MAX {
                    new_idom = if new_idom == usize::MAX {
                        p
                    } else {
                        intersect(p, new_idom, &idom)
                    };
                }
            }
            if new_idom != usize::MAX && idom[b] != new_idom {
                idom[b] = new_idom;
                changed = true;
            }
        }
    }

    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for b_rpo in 1..rpo_len {
        let p_rpo = idom[b_rpo];
        if p_rpo != usize::MAX {
            children[rpo[p_rpo]].push(rpo[b_rpo]);
        }
    }
    children
}

fn resolve(replace: &[u32], mut id: u32) -> u32 {
    while let Some(&next) = replace.get(id as usize)
        && next != 0
    {
        id = next;
    }
    id
}

/// Eliminate redundant pure instructions dominated by an identical computation in the same function.
pub(super) fn eliminate_redundant_pure(
    words: &mut Vec<u32>,
    mut owners: Option<&mut Vec<super::op_tally::Key>>,
) {
    let insts = instructions(words);
    let bound = words[3] as usize;
    if bound <= 1 {
        return;
    }

    let glsl_str = super::builder::encode_string("GLSL.std.450");
    let mut glsl = None;
    let mut decs_by_id: HashMap<u32, Vec<Vec<u32>>> = HashMap::new();
    let mut pinned = vec![false; bound];
    let mut functions: Vec<(usize, usize)> = Vec::new();

    let mut fn_start = None;
    for (k, &(at, op, len)) in insts.iter().enumerate() {
        let a = &words[at + 1..at + len];
        match op {
            OP_EXT_INST_IMPORT if a.len() > 1 && &a[1..] == glsl_str.as_slice() => {
                glsl = Some(a[0]);
            }
            OP_DECORATE | OP_DECORATE_ID if a.len() >= 2 => {
                let target = a[0];
                if !allowed_value_decoration(a[1]) {
                    if let Some(p) = pinned.get_mut(target as usize) {
                        *p = true;
                    }
                } else {
                    decs_by_id.entry(target).or_default().push(a[1..].to_vec());
                }
            }
            OP_FUNCTION => {
                fn_start = Some(k);
            }
            OP_FUNCTION_END => {
                if let Some(start) = fn_start.take() {
                    functions.push((start, k));
                }
            }
            _ if fn_start.is_some() => {
                let mut scratch = a.to_vec();
                if !visit_value_operands(op, &mut scratch, |_| {}) {
                    for &w in a {
                        if let Some(p) = pinned.get_mut(w as usize) {
                            *p = true;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    for decs in decs_by_id.values_mut() {
        decs.sort();
    }

    let mut replace = vec![0u32; bound];
    let mut any_replaced = false;

    for (fn_begin, fn_end) in functions {
        // Partition instructions inside this function into basic blocks.
        let mut label_to_block: HashMap<u32, usize> = HashMap::new();
        let mut block_starts: Vec<usize> = Vec::new();
        for (offset, &(at, op, _)) in insts[(fn_begin + 1)..fn_end].iter().enumerate() {
            let k = fn_begin + 1 + offset;
            if op == OP_LABEL {
                let lbl = words[at + 1];
                let idx = block_starts.len();
                label_to_block.insert(lbl, idx);
                block_starts.push(k);
            }
        }
        if block_starts.len() < 2 {
            // Single-block functions are already deduplicated by `SpirvBuilder::in_block`.
            continue;
        }

        let mut blocks: Vec<BlockRange> = Vec::with_capacity(block_starts.len());
        for (bi, &start) in block_starts.iter().enumerate() {
            let end = block_starts.get(bi + 1).copied().unwrap_or(fn_end);
            let mut succs = Vec::new();
            if end > start {
                let (t_at, t_op, t_len) = insts[end - 1];
                let ta = &words[t_at + 1..t_at + t_len];
                match t_op {
                    OP_BRANCH if !ta.is_empty() => {
                        if let Some(&s) = label_to_block.get(&ta[0]) {
                            succs.push(s);
                        }
                    }
                    OP_BRANCH_CONDITIONAL if ta.len() >= 3 => {
                        if let Some(&s) = label_to_block.get(&ta[1]) {
                            succs.push(s);
                        }
                        if let Some(&s) = label_to_block.get(&ta[2])
                            && !succs.contains(&s)
                        {
                            succs.push(s);
                        }
                    }
                    OP_SWITCH if ta.len() >= 2 => {
                        if let Some(&s) = label_to_block.get(&ta[1]) {
                            succs.push(s);
                        }
                        let mut i = 3;
                        while i < ta.len() {
                            if let Some(&s) = label_to_block.get(&ta[i])
                                && !succs.contains(&s)
                            {
                                succs.push(s);
                            }
                            i += 2;
                        }
                    }
                    _ => {}
                }
            }
            blocks.push(BlockRange {
                inst_start: start,
                inst_end: end,
                succs,
            });
        }

        let dom_children = compute_dom_tree(&blocks);

        // Iterative DFS over the dominator tree with scoped expression map + undo log.
        enum Frame {
            Enter(usize),
            Leave(usize),
        }
        let mut table: HashMap<ExprKey, u32> = HashMap::new();
        let mut undo: Vec<ExprKey> = Vec::new();
        let mut dfs: Vec<Frame> = vec![Frame::Enter(0)];

        while let Some(frame) = dfs.pop() {
            match frame {
                Frame::Leave(mark) => {
                    while undo.len() > mark {
                        if let Some(k) = undo.pop() {
                            table.remove(&k);
                        }
                    }
                }
                Frame::Enter(b) => {
                    let mark = undo.len();
                    dfs.push(Frame::Leave(mark));

                    let br = &blocks[b];
                    for &(at, op, len) in &insts[(br.inst_start + 1)..br.inst_end] {
                        let a = &words[at + 1..at + len];
                        if !is_gvn_pure(op, a, glsl) || a.len() < 2 {
                            continue;
                        }
                        let res_ty = a[0];
                        let res_id = a[1];
                        if (res_id as usize) >= bound || pinned[res_id as usize] {
                            continue;
                        }

                        // Build canonicalized operand list with value IDs resolved through `replace`.
                        let mut norm = a.to_vec();
                        let ok = visit_value_operands(op, &mut norm, |w| {
                            *w = resolve(&replace, *w);
                        });
                        if !ok {
                            continue;
                        }
                        let mut ops = norm[2..].to_vec();
                        if is_commutative_int_or_bool(op) && ops.len() == 2 && ops[0] > ops[1] {
                            ops.swap(0, 1);
                        }
                        let decs = decs_by_id.get(&res_id).cloned().unwrap_or_default();
                        let key = ExprKey {
                            op,
                            res_ty,
                            operands: ops,
                            decs,
                        };
                        if let Some(&existing) = table.get(&key) {
                            replace[res_id as usize] = existing;
                            any_replaced = true;
                        } else {
                            table.insert(key.clone(), res_id);
                            undo.push(key);
                        }
                    }

                    // Push children in reverse so we visit them in RPO order.
                    for &child in dom_children[b].iter().rev() {
                        dfs.push(Frame::Enter(child));
                    }
                }
            }
        }
    }

    if !any_replaced {
        return;
    }

    // Rewrite every surviving instruction in place and drop replaced definitions and their metadata.
    let mut write = 5;
    let mut kept = 0;
    let mut inside_fn = false;
    for (k, &(at, op, len)) in insts.iter().enumerate() {
        if op == OP_FUNCTION {
            inside_fn = true;
        }
        let drop_inst = match op {
            OP_NAME | OP_DECORATE | OP_DECORATE_ID => {
                let target = words[at + 1] as usize;
                target < bound && replace[target] != 0
            }
            _ if inside_fn && len >= 3 && is_gvn_pure(op, &words[at + 1..at + len], glsl) => {
                let res_id = words[at + 2] as usize;
                res_id < bound && replace[res_id] != 0
            }
            _ => false,
        };
        if op == OP_FUNCTION_END {
            inside_fn = false;
        }
        if drop_inst {
            continue;
        }

        if inside_fn && op != OP_FUNCTION {
            let a = &mut words[at + 1..at + len];
            visit_value_operands(op, a, |w| {
                let mapped = resolve(&replace, *w);
                if mapped != 0 {
                    *w = mapped;
                }
            });
        }
        words.copy_within(at..at + len, write);
        write += len;
        if let Some(keys) = owners.as_deref_mut() {
            keys[kept] = keys[k];
        }
        kept += 1;
    }
    words.truncate(write);
    if let Some(keys) = owners {
        keys.truncate(kept);
    }
}

#[cfg(test)]
mod tests {
    use super::super::builder::SpirvBuilder;
    use super::super::dead_code::instructions;
    use super::*;

    fn count_op(words: &[u32], target_op: u32) -> usize {
        instructions(words)
            .into_iter()
            .filter(|&(_, op, _)| op == target_op)
            .count()
    }

    /// A pure expression computed before a selection diamond dominates both the arm and the merge
    /// block, so recomputing it in the merge block (including commutatively) collapses to the
    /// dominating value.
    #[test]
    fn reuses_pure_expression_across_dominating_guard_diamond() {
        let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
        b.enable_dominator_cse();
        let u32_ty = b.ty_u32();
        let bool_ty = b.ty_bool();
        let v_a = b.local_var(u32_ty);
        let v_b = b.local_var(u32_ty);
        let v_out = b.local_var(u32_ty);
        let zero = b.const_u32(0);
        let one = b.const_u32(1);

        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let a = b.load(u32_ty, v_a);
        let c = b.load(u32_ty, v_b);
        let mask1 = b.emit_res(OP_BITWISE_AND, u32_ty, &[a, c]);
        let cond1 = b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[mask1, zero]);

        let then_lbl = b.alloc_id();
        let merge_lbl = b.alloc_id();
        b.selection_merge(merge_lbl);
        b.branch_cond(cond1, then_lbl, merge_lbl);

        b.label(then_lbl);
        b.store(v_out, one);
        b.branch(merge_lbl);

        b.label(merge_lbl);
        // Recompute the exact same (commuted) BitwiseAnd + INotEqual in the dominated merge block.
        let mask2 = b.emit_res(OP_BITWISE_AND, u32_ty, &[c, a]);
        let cond2 = b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[mask2, zero]);
        let picked = b.select(u32_ty, cond2, a, c);
        b.store(v_out, picked);
        b.ret();

        let words = b.finish(entry);
        assert_eq!(count_op(&words, OP_BITWISE_AND), 1);
        assert_eq!(count_op(&words, OP_I_NOT_EQUAL), 1);
    }

    /// Sibling arms of a selection diamond do not dominate each other; identical pure expressions
    /// in the two arms must remain distinct so SPIR-V dominance stays valid.
    #[test]
    fn sibling_branches_do_not_reuse_each_others_values() {
        let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
        b.enable_dominator_cse();
        let u32_ty = b.ty_u32();
        let bool_ty = b.ty_bool();
        let v_a = b.local_var(u32_ty);
        let v_b = b.local_var(u32_ty);
        let out_ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, u32_ty);
        let out_addr = b.const_u64(0x1000);
        let zero = b.const_u32(0);

        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let out_ptr = b.emit_res(OP_CONVERT_U_TO_PTR, out_ptr_ty, &[out_addr]);
        let a = b.load(u32_ty, v_a);
        let c = b.load(u32_ty, v_b);
        let cond = b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[a, zero]);

        let left = b.alloc_id();
        let right = b.alloc_id();
        let merge = b.alloc_id();
        b.selection_merge(merge);
        b.branch_cond(cond, left, right);

        b.label(left);
        let l_and = b.emit_res(OP_BITWISE_AND, u32_ty, &[a, c]);
        b.store_aligned(out_ptr, l_and, 4);
        b.branch(merge);

        b.label(right);
        let r_and = b.emit_res(OP_BITWISE_AND, u32_ty, &[a, c]);
        b.store_aligned(out_ptr, r_and, 4);
        b.branch(merge);

        b.label(merge);
        b.ret();

        let words = b.finish(entry);
        assert_eq!(
            count_op(&words, OP_BITWISE_AND),
            2,
            "sibling branches do not dominate each other"
        );
    }

    /// Float-to-integer conversions (`OpConvertFToU`/`OpConvertFToS`) and loads are never reused
    /// across dominating blocks.
    #[test]
    fn non_reusable_ops_are_not_deduplicated_across_blocks() {
        let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
        b.enable_dominator_cse();
        let f32_ty = b.ty_f32();
        let u32_ty = b.ty_u32();
        let v_f = b.local_var(f32_ty);
        let out_ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, u32_ty);
        let out_addr = b.const_u64(0x2000);

        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let out_ptr = b.emit_res(OP_CONVERT_U_TO_PTR, out_ptr_ty, &[out_addr]);
        let x = b.load(f32_ty, v_f);
        let c1 = b.emit_res(OP_CONVERT_F_TO_U, u32_ty, &[x]);
        b.store_aligned(out_ptr, c1, 4);
        let next = b.alloc_id();
        b.branch(next);

        b.label(next);
        let c2 = b.emit_res(OP_CONVERT_F_TO_U, u32_ty, &[x]);
        let sum = b.emit_res(OP_I_ADD, u32_ty, &[c1, c2]);
        b.store_aligned(out_ptr, sum, 4);
        b.ret();

        let words = b.finish(entry);
        assert_eq!(count_op(&words, OP_CONVERT_F_TO_U), 2);
    }

    /// A `NoContraction` float op must not be merged with an undecorated float op (or vice versa),
    /// while two identically decorated float ops across dominating blocks do merge.
    #[test]
    fn respects_float_decoration_boundaries() {
        let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
        b.enable_dominator_cse();
        let f32_ty = b.ty_f32();
        let v_a = b.local_var(f32_ty);
        let v_b = b.local_var(f32_ty);
        let out_ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, f32_ty);
        let out_addr = b.const_u64(0x3000);

        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let out_ptr = b.emit_res(OP_CONVERT_U_TO_PTR, out_ptr_ty, &[out_addr]);
        let x = b.load(f32_ty, v_a);
        let y = b.load(f32_ty, v_b);
        // `emit_res` decorates OP_F_ADD with NoContraction automatically.
        let s1 = b.emit_res(OP_F_ADD, f32_ty, &[x, y]);
        b.store_aligned(out_ptr, s1, 4);
        let next = b.alloc_id();
        b.branch(next);

        b.label(next);
        let s2 = b.emit_res(OP_F_ADD, f32_ty, &[x, y]);
        let s3 = b.emit_res(OP_F_ADD, f32_ty, &[s1, s2]);
        b.store_aligned(out_ptr, s3, 4);
        b.ret();

        let words = b.finish(entry);
        // s1 and s2 share identical NoContraction decoration -> collapsed to 1, plus s3 = 2 total.
        assert_eq!(count_op(&words, OP_F_ADD), 2);
    }

    /// Cascading 64-bit buffer address calculation (`OpUMulExtended` -> `OpCompositeExtract` ->
    /// `OpCompositeConstruct` -> `OpBitcast`) collapses in one pass across dominating blocks, while
    /// leaving output untouched when dominator CSE is disabled.
    #[test]
    fn reuses_64bit_umul_extended_address_chain_and_respects_enable_flag() {
        let build = |enable: bool| {
            let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
            if enable {
                b.enable_dominator_cse();
            }
            let u32_ty = b.ty_u32();
            let u64_ty = b.ty_u64();
            let vec2_u32 = b.ty_vec(u32_ty, 2);
            let mul_struct = b.ty_carry_result();
            let v_a = b.local_var(u32_ty);
            let v_b = b.local_var(u32_ty);
            let out_ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, u64_ty);
            let out_addr = b.const_u64(0x4000);

            let entry = b.alloc_id();
            b.enter_entry_block(entry);
            let out_ptr = b.emit_res(OP_CONVERT_U_TO_PTR, out_ptr_ty, &[out_addr]);
            let a = b.load(u32_ty, v_a);
            let c = b.load(u32_ty, v_b);
            let m1 = b.emit_res(OP_U_MUL_EXTENDED, mul_struct, &[a, c]);
            let lo1 = b.composite_extract(u32_ty, m1, 0);
            let hi1 = b.composite_extract(u32_ty, m1, 1);
            let pair1 = b.composite_construct(vec2_u32, &[lo1, hi1]);
            let addr1 = b.bitcast(u64_ty, pair1);
            b.store_aligned(out_ptr, addr1, 8);

            let next = b.alloc_id();
            b.branch(next);

            b.label(next);
            let m2 = b.emit_res(OP_U_MUL_EXTENDED, mul_struct, &[a, c]);
            let lo2 = b.composite_extract(u32_ty, m2, 0);
            let hi2 = b.composite_extract(u32_ty, m2, 1);
            let pair2 = b.composite_construct(vec2_u32, &[lo2, hi2]);
            let addr2 = b.bitcast(u64_ty, pair2);
            let sum = b.emit_res(OP_I_ADD, u64_ty, &[addr1, addr2]);
            b.store_aligned(out_ptr, sum, 8);
            b.ret();

            b.finish(entry)
        };

        let off = build(false);
        let on = build(true);
        assert_eq!(count_op(&off, OP_U_MUL_EXTENDED), 2);
        assert_eq!(count_op(&off, OP_BITCAST), 2);
        assert_eq!(count_op(&on, OP_U_MUL_EXTENDED), 1);
        assert_eq!(count_op(&on, OP_COMPOSITE_EXTRACT), 2);
        assert_eq!(count_op(&on, OP_COMPOSITE_CONSTRUCT), 1);
        assert_eq!(count_op(&on, OP_BITCAST), 1);
    }
}
