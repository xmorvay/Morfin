use std::hash::{DefaultHasher, Hash, Hasher};

use super::*;
use crate::spirv::{HashedPixelReads, MeshStream};

fn mesh() -> (Vec<u8>, ShaderOptions) {
    let code = words_to_bytes(&[
        0xBEFC_03FF,
        0x0000_1003,
        0xBF90_0009, // m0, GS_ALLOC_REQ
        0xF800_08CF,
        0x0302_0100, // position
        0xF800_0141,
        0x0000_0004, // primitive
        0xF800_020F,
        0x0302_0100, // param0
        0xF800_021F,
        0x0302_0100, // param1
        0xF800_03FF,
        0x0302_0100, // param31
        S_ENDPGM,
    ]);
    let opts = ShaderOptions {
        target: Target {
            gfx: HostGfx::Gfx10_1,
            mesh_via_compute: true,
            ..Target::default()
        },
        stage: ShaderStage::Mesh,
        wave64: true,
        workgroup_size: [64, 1, 1],
        mesh_max_vertices: 64,
        mesh_max_primitives: 64,
        ngg_es_verts: 64,
        ..ShaderOptions::default()
    };
    (code, opts)
}

#[test]
fn compact_groups_keep_position_primitive_and_every_consumed_location() {
    let (code, mut opts) = mesh();
    for (reads, bytes) in [
        (None, 4352),
        (Some([0; 4]), 1280),
        (Some([1, 0, 0, 1 << 31]), 3328),
        (Some([2; 4]), 2304),
    ] {
        opts.pixel_reads = HashedPixelReads(reads);
        assert_eq!(
            MeshStream::new(&code, &opts).unwrap().group_bytes(),
            bytes,
            "{reads:?}"
        );
    }
    let key = |opts: &ShaderOptions| {
        let mut h = DefaultHasher::new();
        opts.hash(&mut h);
        h.finish()
    };
    let compact = key(&opts);
    opts.target.rdna1_compact_streams = false;
    assert_ne!(compact, key(&opts));
    assert_eq!(MeshStream::new(&code, &opts).unwrap().group_bytes(), 4352);
    opts.target.gfx = HostGfx::Gfx10_3;
    let other = key(&opts);
    opts.target.rdna1_compact_streams = true;
    assert_eq!(other, key(&opts));
    assert_eq!(MeshStream::new(&code, &opts).unwrap().group_bytes(), 4352);
}

#[test]
fn mesh_writer_and_reader_agree_when_only_a_remapped_input_is_live() {
    let (code, mut opts) = mesh();
    for (name, control, splits, prims, location) in [
        ("split", 1, vec![(1, 1)], 0, 2),
        ("high half", 1 | crate::native::PS_INPUT_FP16, vec![], 0, 3),
        ("primitive", 1, vec![], 1, 2),
    ] {
        opts.ps_input_cntl = vec![0, control];
        opts.ps_input_splits = splits;
        opts.ps_in_control = prims << 9;
        opts.vs_out_config = prims << 8;
        opts.pixel_reads = HashedPixelReads(Some([0, 0, 1 << location, 0]));
        let layout = MeshStream::new(&code, &opts).unwrap();
        let writer = translate_gfx10_to_spirv(&code, &opts).unwrap();
        let reader = layout.vertex(&opts);
        assert_spirv_valid(&writer.as_bytes());
        assert_spirv_valid(&words_to_bytes(&reader));
        assert_eq!(layout.group_bytes(), 2304, "{name}");
        let stores = spirv_ops(&writer.words)
            .filter(|(op, a)| *op == OP_STORE && a[2..] == [MEM_ACCESS_ALIGNED, 16])
            .count();
        let loads = spirv_ops(&reader)
            .filter(|(op, a)| *op == OP_LOAD && a[3..] == [MEM_ACCESS_ALIGNED, 16])
            .count();
        assert_eq!((stores, loads), (2, 2), "{name}");
        let outputs: Vec<_> = spirv_ops(&reader)
            .filter(|(op, a)| *op == OP_DECORATE && a[1] == DEC_LOCATION)
            .map(|(_, a)| a[2])
            .collect();
        assert_eq!(outputs, [location], "{name}");
    }
}
