use super::Signature;
use crate::native::{PS_INPUT_ATTR1_VALID, PS_INPUT_FLAT, PS_INPUT_FP16, PsInput, Usage, VsOutput};

// native pixel attributes are compacted independently of mesh exports. the
// signature rows survive that compaction, even for packed pairs of half rows.
pub(super) fn controls(
    outputs: &[VsOutput],
    inputs: &[PsInput],
    src: &[Signature<'_>],
    dst: &[Signature<'_>],
) -> Option<Vec<u32>> {
    if inputs.is_empty() || inputs.len() > 31 {
        return None;
    }
    let mut words = vec![None; inputs.len()];
    let mut moved = false;
    let mut used = 0u32;
    for input in inputs {
        let mut candidates = outputs.iter().filter(|o| o.row == input.row);
        let out = candidates.next()?;
        if candidates.next().is_some()
            || out.usage != Usage::Generic
            || input.usage != Usage::Generic
            || out.param >= 32
            || out.fp16 != input.fp16
            || out.pack2 != input.pack2
            || used & (1 << out.param) != 0
            || input.mask == 0
        {
            return None;
        }
        used |= 1 << out.param;
        let mask = matching_row(src, dst, input.row)?;
        if input.pack2 {
            if !input.fp16 {
                return None;
            }
            if input.row2 != input.row {
                if input.row.checked_add(1)? != input.row2
                    || outputs.iter().any(|o| o.row == input.row2)
                {
                    return None;
                }
                matching_row(src, dst, input.row2)?;
            }
        } else if input.mask & !mask != 0 {
            return None;
        }
        let mut word = u32::from(out.param);
        if input.flat {
            word |= PS_INPUT_FLAT;
        }
        if input.fp16 {
            word |= PS_INPUT_FP16;
        }
        if input.pack2 {
            word |= PS_INPUT_ATTR1_VALID;
        }
        let slot = words.get_mut(usize::from(input.attr))?;
        if slot.replace(word).is_some() {
            return None;
        }
        moved |= input.attr != out.param;
    }
    // packed rows also need distinct low and high interpolation locations
    // when the parameter numbers happen to match.
    if !moved && !inputs.iter().any(|i| i.fp16 && !i.flat) {
        return None;
    }
    words.into_iter().collect()
}

// multiple semantics can share a register. never move one without verifying
// the other lanes, and leave layouts requiring a swizzle to the default path.
fn matching_row(src: &[Signature<'_>], dst: &[Signature<'_>], row: u8) -> Option<u8> {
    let mut mask = 0;
    for read in dst.iter().filter(|s| s.row == row) {
        let mut writers = src
            .iter()
            .filter(|s| s.name.eq_ignore_ascii_case(read.name) && s.index == read.index);
        let writer = writers.next()?;
        if writers.next().is_some()
            || writer.row != row
            || writer.mask != read.mask
            || writer.component_type != read.component_type
            || read.mask == 0
            || mask & read.mask != 0
        {
            return None;
        }
        mask |= read.mask;
    }
    (mask != 0).then_some(mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(row: u8) -> Signature<'static> {
        Signature {
            name: b"TEXCOORD",
            index: row.into(),
            row,
            component_type: 3,
            mask: 15,
        }
    }
    fn output(row: u8, param: u8, packed: bool) -> VsOutput {
        VsOutput {
            row,
            param,
            usage: Usage::Generic,
            fp16: packed,
            pack2: packed,
        }
    }
    fn input(row: u8, attr: u8) -> PsInput {
        PsInput {
            row,
            attr,
            usage: Usage::Generic,
            mask: 15,
            flat: false,
            fp16: false,
            pack2: false,
            row2: row,
        }
    }

    #[test]
    fn sparse_mesh_exports_preserve_flat_and_half_interpolation() {
        let signature = [row(1), row(2), row(3), row(4), row(5), row(6)];
        let outputs = [
            output(1, 0, false),
            output(2, 1, false),
            output(3, 2, false),
            output(4, 3, true),
            output(6, 4, true),
        ];
        let inputs = [
            PsInput {
                flat: true,
                ..input(2, 0)
            },
            PsInput {
                fp16: true,
                pack2: true,
                row2: 5,
                mask: 3,
                ..input(4, 1)
            },
            PsInput {
                fp16: true,
                pack2: true,
                mask: 3,
                ..input(6, 2)
            },
        ];
        let half = PS_INPUT_FP16 | PS_INPUT_ATTR1_VALID;
        assert_eq!(
            controls(&outputs, &inputs, &signature, &signature),
            Some(vec![1 | PS_INPUT_FLAT, 3 | half, 4 | half])
        );
        assert_eq!(
            controls(&outputs, &inputs, &signature[..4], &signature),
            None
        );
        let mut invalid = inputs;
        invalid[1].row2 = 6;
        assert_eq!(controls(&outputs, &invalid, &signature, &signature), None);
    }

    #[test]
    fn identity_half_pair_still_needs_two_locations() {
        let s = [row(1)];
        let i = PsInput {
            fp16: true,
            pack2: true,
            mask: 3,
            ..input(1, 0)
        };
        assert_eq!(
            controls(&[output(1, 0, true)], &[i], &s, &s),
            Some(vec![PS_INPUT_FP16 | PS_INPUT_ATTR1_VALID])
        );
    }

    #[test]
    fn shared_register_requires_all_lanes_and_unambiguous_bindings() {
        let s = [
            Signature { mask: 3, ..row(1) },
            Signature {
                mask: 12,
                index: 2,
                ..row(1)
            },
        ];
        let out = output(1, 2, false);
        let i = input(1, 0);
        assert_eq!(controls(&[out], &[i], &s, &s), Some(vec![2]));
        assert_eq!(controls(&[out], &[i], &s[..1], &s), None);
        assert_eq!(controls(&[out, out], &[i], &s, &s), None);
        assert_eq!(controls(&[output(1, 0, false)], &[i], &s, &s), None);
        assert_eq!(controls(&[output(1, 32, false)], &[i], &s, &s), None);
        assert_eq!(controls(&[out], &[input(1, 1)], &s, &s), None);
    }
}
