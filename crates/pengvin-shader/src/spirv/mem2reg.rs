//! Pruned-SSA promotion of non-address-taken `Function`-storage-class variables (`#1551` / `U80m`).
//!
//! `pengvin-shader` allocates `Function`-scope `OpVariable` slots for VGPRs, SGPRs, and lowering
//! temporaries. On NVIDIA targets, keeping hundreds of `Function` variables and tens of thousands
//! of `OpLoad`/`OpStore` instructions forces the driver to reconstruct SSA and run register
//! allocation over large dead-store / variable graphs.
//!
//! This pass promotes every undecorated, non-address-taken `Function` variable accessed solely
//! through plain `OpLoad`/`OpStore` into pruned SSA `OpPhi` values (using exact backward liveness
//! and Cooper-Harvey-Kennedy dominance frontiers) and removes all promoted `OpLoad`, `OpStore`,
//! and `OpVariable` instructions — including write-only variables that need zero `OpPhi`s.

use std::collections::HashMap;

use super::dead_code::instructions;
use super::gvn::visit_value_operands;
use super::ops::*;

struct BlockInfo {
    label: u32,
    label_k: usize,
    inst_start: usize,
    inst_end: usize,
    succs: Vec<usize>,
    preds: Vec<usize>,
}

struct CandidateVar {
    var_id: u32,
    var_k: usize,
    pointee_ty: u32,
    init_id: Option<u32>,
    eligible: bool,
    load_count: u32,
}

struct PendingPhi {
    phi_id: u32,
    res_ty: u32,
    var_live_idx: usize,
    incomings: Vec<(u32, u32)>, // (val_id, pred_label)
    dropped: bool,
}

fn resolve(replace: &[u32], mut id: u32) -> u32 {
    while let Some(&next) = replace.get(id as usize)
        && next != 0
    {
        id = next;
    }
    id
}

#[inline]
fn bit_get(bits: &[u64], idx: usize) -> bool {
    (bits[idx / 64] & (1u64 << (idx % 64))) != 0
}

#[inline]
fn bit_set(bits: &mut [u64], idx: usize) {
    bits[idx / 64] |= 1u64 << (idx % 64);
}

struct DomInfo {
    rpo: Vec<usize>,
    reachable: Vec<bool>,
    dom_children: Vec<Vec<usize>>,
    df: Vec<Vec<usize>>,
}

/// Compute reachable RPO, dominator-tree children, and exact dominance frontiers for a function
/// CFG rooted at block 0.
fn compute_dom_and_frontiers(blocks: &[BlockInfo]) -> DomInfo {
    let n = blocks.len();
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

    let mut preds_rpo: Vec<Vec<usize>> = vec![Vec::new(); rpo_len];
    for (u_rpo, &u) in rpo.iter().enumerate() {
        for &v in &blocks[u].succs {
            let v_rpo = rpo_num[v];
            if v_rpo != usize::MAX {
                preds_rpo[v_rpo].push(u_rpo);
            }
        }
    }

    let mut idom_rpo = vec![usize::MAX; rpo_len];
    idom_rpo[0] = 0;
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
                if idom_rpo[p] != usize::MAX {
                    new_idom = if new_idom == usize::MAX {
                        p
                    } else {
                        intersect(p, new_idom, &idom_rpo)
                    };
                }
            }
            if new_idom != usize::MAX && idom_rpo[b] != new_idom {
                idom_rpo[b] = new_idom;
                changed = true;
            }
        }
    }

    let mut dom_children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for b_rpo in 1..rpo_len {
        let b = rpo[b_rpo];
        let p_rpo = idom_rpo[b_rpo];
        if p_rpo != usize::MAX {
            let p = rpo[p_rpo];
            dom_children[p].push(b);
        }
    }

    // Standard Cooper-Harvey-Kennedy dominance frontier construction over reachable blocks.
    let mut df: Vec<Vec<usize>> = vec![Vec::new(); n];
    for b_rpo in 0..rpo_len {
        if preds_rpo[b_rpo].len() < 2 {
            continue;
        }
        let b = rpo[b_rpo];
        let stop = idom_rpo[b_rpo];
        for &p_rpo in &preds_rpo[b_rpo] {
            let mut runner = p_rpo;
            while runner != stop && runner != usize::MAX {
                let r_blk = rpo[runner];
                if !df[r_blk].contains(&b) {
                    df[r_blk].push(b);
                }
                runner = idom_rpo[runner];
            }
        }
    }

    DomInfo {
        rpo,
        reachable: visited,
        dom_children,
        df,
    }
}

