//! Direct3D fixed-function enumerations shared by both Vulkan backends.
pub fn d3d_blend_to_vk(f: u32) -> u32 {
    match f {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 6,
        6 => 7,
        7 => 8,
        8 => 9,
        9 => 4,
        10 => 5,
        11 => 14,
        14 => 10,
        15 => 11,
        16 => 15,
        17 => 16,
        18 => 17,
        19 => 18,
        20 => 12,
        21 => 13,
        _ => 1,
    }
}

pub fn d3d_blend_op_to_vk(op: u32) -> u32 {
    match op {
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        _ => 0,
    }
}

pub fn d3d_compare_to_vk(c: u32) -> u32 {
    match c {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        6 => 5,
        7 => 6,
        8 => 7,
        _ => 1,
    }
}

pub fn d3d_stencil_op_to_vk(op: u32) -> u32 {
    match op {
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        6 => 5,
        7 => 6,
        8 => 7,
        _ => 0,
    }
}

pub fn vk_cull_mode(cull: u32) -> u32 {
    match cull {
        2 => 1,
        3 => 2,
        _ => 0,
    }
}

/// D3D12 `FrontCounterClockwise` as a Vulkan front face (CCW 0, CW 1).
pub fn vk_front_face(front_ccw: bool) -> u32 {
    if front_ccw { 0 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raster_face_conventions_match_on_both_hosts() {
        assert_eq!([1, 2, 3].map(vk_cull_mode), [0, 1, 2]);
        assert_eq!([false, true].map(vk_front_face), [1, 0]);
    }

    #[test]
    fn attachment_operations_retain_the_native_order() {
        let ops = [1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(ops.map(d3d_compare_to_vk), [0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(ops.map(d3d_stencil_op_to_vk), [0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!([1, 2, 3, 4, 5].map(d3d_blend_op_to_vk), [0, 1, 2, 3, 4]);
        assert_eq!([5, 6, 9, 10].map(d3d_blend_to_vk), [6, 7, 4, 5]);
        assert_eq!([16, 17, 18, 19].map(d3d_blend_to_vk), [15, 16, 17, 18]);
    }
}
