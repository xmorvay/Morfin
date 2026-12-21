//! The console's buffer descriptors, shared with the Windows draw path.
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
