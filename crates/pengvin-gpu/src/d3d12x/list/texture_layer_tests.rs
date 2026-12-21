use super::{Footprint, TextureCopyLocation, create_allocator, create_list};
use crate::d3d12x::barriers::D3d12BarrierGroup;
use crate::d3d12x::{backend, fence, queue, texture_layers};
use crate::object::{HRESULT, Iid, S_OK, This, guid, slot};
use crate::resource::{self, HeapProperties, ResourceDesc};

const QUEUE: Iid = guid(0x0ec870a6, 0x5d7e, 0x4c22, [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed]);
const FENCE: Iid = guid(0x0a753dcf, 0xc4d8, 0x4b91, [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76]);
const RESOURCE: Iid = guid(0x696442be, 0xa72e, 0x4059, [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad]);
const WIDTH: u32 = 64;
const HEIGHT: u32 = 128;
const BYTES: usize = (WIDTH * HEIGHT * 4) as usize;
const COPY_DEST: u32 = 8;
const COPY_SOURCE: u32 = 7;

fn committed(kind: u32, desc: ResourceDesc) -> (This, u64) {
    let heap = HeapProperties { kind, cpu_pages: 0, pool: 0, creation_nodes: 1, visible_nodes: 1 };
    let mut out = std::ptr::null();
    let made = resource::create_committed(crate::device::device(), &heap, 0, &desc, 0, std::ptr::null(), &RESOURCE, &mut out);
    assert_eq!(made, S_OK);
    (out, resource::made(out).unwrap().address)
}

fn release(object: This) {
    slot::<extern "win64" fn(This) -> u32>(object, 0x10)(object);
}

/// One texture barrier in D3D12's layout.
#[repr(C)]
struct Moved {
    sync: [u32; 2],
    access: [u32; 2],
    layout: [u32; 2],
    resource: This,
    subresources: [u32; 6],
    flags: u32,
}

#[test]
#[ignore = "hardware: PengVIn's RADV (VK_DRIVER_FILES)"]
fn a_layer_covers_its_boxes_once_the_title_is_done_copying_into_the_texture() {
    backend::ready().unwrap();
    let dev = crate::device::device();
    let buffer = ResourceDesc {
        dimension: 1,
        alignment: 0,
        width: BYTES as u64,
        height: 1,
        depth_or_array_size: 1,
        mip_levels: 1,
        format: 0,
        sample_count: 1,
        sample_quality: 0,
        layout: 1,
        flags: 0,
    };
    let texture = ResourceDesc { dimension: 3, width: u64::from(WIDTH), height: HEIGHT, format: 29, layout: 0, flags: 1, ..buffer };
    let (from, from_at) = committed(2, buffer);
    let (to, to_at) = committed(3, buffer);
    let (screen, _) = committed(1, texture);
    // SAFETY: CPU-visible buffers of `BYTES`.
    unsafe {
        (from_at as *mut u8).write_bytes(0x11, BYTES);
        (to_at as *mut u8).write_bytes(0, BYTES);
    }
    let picture: Vec<u8> = (0..WIDTH * HEIGHT).flat_map(|i| [i as u8, (i >> 8) as u8, 0xEE, 0xFF]).collect();
    let boxes = [[3, 5, 40, 6], [8, 20, 64, 128]];
    assert!(texture_layers::set(1, WIDTH, HEIGHT, picture.clone(), boxes.to_vec()));

    let (mut allocator, mut list, mut q, mut f) = (std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null());
    assert_eq!(create_allocator(dev, 0, &super::ALLOCATOR_IIDS[0], &mut allocator), S_OK);
    assert_eq!(create_list(dev, 0, 0, allocator, std::ptr::null(), &super::LIST_IIDS[0], &mut list), S_OK);
    let footprint = Footprint { offset: 0, format: 29, width: WIDTH, height: HEIGHT, depth: 1, row_pitch: WIDTH * 4 };
    let placed = |resource| TextureCopyLocation { resource, ty: 1, footprint };
    let whole = || TextureCopyLocation { resource: screen, ty: 0, footprint: Footprint { offset: 0, ..footprint } };
    super::copy_texture_region(list, &whole(), 0, 0, 0, &placed(from), std::ptr::null());
    let moved = Moved {
        sync: [0x200, 0x200],
        access: [0x400, 0x800],
        layout: [COPY_DEST, COPY_SOURCE],
        resource: screen,
        subresources: [0xFFFF_FFFF, 0, 0, 0, 0, 0],
        flags: 0,
    };
    let group = D3d12BarrierGroup { ty: 1, count: 1, ptr: (&raw const moved).cast() };
    super::barrier_groups(list, 1, &group);
    super::copy_texture_region(list, &placed(to), 0, 0, 0, &whole(), std::ptr::null());
    assert_eq!(slot::<extern "win64" fn(This) -> HRESULT>(list, 9 * 8)(list), S_OK);

    assert_eq!(queue::create(dev, &[0u32; 4], &QUEUE, &mut q), S_OK);
    assert_eq!(fence::create(dev, 0, 0, &FENCE, &mut f), S_OK);
    slot::<extern "win64" fn(This, u32, *const This)>(q, 10 * 8)(q, 1, &list);
    let signal = if queue::is_newer(q) { 16 } else { 14 };
    assert_eq!(slot::<extern "win64" fn(This, This, u64) -> HRESULT>(q, signal * 8)(q, f, 1), S_OK);
    assert_eq!(slot::<extern "win64" fn(This, u64, *mut std::ffi::c_void) -> HRESULT>(f, 9 * 8)(f, 1, std::ptr::null_mut()), S_OK);

    assert_eq!(texture_layers::laid(1, WIDTH, HEIGHT), 1);
    texture_layers::clear_owner(1);
    // SAFETY: the fence says the copy into it is done.
    let seen = unsafe { std::slice::from_raw_parts(to_at as *const u8, BYTES) };
    for (i, (got, laid)) in seen.chunks(4).zip(picture.chunks(4)).enumerate() {
        let (x, y) = (i as u32 % WIDTH, i as u32 / WIDTH);
        let inside = boxes.iter().any(|b| (b[0]..b[2]).contains(&x) && (b[1]..b[3]).contains(&y));
        assert_eq!(got, if inside { laid } else { &[0x11; 4] }, "at ({x},{y})");
    }
    for object in [f, q, list, allocator, screen, to, from] {
        release(object);
    }
}
