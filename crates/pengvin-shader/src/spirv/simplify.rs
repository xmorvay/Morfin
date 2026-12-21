use super::dead_code::{PURE, instructions};
use super::ops::*;
use std::ops::Range;

fn inputs(op: u32, n: usize) -> Option<Range<usize>> {
    Some(match op {
        OP_COMPOSITE_EXTRACT | OP_LOAD => 2..3,
        OP_COMPOSITE_INSERT | OP_VECTOR_SHUFFLE => 2..4,
        OP_EXT_INST => 4..n,
        OP_STORE => 0..2,
        OP_BRANCH_CONDITIONAL | OP_SWITCH | OP_RETURN_VALUE => 0..1,
        OP_FUNCTION_CALL => 3..n,
        OP_VARIABLE => 3..n,
        OP_FUNCTION | OP_FUNCTION_END | OP_LABEL | OP_SELECTION_MERGE | OP_LOOP_MERGE
        | OP_BRANCH => 0..0,
        OP_PHI | OP_COPY_OBJECT => 2..n,
        _ if PURE.contains(&op) => 2..n,
        _ => return None,
    })
}

pub(super) fn simplify_module(
    words: &mut Vec<u32>,
    mut owners: Option<&mut Vec<super::op_tally::Key>>,
) {
    for _ in 0..8 {
        if !simplify_once(words, owners.as_deref_mut()) {
            break;
        }
    }
}

fn simplify_once(words: &mut Vec<u32>, owners: Option<&mut Vec<super::op_tally::Key>>) -> bool {
    let insts = instructions(words);
    let mut replace = vec![0u32; words[3] as usize];
    let mut branches = Vec::new();
    let mut found = false;
    for (k, &(at, op, len)) in insts.iter().enumerate() {
        let a = &words[at + 1..at + len];
        match op {
            OP_PHI => {
                let mut values = a[2..].iter().step_by(2).copied().filter(|&v| v != a[1]);
                if let Some(v) = values.next()
                    && values.all(|other| v == other)
                {
                    replace[a[1] as usize] = v;
                    found = true;
                }
            }
            OP_COPY_OBJECT => {
                replace[a[1] as usize] = a[2];
                found = true;
            }
            OP_SELECTION_MERGE => {
                if let Some(&(next, OP_BRANCH_CONDITIONAL, n)) = insts.get(k + 1)
                    && n >= 4
                    && words[next + 2] == a[0]
                    && words[next + 3] == a[0]
                {
                    branches.push(k);
                }
            }
            _ => {}
        }
    }
    if !found && branches.is_empty() {
        return false;
    }
    let mut inside = false;
    for &(at, op, len) in &insts {
        let a = &words[at + 1..at + len];
        match op {
            OP_FUNCTION => inside = true,
            OP_FUNCTION_END => inside = false,
            OP_DECORATE | OP_DECORATE_ID => replace[a[0] as usize] = 0,
            _ if inside && inputs(op, a.len()).is_none() => {
                for &word in a {
                    if let Some(slot) = replace.get_mut(word as usize) {
                        *slot = 0;
                    }
                }
            }
            _ => {}
        }
    }
    let mut path = Vec::new();
    for id in 1..replace.len() {
        if replace[id] == 0 {
            continue;
        }
        let mut at = id;
        let target = loop {
            match replace[at] {
                0 => break at as u32,
                u32::MAX => break 0,
                next => {
                    path.push(at);
                    replace[at] = u32::MAX;
                    at = next as usize;
                }
            }
        };
        for i in path.drain(..) {
            replace[i] = target;
        }
    }
    if branches.is_empty() && replace.iter().all(|&v| v == 0) {
        return false;
    }
    let mut branches = branches.into_iter().peekable();
    let mut write = 5;
    let mut kept = 0;
    let mut owners = owners;
    for (k, &(at, op, len)) in insts.iter().enumerate() {
        if (matches!(op, OP_PHI | OP_COPY_OBJECT) && replace[words[at + 2] as usize] != 0)
            || (op == OP_NAME && replace[words[at + 1] as usize] != 0)
            || branches.peek() == Some(&k)
        {
            continue;
        }
        if branches.next_if(|&merge| merge + 1 == k).is_some() {
            let target = words[at + 2];
            words[write] = (2 << 16) | OP_BRANCH;
            words[write + 1] = target;
            write += 2;
        } else {
            if let Some(range) = inputs(op, len - 1) {
                for word in &mut words[at + 1..at + len][range] {
                    let id = replace[*word as usize];
                    if id != 0 {
                        *word = id;
                    }
                }
            }
            words.copy_within(at..at + len, write);
            write += len;
        }
        if let Some(keys) = owners.as_deref_mut() {
            keys[kept] = keys[k];
        }
        kept += 1;
    }
    words.truncate(write);
    if let Some(keys) = owners {
        keys.truncate(kept);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count_op(words: &[u32], op: u32) -> usize {
        instructions(words)
            .into_iter()
            .filter(|&(_, o, _)| o == op)
            .count()
    }

    #[test]
    fn simplifies_trivial_phi_copy_and_identical_selection_merge() {
        // Minimal valid-header SPIR-V module with:
        // - OpConstantTrue (id 4)
        // - OpConstant (id 5) = 42
        // - OpSelectionMerge %merge None; OpBranchConditional %4 %merge %merge
        // - %merge: OpPhi %u32 %phi (%5 %entry) -> %5
        // - OpSelect %u32 %sel %4 %phi %phi -> %5
        // - OpCopyObject %u32 %copy %sel -> %5
        let mut words = vec![
            0x07230203,
            0x00010000,
            0,
            16,
            0,
            // OpTypeVoid %1
            (2 << 16) | 19,
            1,
            // OpTypeFunction %2 %1
            (3 << 16) | 33,
            2,
            1,
            // OpTypeBool %3
            (2 << 16) | 20,
            3,
            // OpConstantTrue %3 %4
            (3 << 16) | OP_CONSTANT_TRUE,
            3,
            4,
            // OpTypeInt %6 32 0
            (4 << 16) | 21,
            6,
            32,
            0,
            // OpConstant %6 %5 42
            (4 << 16) | 43,
            6,
            5,
            42,
            // OpFunction %1 %7 0 %2
            (5 << 16) | OP_FUNCTION,
            1,
            7,
            0,
            2,
            // OpLabel %8 (entry)
            (2 << 16) | 248,
            8,
            // OpSelectionMerge %9 0
            (3 << 16) | OP_SELECTION_MERGE,
            9,
            0,
            // OpBranchConditional %4 %9 %9
            (4 << 16) | OP_BRANCH_CONDITIONAL,
            4,
            9,
            9,
            // OpLabel %9 (merge)
            (2 << 16) | 248,
            9,
            // OpPhi %6 %10 %5 %8
            (5 << 16) | OP_PHI,
            6,
            10,
            5,
            8,
            // OpCopyObject %6 %12 %10
            (4 << 16) | OP_COPY_OBJECT,
            6,
            12,
            10,
            // OpReturn
            (1 << 16) | 253,
            // OpFunctionEnd
            (1 << 16) | OP_FUNCTION_END,
        ];

        simplify_module(&mut words, None);

        assert_eq!(count_op(&words, OP_SELECTION_MERGE), 0);
        assert_eq!(count_op(&words, OP_BRANCH_CONDITIONAL), 0);
        assert_eq!(count_op(&words, OP_BRANCH), 1);
        assert_eq!(count_op(&words, OP_PHI), 0);
        assert_eq!(count_op(&words, OP_COPY_OBJECT), 0);
    }
}
