//! the console's buffer descriptors, shared with the Windows draw path.
pub(crate) fn encode_cbv_vsharp(va: u64, size_in_bytes: u32) -> [u32; 4] {
    let q0 = va.wrapping_add(0x0010_0000_0000_0000);
    let q1 = u64::from(size_in_bytes.div_ceil(16)).wrapping_add(0x0002_403C_0000_0000);
    [q0 as u32, (q0 >> 32) as u32, q1 as u32, (q1 >> 32) as u32]
}

pub(crate) fn encode_raw_buffer_vsharp(va: u64, bytes: u32) -> [u32; 4] {
    [
        va as u32,
        (va >> 32) as u32 & 0xFFFF,
        bytes,
        0xFAC | (20 << 12) | (1 << 24) | (3 << 28),
    ]
}

pub(crate) fn encode_structured_buffer_vsharp(va: u64, num_records: u32, stride: u32) -> [u32; 4] {
    [
        va as u32,
        ((va >> 32) as u32 & 0xFFFF) | ((stride & 0x3FFF) << 16),
        num_records,
        0xFAC | (20 << 12) | (1 << 24) | (1 << 28),
    ]
}

pub fn encode_vertex_buffer_vsharp(va: u64, size_in_bytes: u32, stride: u32) -> [u32; 4] {
    let num_records = if va == 0 {
        0
    } else if stride == 0 {
        size_in_bytes
    } else {
        size_in_bytes.div_ceil(stride)
    };
    let oob_select = if stride == 0 { 3u32 << 28 } else { 1u32 << 28 };
    [
        va as u32,
        ((va >> 32) as u32 & 0xFFFF) | ((stride & 0x3FFF) << 16),
        num_records,
        0xFAC | (22 << 12) | (1 << 24) | oob_select,
    ]
}

pub fn encode_typed_buffer_vsharp(
    va: u64,
    num_records: u32,
    stride: u32,
    dxgi_format: u32,
    mapping: u32,
) -> [u32; 4] {
    let (gfx_fmt, selects) = dxgi_to_gfx10_buf_format(dxgi_format);
    let dst_sel = apply_component_mapping(selects, mapping);
    [
        va as u32,
        ((va >> 32) as u32 & 0xFFFF) | ((stride & 0x3FFF) << 16),
        num_records,
        dst_sel | (gfx_fmt << 12) | (1 << 24) | (1 << 28),
    ]
}

fn apply_component_mapping(base: [u32; 4], mapping: u32) -> u32 {
    let mut out = 0u32;
    for i in 0..4 {
        let sel = match (mapping >> (3 * i)) & 7 {
            0 => base[0],
            1 => base[1],
            2 => base[2],
            3 => base[3],
            4 => 0,
            5 => 1,
            _ => base[i],
        };
        out |= (sel & 7) << (3 * i);
    }
    out
}

/// DXGI format to the GFX10 buffer format (`V#` word 3 bits 12-18) and default channel selects
/// (4..7 = X..W, 0 = zero, 1 = one).
fn dxgi_to_gfx10_buf_format(dxgi: u32) -> (u32, [u32; 4]) {
    const XYZW: [u32; 4] = [4, 5, 6, 7];
    const XYZ1: [u32; 4] = [4, 5, 6, 1];
    const XY01: [u32; 4] = [4, 5, 0, 1];
    const X001: [u32; 4] = [4, 0, 0, 1];
    match dxgi {
        1 | 2 => (77, XYZW),
        3 => (75, XYZW),
        4 => (76, XYZW),
        5 | 6 => (74, XYZ1),
        7 => (72, XYZ1),
        8 => (73, XYZ1),
        9 | 10 => (71, XYZW),
        11 => (65, XYZW),
        12 => (69, XYZW),
        13 => (66, XYZW),
        14 => (70, XYZW),
        15 | 16 => (64, XY01),
        17 => (62, XY01),
        18 => (63, XY01),
        23 | 24 => (50, XYZW),
        25 => (54, XYZW),
        26 => (36, XYZ1),
        27..=29 => (56, XYZW),
        30 => (60, XYZW),
        31 => (57, XYZW),
        32 => (61, XYZW),
        33 | 34 => (29, XY01),
        35 => (23, XY01),
        36 => (27, XY01),
        37 => (24, XY01),
        38 => (28, XY01),
        39 | 41 => (22, X001),
        42 => (20, X001),
        43 => (21, X001),
        48 | 49 => (14, XY01),
        50 => (18, XY01),
        51 => (15, XY01),
        52 => (19, XY01),
        53 | 54 => (13, X001),
        56 => (7, X001),
        57 => (11, X001),
        58 => (8, X001),
        59 => (12, X001),
        60 | 61 => (1, X001),
        62 => (5, X001),
        63 => (2, X001),
        64 => (6, X001),
        87 | 88 | 90 | 91 => (56, [6, 5, 4, 7]),
        _ => (20, X001),
    }
}