/// Promote undecorated, non-address-taken `Function` variables to pruned SSA `OpPhi` values and
/// drop all promoted `OpLoad`, `OpStore`, and `OpVariable` instructions.
pub(super) fn promote_function_vars(
    words: &mut Vec<u32>,
    owners: Option<&mut Vec<super::op_tally::Key>>,
    preserve_loop_vars: bool,
) {
    let insts = instructions(words);
    let initial_bound = words[3] as usize;
    if initial_bound <= 1 {
        return;
    }

    let mut ptr_pointee: HashMap<u32, u32> = HashMap::new();
    let mut decorated = vec![false; initial_bound];
    let mut pinned = vec![false; initial_bound];
    let mut functions: Vec<(usize, usize)> = Vec::new();

    let mut fn_start = None;
    for (k, &(at, op, len)) in insts.iter().enumerate() {
        let a = &words[at + 1..at + len];
        match op {
            OP_TYPE_POINTER if a.len() >= 3 => {
                ptr_pointee.insert(a[0], a[2]);
            }
            OP_DECORATE | OP_DECORATE_ID if !a.is_empty() => {
                if let Some(d) = decorated.get_mut(a[0] as usize) {
                    *d = true;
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

    let mut next_id = words[3];
    let mut replace = vec![0u32; initial_bound];
    let mut drop_inst = vec![false; insts.len()];
    let mut dropped_ids = vec![false; initial_bound];
    let mut label_phis: HashMap<usize, Vec<PendingPhi>> = HashMap::new();
    let mut any_changed = false;

    for (fn_begin, fn_end) in functions {
        // Partition instructions inside this function into basic blocks.
        let mut label_to_block: HashMap<u32, usize> = HashMap::new();
        let mut block_starts: Vec<usize> = Vec::new();
        let mut block_labels: Vec<u32> = Vec::new();
        for (offset, &(at, op, _)) in insts[(fn_begin + 1)..fn_end].iter().enumerate() {
            let k = fn_begin + 1 + offset;
            if op == OP_LABEL {
                let lbl = words[at + 1];
                let idx = block_starts.len();
                label_to_block.insert(lbl, idx);
                block_starts.push(k);
                block_labels.push(lbl);
            }
        }
        if block_starts.is_empty() {
            continue;
        }

        let nblk = block_starts.len();
        let mut blocks: Vec<BlockInfo> = Vec::with_capacity(nblk);
        let mut preds_all: Vec<Vec<usize>> = vec![Vec::new(); nblk];
        for (bi, &start) in block_starts.iter().enumerate() {
            let end = block_starts.get(bi + 1).copied().unwrap_or(fn_end);
            let mut succs = Vec::new();
            if end > start {
                let (t_at, t_op, t_len) = insts[end - 1];
                let ta = &words[t_at + 1..t_at + t_len];
                let mut add_succ = |lbl: u32| {
                    if let Some(&s) = label_to_block.get(&lbl)
                        && !succs.contains(&s)
                    {
                        succs.push(s);
                        preds_all[s].push(bi);
                    }
                };
                match t_op {
                    OP_BRANCH if !ta.is_empty() => add_succ(ta[0]),
                    OP_BRANCH_CONDITIONAL if ta.len() >= 3 => {
                        add_succ(ta[1]);
                        add_succ(ta[2]);
                    }
                    OP_SWITCH if ta.len() >= 2 => {
                        add_succ(ta[1]);
                        let mut i = 3;
                        while i < ta.len() {
                            add_succ(ta[i]);
                            i += 2;
                        }
                    }
                    _ => {}
                }
            }
            blocks.push(BlockInfo {
                label: block_labels[bi],
                label_k: start,
                inst_start: start,
                inst_end: end,
                succs,
                preds: Vec::new(),
            });
        }
        for (bi, ps) in preds_all.into_iter().enumerate() {
            blocks[bi].preds = ps;
        }

        let DomInfo { rpo, reachable, dom_children, df } = compute_dom_and_frontiers(&blocks);
        let blocked_phis: Vec<bool> = blocks
            .iter()
            .map(|b| {
                b.preds.iter().any(|&p| !reachable[p])
                    || preserve_loop_vars
                        && insts[b.inst_start..b.inst_end]
                            .iter()
                            .any(|&(_, op, _)| op == OP_LOOP_MERGE)
            })
            .collect();

        // Collect Function-scope OpVariable candidates from entry block 0.
        let mut cands: Vec<CandidateVar> = Vec::new();
        let mut var_to_cand: HashMap<u32, usize> = HashMap::new();
        for (offset, &(at, op, len)) in insts[(blocks[0].inst_start + 1)..blocks[0].inst_end].iter().enumerate() {
            let k = blocks[0].inst_start + 1 + offset;
            if op != OP_VARIABLE {
                continue;
            }
            let a = &words[at + 1..at + len];
            if a.len() < 3 || a.len() > 4 || a[2] != SC_FUNCTION {
                continue;
            }
            let ptr_ty = a[0];
            let var_id = a[1];
            let Some(&pointee_ty) = ptr_pointee.get(&ptr_ty) else {
                continue;
            };
            if (var_id as usize) >= initial_bound
                || decorated[var_id as usize]
                || pinned[var_id as usize]
            {
                continue;
            }
            let init_id = a.get(3).copied();
            let idx = cands.len();
            cands.push(CandidateVar {
                var_id,
                var_k: k,
                pointee_ty,
                init_id,
                eligible: true,
                load_count: 0,
            });
            var_to_cand.insert(var_id, idx);
        }
        if cands.is_empty() {
            continue;
        }

        // Verify every use of every candidate inside the function.
        for (bi, blk) in blocks.iter().enumerate() {
            for &(at, op, len) in &insts[(blk.inst_start + 1)..blk.inst_end] {
                let a = &words[at + 1..at + len];
                match op {
                    OP_VARIABLE => {}
                    OP_LOAD if a.len() == 3 => {
                        let res_id = a[1];
                        let ptr = a[2];
                        if let Some(&ci) = var_to_cand.get(&ptr) {
                            if !reachable[bi]
                                || (res_id as usize) >= initial_bound
                                || decorated[res_id as usize]
                                || pinned[res_id as usize]
                                || res_id == ptr
                            {
                                cands[ci].eligible = false;
                            } else {
                                cands[ci].load_count += 1;
                            }
                        }
                    }
                    OP_STORE if a.len() == 2 => {
                        let ptr = a[0];
                        let val = a[1];
                        if let Some(&ci) = var_to_cand.get(&val) {
                            cands[ci].eligible = false;
                        }
                        if let Some(&ci) = var_to_cand.get(&ptr)
                            && !reachable[bi]
                        {
                            cands[ci].eligible = false;
                        }
                    }
                    _ => {
                        let mut scratch = a.to_vec();
                        let ok = visit_value_operands(op, &mut scratch, |w| {
                            if let Some(&ci) = var_to_cand.get(w) {
                                cands[ci].eligible = false;
                            }
                        });
                        if !ok {
                            for &w in a {
                                if let Some(&ci) = var_to_cand.get(&w) {
                                    cands[ci].eligible = false;
                                }
                            }
                        }
                    }
                }
            }
        }

        // Partition eligible candidates into write-only (no loads -> drop immediately) and live.
        let mut write_only_cands: Vec<usize> = Vec::new();
        let mut live_cands: Vec<usize> = Vec::new();
        let mut cand_to_live: Vec<usize> = vec![usize::MAX; cands.len()];
        for (ci, c) in cands.iter().enumerate() {
            if !c.eligible {
                continue;
            }
            if c.load_count == 0 {
                write_only_cands.push(ci);
            } else {
                cand_to_live[ci] = live_cands.len();
                live_cands.push(ci);
            }
        }

        // Drop all write-only / unused Function variables and their stores immediately.
        if !write_only_cands.is_empty() {
            let mut is_wo = vec![false; cands.len()];
            for &ci in &write_only_cands {
                is_wo[ci] = true;
                drop_inst[cands[ci].var_k] = true;
                dropped_ids[cands[ci].var_id as usize] = true;
                any_changed = true;
            }
            for blk in &blocks {
                for k in (blk.inst_start + 1)..blk.inst_end {
                    let (at, op, len) = insts[k];
                    if op == OP_STORE && len == 3 {
                        let ptr = words[at + 1];
                        if let Some(&ci) = var_to_cand.get(&ptr)
                            && is_wo[ci]
                        {
                            drop_inst[k] = true;
                        }
                    }
                }
            }
        }

        let m = live_cands.len();
        if m == 0 {
            continue;
        }

        // Exact per-variable backward liveness over reachable blocks.
        let wpb = m.div_ceil(64);
        let mut use_before_def = vec![0u64; nblk * wpb];
        let mut def_in = vec![0u64; nblk * wpb];
        let mut def_blocks: Vec<Vec<usize>> = vec![Vec::new(); m];

        for &bi in &rpo {
            let blk = &blocks[bi];
            let base = bi * wpb;
            for &(at, op, len) in &insts[(blk.inst_start + 1)..blk.inst_end] {
                if op == OP_LOAD && len == 4 {
                    let ptr = words[at + 3];
                    if let Some(&ci) = var_to_cand.get(&ptr) {
                        let li = cand_to_live[ci];
                        if li != usize::MAX && !bit_get(&def_in[base..base + wpb], li) {
                            bit_set(&mut use_before_def[base..base + wpb], li);
                        }
                    }
                } else if op == OP_STORE && len == 3 {
                    let ptr = words[at + 1];
                    if let Some(&ci) = var_to_cand.get(&ptr) {
                        let li = cand_to_live[ci];
                        if li != usize::MAX && !bit_get(&def_in[base..base + wpb], li) {
                            bit_set(&mut def_in[base..base + wpb], li);
                            def_blocks[li].push(bi);
                        }
                    }
                }
            }
        }

        let mut live_in = use_before_def.clone();
        let mut live_out = vec![0u64; nblk * wpb];
        let mut changed = true;
        while changed {
            changed = false;
            for &bi in rpo.iter().rev() {
                let base = bi * wpb;
                for &s in &blocks[bi].succs {
                    if !reachable[s] {
                        continue;
                    }
                    let sbase = s * wpb;
                    for w in 0..wpb {
                        live_out[base + w] |= live_in[sbase + w];
                    }
                }
                for w in 0..wpb {
                    let new_in = use_before_def[base + w] | (live_out[base + w] & !def_in[base + w]);
                    if new_in != live_in[base + w] {
                        live_in[base + w] = new_in;
                        changed = true;
                    }
                }
            }
        }

        // Disqualify any uninitialized live variable that is live-in at entry block 0.
        let mut live_active = vec![true; m];
        for (li, &ci) in live_cands.iter().enumerate() {
            if cands[ci].init_id.is_none() && bit_get(&live_in[0..wpb], li) {
                live_active[li] = false;
            }
        }

        // Pruned iterated dominance frontier OpPhi placement.
        let mut block_phi_vars: Vec<Vec<usize>> = vec![Vec::new(); nblk];
        let mut has_phi_mark = vec![0u32; nblk];
        let mut mark_gen = 0u32;
        let mut wl = Vec::new();

        for (li, &ci) in live_cands.iter().enumerate() {
            if !live_active[li] {
                continue;
            }
            mark_gen += 1;
            wl.clear();
            for &db in &def_blocks[li] {
                wl.push(db);
            }
            let mut placed: Vec<usize> = Vec::new();
            let mut ok = true;
            while let Some(b) = wl.pop() {
                for &y in &df[b] {
                    if has_phi_mark[y] == mark_gen {
                        continue;
                    }
                    if !bit_get(&live_in[y * wpb..(y + 1) * wpb], li) {
                        continue;
                    }
                    if blocked_phis[y] {
                        ok = false;
                        break;
                    }
                    has_phi_mark[y] = mark_gen;
                    placed.push(y);
                    if !bit_get(&def_in[y * wpb..(y + 1) * wpb], li) {
                        wl.push(y);
                    }
                }
                if !ok {
                    break;
                }
            }
            if !ok {
                live_active[li] = false;
            } else {
                // Keep variable order deterministic across all blocks.
                for y in placed {
                    block_phi_vars[y].push(li);
                }
                let _ = ci;
            }
        }

        if !live_active.iter().any(|&a| a) {
            continue;
        }

        // Allocate fresh OpPhi IDs per block in deterministic (block, var) order.
        let mut fn_phis: Vec<PendingPhi> = Vec::new();
        let mut block_phi_indices: Vec<Vec<usize>> = vec![Vec::new(); nblk];
        for (bi, vars) in block_phi_vars.iter().enumerate() {
            for &li in vars {
                let ci = live_cands[li];
                let phi_id = next_id;
                next_id += 1;
                let idx = fn_phis.len();
                fn_phis.push(PendingPhi {
                    phi_id,
                    res_ty: cands[ci].pointee_ty,
                    var_live_idx: li,
                    incomings: Vec::with_capacity(blocks[bi].preds.len()),
                    dropped: false,
                });
                block_phi_indices[bi].push(idx);
            }
        }
        if (next_id as usize) > replace.len() {
            replace.resize(next_id as usize, 0);
        }

        // Iterative dominator-tree DFS renaming with undo stack.
        let mut current_val: Vec<u32> = live_cands
            .iter()
            .map(|&ci| cands[ci].init_id.unwrap_or(0))
            .collect();
        let mut undo: Vec<(usize, u32)> = Vec::new();
        enum Frame {
            Enter(usize),
            Leave(usize),
        }
        let mut dfs: Vec<Frame> = vec![Frame::Enter(0)];

        while let Some(frame) = dfs.pop() {
            match frame {
                Frame::Leave(mark) => {
                    while undo.len() > mark {
                        if let Some((li, prev)) = undo.pop() {
                            current_val[li] = prev;
                        }
                    }
                }
                Frame::Enter(b) => {
                    let mark = undo.len();
                    dfs.push(Frame::Leave(mark));

                    for &pi in &block_phi_indices[b] {
                        let li = fn_phis[pi].var_live_idx;
                        let phi_id = fn_phis[pi].phi_id;
                        undo.push((li, current_val[li]));
                        current_val[li] = phi_id;
                    }

                    let blk = &blocks[b];
                    for k in (blk.inst_start + 1)..blk.inst_end {
                        let (at, op, len) = insts[k];
                        if op == OP_LOAD && len == 4 {
                            let res_id = words[at + 2];
                            let ptr = words[at + 3];
                            if let Some(&ci) = var_to_cand.get(&ptr) {
                                let li = cand_to_live[ci];
                                if li != usize::MAX && live_active[li] {
                                    let val = resolve(&replace, current_val[li]);
                                    debug_assert_ne!(val, 0, "live promoted load had undefined value");
                                    replace[res_id as usize] = val;
                                    drop_inst[k] = true;
                                    dropped_ids[res_id as usize] = true;
                                    any_changed = true;
                                }
                            }
                        } else if op == OP_STORE && len == 3 {
                            let ptr = words[at + 1];
                            let stored = words[at + 2];
                            if let Some(&ci) = var_to_cand.get(&ptr) {
                                let li = cand_to_live[ci];
                                if li != usize::MAX && live_active[li] {
                                    let val = resolve(&replace, stored);
                                    undo.push((li, current_val[li]));
                                    current_val[li] = val;
                                    drop_inst[k] = true;
                                    any_changed = true;
                                }
                            }
                        }
                    }

                    let b_lbl = blk.label;
                    for &s in &blk.succs {
                        for &pi in &block_phi_indices[s] {
                            let li = fn_phis[pi].var_live_idx;
                            let val = resolve(&replace, current_val[li]);
                            debug_assert_ne!(val, 0, "pruned phi incoming had undefined value");
                            fn_phis[pi].incomings.push((val, b_lbl));
                        }
                    }

                    for &child in dom_children[b].iter().rev() {
                        dfs.push(Frame::Enter(child));
                    }
                }
            }
        }

        // Collapse trivial newly inserted OpPhis to fixpoint before emitting.
        let mut phi_changed = true;
        while phi_changed {
            phi_changed = false;
            for phi in &mut fn_phis {
                if phi.dropped {
                    continue;
                }
                let mut unique: Option<u32> = None;
                let mut trivial = true;
                for &(val, _) in &phi.incomings {
                    let r = resolve(&replace, val);
                    if r == phi.phi_id {
                        continue;
                    }
                    match unique {
                        None => unique = Some(r),
                        Some(u) if u == r => {}
                        Some(_) => {
                            trivial = false;
                            break;
                        }
                    }
                }
                if trivial
                    && let Some(target) = unique
                    && target != 0
                {
                    replace[phi.phi_id as usize] = target;
                    phi.dropped = true;
                    phi_changed = true;
                }
            }
        }

        // Drop all promoted live Function OpVariable declarations.
        for (li, &ci) in live_cands.iter().enumerate() {
            if live_active[li] {
                drop_inst[cands[ci].var_k] = true;
                dropped_ids[cands[ci].var_id as usize] = true;
                any_changed = true;
            }
        }

        // Attach surviving OpPhis to each block's OpLabel instruction index.
        let mut phi_slots: Vec<Option<PendingPhi>> = fn_phis.into_iter().map(Some).collect();
        for (bi, pis) in block_phi_indices.into_iter().enumerate() {
            let mut kept_phis = Vec::new();
            for pi in pis {
                if let Some(phi) = phi_slots[pi].take()
                    && !phi.dropped
                {
                    kept_phis.push(phi);
                }
            }
            if !kept_phis.is_empty() {
                label_phis.insert(blocks[bi].label_k, kept_phis);
            }
        }
    }

    if !any_changed {
        return;
    }

    // Rebuild the module in one pass: drop promoted vars/loads/stores, rewrite value operands,
    // and emit surviving pruned OpPhis immediately after each block's OpLabel.
    let mut out = Vec::with_capacity(words.len());
    out.extend_from_slice(&words[..5]);
    out[3] = next_id;
    let mut out_owners = owners.as_ref().map(|o| Vec::with_capacity(o.len()));
    let mut inside_fn = false;

    for (k, &(at, op, len)) in insts.iter().enumerate() {
        if op == OP_FUNCTION {
            inside_fn = true;
        }
        let drop_meta = matches!(op, OP_NAME | OP_DECORATE | OP_DECORATE_ID)
            && len >= 2
            && (words[at + 1] as usize) < dropped_ids.len()
            && dropped_ids[words[at + 1] as usize];
        let is_end = op == OP_FUNCTION_END;
        if drop_inst[k] || drop_meta {
            if is_end {
                inside_fn = false;
            }
            continue;
        }

        let start_out = out.len();
        out.extend_from_slice(&words[at..at + len]);
        if inside_fn && op != OP_FUNCTION && !is_end {
            let a = &mut out[start_out + 1..start_out + len];
            visit_value_operands(op, a, |w| {
                let mapped = resolve(&replace, *w);
                if mapped != 0 {
                    *w = mapped;
                }
            });
        }
        if let (Some(dst), Some(src)) = (out_owners.as_mut(), owners.as_ref()) {
            dst.push(src[k]);
        }

        if op == OP_LABEL
            && let Some(phis) = label_phis.get(&k)
        {
            for phi in phis {
                let wc = 3 + phi.incomings.len() * 2;
                out.push(((wc as u32) << 16) | OP_PHI);
                out.push(phi.res_ty);
                out.push(phi.phi_id);
                for &(val, pred_lbl) in &phi.incomings {
                    out.push(resolve(&replace, val));
                    out.push(pred_lbl);
                }
                if let (Some(dst), Some(src)) = (out_owners.as_mut(), owners.as_ref()) {
                    dst.push(src[k]);
                }
            }
        }

        if is_end {
            inside_fn = false;
        }
    }

    *words = out;
    if let (Some(dst), Some(src)) = (owners, out_owners) {
        *dst = src;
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

    fn count_fn_vars(words: &[u32]) -> usize {
        instructions(words)
            .into_iter()
            .filter(|&(at, op, len)| op == OP_VARIABLE && len >= 4 && words[at + 3] == SC_FUNCTION)
            .count()
    }

    #[test]
    fn promotes_diamond_function_variable_to_pruned_phi_and_drops_stores_and_var() {
        let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
        b.enable_dominator_cse();
        let u32_ty = b.ty_u32();
        let bool_ty = b.ty_bool();
        let c0 = b.const_u32(0);
        let c1 = b.const_u32(1);
        let c2 = b.const_u32(2);
        let out_ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, u32_ty);
        let addr = b.const_u64(0x1000);
        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let ptr = b.emit_res(OP_CONVERT_U_TO_PTR, out_ptr_ty, &[addr]);
        let inp = b.load_aligned(u32_ty, ptr, 4);
        let cond = b.emit_res(OP_I_EQUAL, bool_ty, &[inp, c0]);

        let var = b.local_var_init(u32_ty, c0);
        let then_lbl = b.alloc_id();
        let else_lbl = b.alloc_id();
        let merge_lbl = b.alloc_id();
        b.selection_merge(merge_lbl);
        b.branch_cond(cond, then_lbl, else_lbl);

        b.label(then_lbl);
        b.store(var, c1);
        b.branch(merge_lbl);

        b.label(else_lbl);
        b.store(var, c2);
        b.branch(merge_lbl);

        b.label(merge_lbl);
        let loaded = b.load(u32_ty, var);
        b.store_aligned(ptr, loaded, 4);
        b.ret();

        let words = b.finish(entry);
        assert_eq!(count_fn_vars(&words), 0);
        assert_eq!(count_op(&words, OP_PHI), 1);
        assert_eq!(count_op(&words, OP_STORE), 1);
        assert_eq!(count_op(&words, OP_LOAD), 1);
    }

    #[test]
    fn drops_write_only_function_variable_and_stores_without_emitting_phi() {
        let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
        b.enable_dominator_cse();
        let u32_ty = b.ty_u32();
        let bool_ty = b.ty_bool();
        let c0 = b.const_u32(0);
        let c7 = b.const_u32(7);
        let out_ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, u32_ty);
        let addr = b.const_u64(0x1000);
        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let ptr = b.emit_res(OP_CONVERT_U_TO_PTR, out_ptr_ty, &[addr]);
        let inp = b.load_aligned(u32_ty, ptr, 4);
        let cond = b.emit_res(OP_I_EQUAL, bool_ty, &[inp, c0]);

        let dead_var = b.local_var_init(u32_ty, c0);
        let then_lbl = b.alloc_id();
        let merge_lbl = b.alloc_id();
        b.selection_merge(merge_lbl);
        b.branch_cond(cond, then_lbl, merge_lbl);

        b.label(then_lbl);
        let sum = b.emit_res(OP_I_ADD, u32_ty, &[inp, c7]);
        b.store(dead_var, sum);
        b.branch(merge_lbl);

        b.label(merge_lbl);
        b.ret();

        let words = b.finish(entry);
        assert_eq!(count_fn_vars(&words), 0);
        assert_eq!(count_op(&words, OP_PHI), 0);
        assert_eq!(count_op(&words, OP_STORE), 0);
        assert_eq!(count_op(&words, OP_I_ADD), 0);
    }

    #[test]
    fn promotes_loop_carried_function_variable_with_loop_header_phi() {
        let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
        b.enable_dominator_cse();
        let u32_ty = b.ty_u32();
        let bool_ty = b.ty_bool();
        let c0 = b.const_u32(0);
        let c1 = b.const_u32(1);
        let c4 = b.const_u32(4);
        let entry = b.alloc_id();
        b.enter_entry_block(entry);

        let counter = b.local_var_init(u32_ty, c0);
        let header = b.alloc_id();
        let body = b.alloc_id();
        let cont = b.alloc_id();
        let merge = b.alloc_id();
        b.branch(header);

        b.label(header);
        b.loop_merge(merge, cont);
        let cur = b.load(u32_ty, counter);
        let keep = b.emit_res(OP_U_LESS_THAN, bool_ty, &[cur, c4]);
        b.branch_cond(keep, body, merge);

        b.label(body);
        let next = b.emit_res(OP_I_ADD, u32_ty, &[cur, c1]);
        b.store(counter, next);
        b.branch(cont);

        b.label(cont);
        b.branch(header);

        b.label(merge);
        let final_val = b.load(u32_ty, counter);
        let out_ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, u32_ty);
        let addr = b.const_u64(0x2000);
        let ptr = b.emit_res(OP_CONVERT_U_TO_PTR, out_ptr_ty, &[addr]);
        b.store_aligned(ptr, final_val, 4);
        b.ret();

        let words = b.finish(entry);
        assert_eq!(count_fn_vars(&words), 0);
        assert_eq!(count_op(&words, OP_PHI), 1);
        assert_eq!(count_op(&words, OP_LOAD), 0);
        assert_eq!(count_op(&words, OP_STORE), 1);
    }

    #[test]
    fn skips_phi_insertion_where_variable_is_dead_after_merge() {
        let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
        b.enable_dominator_cse();
        let u32_ty = b.ty_u32();
        let bool_ty = b.ty_bool();
        let c0 = b.const_u32(0);
        let c1 = b.const_u32(1);
        let c2 = b.const_u32(2);
        let out_ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, u32_ty);
        let addr = b.const_u64(0x3000);
        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let ptr = b.emit_res(OP_CONVERT_U_TO_PTR, out_ptr_ty, &[addr]);
        let inp = b.load_aligned(u32_ty, ptr, 4);
        let cond = b.emit_res(OP_I_EQUAL, bool_ty, &[inp, c0]);

        let var = b.local_var_init(u32_ty, c0);
        let then_lbl = b.alloc_id();
        let merge_lbl = b.alloc_id();
        b.selection_merge(merge_lbl);
        b.branch_cond(cond, then_lbl, merge_lbl);

        b.label(then_lbl);
        b.store(var, c1);
        let v_then = b.load(u32_ty, var);
        b.store_aligned(ptr, v_then, 4);
        b.branch(merge_lbl);

        b.label(merge_lbl);
        // Overwritten before any read at merge_lbl -> var is dead-in at merge_lbl.
        b.store(var, c2);
        let v_merge = b.load(u32_ty, var);
        b.store_aligned(ptr, v_merge, 4);
        b.ret();

        let words = b.finish(entry);
        assert_eq!(count_fn_vars(&words), 0);
        assert_eq!(count_op(&words, OP_PHI), 0);
        assert_eq!(count_op(&words, OP_LOAD), 1);
    }

    #[test]
    fn keeps_address_taken_and_uninitialized_function_variables_untouched() {
        let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
        b.enable_dominator_cse();
        let u32_ty = b.ty_u32();
        let arr_ty = b.ty_array(u32_ty, 2);
        let ptr_u32 = b.ty_ptr(SC_FUNCTION, u32_ty);
        let c0 = b.const_u32(0);
        let entry = b.alloc_id();
        b.enter_entry_block(entry);

        // 1. Address-taken via OpAccessChain
        let arr_var = b.local_var(arr_ty);
        let elem_ptr = b.access_chain(ptr_u32, arr_var, &[c0]);
        b.store(elem_ptr, c0);
        let elem = b.load(u32_ty, elem_ptr);

        // 2. Uninitialized scalar loaded before any store
        let uninit = b.local_var(u32_ty);
        let uninit_val = b.load(u32_ty, uninit);

        let sum = b.emit_res(OP_I_ADD, u32_ty, &[elem, uninit_val]);
        let out_ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, u32_ty);
        let addr = b.const_u64(0x4000);
        let ptr = b.emit_res(OP_CONVERT_U_TO_PTR, out_ptr_ty, &[addr]);
        b.store_aligned(ptr, sum, 4);
        b.ret();

        let words = b.finish(entry);
        assert_eq!(count_fn_vars(&words), 2);
        assert_eq!(count_op(&words, OP_PHI), 0);
    }
}
