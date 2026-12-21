use super::*;
use pengvin_formats::texture::{Desc, Swizzle};

const M7: u64 = 0x13ae_82af_e572_136a;

fn layout(swizzle: Swizzle, mips: u32) -> Arc<Layout> {
    layout_of(swizzle, mips, 8)
}

fn layout_of(swizzle: Swizzle, mips: u32, element_bytes: u32) -> Arc<Layout> {
    let desc = Desc {
        dimension: Dimension::Tex2d,
        width: 64,
        height: 64,
        depth: 1,
        mips,
        element_bytes,
        block: 4,
        samples: 1,
        swizzle,
    };
    Arc::new(Layout::new(&desc).expect("a 64x64 BC layout"))
}

/// A whole tiled image whose every level is solid zone-map green (zone 0, flat shading).
fn green_image(layout: &Layout) -> Vec<u8> {
    let mut image = vec![0u8; layout.size as usize];
    let block = bc1::encode_block(&[[0, 114, 0, 255]; 16]);
    for level in 0..layout.desc.mips {
        let m = &layout.mips[level as usize];
        let (bw, bh) = (m.width as usize, m.height as usize);
        let linear: Vec<u8> = block.iter().copied().cycle().take(bw * bh * bc1::BLOCK).collect();
        let pitch = bw * bc1::BLOCK;
        layout.tile(&mut image, level, 0, &linear, pitch, pitch * bh).expect("tiles");
    }
    image
}

fn texel(layout: &Layout, image: &[u8], level: u32) -> [u8; 4] {
    let m = &layout.mips[level as usize];
    let (bw, bh) = (m.width as usize, m.height as usize);
    let pitch = bw * bc1::BLOCK;
    let mut linear = vec![0u8; pitch * bh];
    layout.detile(image, level, 0, &mut linear, pitch, pitch * bh).expect("detiles");
    bc1::decode(&linear, bw, bh).expect("blocks")[0]
}

fn red_main() -> Colours {
    Colours { zones: [Some([200, 0, 0]), None, None], eye: None, eye_style: EyeStyle::Default, custom_gen: 0 }
}

#[test]
fn a_tiled_image_is_recoloured_per_level_and_only_the_named_levels() {
    for swizzle in [Swizzle::LINEAR, Swizzle::SW_64KB_R_X, Swizzle::SW_4KB_S_X, Swizzle::SW_64KB_D] {
        let layout = layout(swizzle, 3);
        let source = green_image(&layout);
        let mut out = source.clone();
        let mask = mask_of_name(M7).expect("M7");
        let written = recolour_tiled(mask, &red_main(), &layout, &source, &mut out, [1, 2], 1)
            .unwrap_or_else(|e| panic!("{swizzle:?}: {e:?}"));
        assert!(written > 0);
        assert_eq!(texel(&layout, &out, 0), texel(&layout, &source, 0), "{swizzle:?}: level 0");
        for level in [1, 2] {
            let got = texel(&layout, &out, level);
            assert!(got[0] >= 140 && got[1] < 8, "{swizzle:?} level {level}: {got:?}");
        }
    }
}

#[test]
fn wanted_colours_bump_their_generation_only_when_they_change() {
    let mut w = Wanted::default();
    assert!(!w.set(0x1234, red_main()), "not a mask");
    assert!(w.set(M7, red_main()));
    let (_, g) = w.get(M7);
    assert!(!w.set(M7, red_main()), "the same colours");
    assert_eq!(w.get(M7).1, g);
    assert!(w.set(M7, Colours::default()), "cleared");
    assert!(w.get(M7).1 > g);
    assert!(!w.set(0x535c_c4de_b6bb_ec59, Colours::default()), "never set, cleared: no change");
}

#[test]
fn only_mask_textures_of_their_own_shape_are_tracked() {
    let t = Tracker::with_wanted(|_| (Colours::default(), 0));
    let l = layout(Swizzle::LINEAR, 3);
    let cases = [
        ("not a mask", 0x99, 0, 71, Err(Refusal::NotAMask)),
        ("other format", M7, 0, 98, Err(Refusal::Format)),
        ("shift out of range", M7, 14, 71, Err(Refusal::Shifted)),
        ("shift overflow", M7, u32::MAX, 71, Err(Refusal::Shifted)),
        ("valid shifted", M7, 1, 71, Ok(())),
        ("its own", M7, 0, 71, Ok(())),
    ];
    for (i, (name, hash, shift, dxgi, want)) in cases.into_iter().enumerate() {
        assert_eq!(t.track(i as u64 + 1, hash, &l, shift, dxgi), want, "case {name}");
    }
    let mut wide = (*l).clone();
    wide.desc.element_bytes = 16;
    assert_eq!(t.track(9, M7, &Arc::new(wide), 0, 71), Err(Refusal::Shape));
    assert!(t.tracks(5) && t.tracks(6) && !t.tracks(1) && !t.tracks(3));
}

static COLOURED: Mutex<(Colours, u64)> = Mutex::new((Colours { zones: [None; 3], eye: None, eye_style: EyeStyle::Default, custom_gen: 0 }, 0));

fn coloured(_: u64) -> (Colours, u64) {
    *lock(&COLOURED)
}

#[test]
fn landings_are_cached_and_recoloured_and_a_change_is_due_once_per_rate_limit() {
    *lock(&COLOURED) = (red_main(), 1);
    let t = Tracker::with_wanted(coloured);
    let l = layout(Swizzle::LINEAR, 3);
    t.track(7, M7, &l, 0, 71).expect("tracked");
    let image = green_image(&l);
    assert!(t.build(7, 0).is_none(), "nothing landed yet");

    // The whole image lands in one read: given back recoloured, the original cached.
    let all: Vec<(u32, u32)> = (0..3).map(|l| (l, 0)).collect();
    let landed = t.landing(7, &image, 0, &all).expect("recoloured");
    assert!(texel(&l, &landed, 0)[0] >= 140);
    let restage = t.build(7, 0).expect("every level landed");
    assert_eq!(restage.generation, 1);
    assert_eq!(restage.bytes, landed);

    let now = Instant::now();
    assert_eq!(t.due(now), (vec![7], false), "shown colours (0) older than wanted (1)");
    t.applied(7, 1, now);
    assert_eq!(t.due(now), (vec![], false));
    *lock(&COLOURED) = (Colours::default(), 2);
    assert_eq!(t.due(now), (vec![], true), "changed again inside the rate limit");
    assert_eq!(t.due(now + RESTAGE_EVERY), (vec![7], false));
    let back = t.build(7, 0).expect("built");
    assert_ne!(back.bytes, landed, "cleared colours replace red with M7 defaults");
    assert!(texel(&l, &back.bytes, 0)[0] >= 120 && texel(&l, &back.bytes, 0)[1] >= 15, "M7 default Fox orange fur");
    t.forget(7);
    assert!(t.due(now + RESTAGE_EVERY).0.is_empty());
}

const LEAD_ONLY: u64 = 0xbee1_8885_7a5f_bf11;

#[test]
fn eye_colours_go_where_the_scope_says() {
    let [lucia, jason, lead_only] = EYES.map(|m| m.name_hash);
    let (green, pink) = (Some([0, 200, 0]), Some([220, 0, 120]));
    let colour = [green, pink];
    let cases = [
        (EyeScope::Global, None, [green, pink, None]),
        (EyeScope::Global, Some([1, 2, 3]), [green, pink, None]),
        (EyeScope::Lead, None, [None, None, None]),
        (EyeScope::Lead, Some([1, 2, 3]), [None, None, Some([1, 2, 3])]),
    ];
    for (scope, player, want) in cases {
        let e = EyeState { colour, scope, player };
        let got = e.targets();
        assert_eq!(got.map(|t| t.0), [lucia, jason, lead_only]);
        assert_eq!(got.map(|t| t.1), want, "{scope:?} {player:?}");
        for (name, drawn) in [(lucia, scope == EyeScope::Global), (lead_only, scope == EyeScope::Lead)] {
            assert_eq!(e.draws_into(name), drawn, "{scope:?} {name:#x}");
        }
    }
}

#[test]
fn eye_textures_are_tracked_only_as_bc7() {
    let t = Tracker::with_wanted(|_| (Colours::default(), 0));
    let bc7 = layout_of(Swizzle::LINEAR, 3, 16);
    let bc1 = layout(Swizzle::LINEAR, 3);
    assert_eq!(t.track(1, LEAD_ONLY, &bc7, 0, 72), Err(Refusal::Format), "a BC1 format");
    assert_eq!(t.track(2, LEAD_ONLY, &bc1, 0, 99), Err(Refusal::Shape), "8-byte blocks");
    assert_eq!(t.track(3, M7, &bc7, 0, 71), Err(Refusal::Shape), "a mask with 16-byte blocks");
    assert_eq!(t.track(4, LEAD_ONLY, &bc7, 0, 99), Ok(()));
    assert_eq!(t.track(5, LEAD_ONLY, &bc7, 0, 98), Ok(()), "BC7_UNORM");
}

#[test]
fn a_tiled_eye_is_recoloured_only_where_its_alpha_is() {
    for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S_X, Swizzle::SW_64KB_R_X] {
        let layout = layout_of(swizzle, 2, 16);
        let eye = target_of_name(LEAD_ONLY).expect("the lead-only eye");
        // Level 0: the left half iris (alpha 255, brown), the right half sclera (alpha 0).
        let mut source = vec![0u8; layout.size as usize];
        for level in 0..2 {
            let m = &layout.mips[level as usize];
            let (bw, bh) = (m.width as usize, m.height as usize);
            let iris = bc7::encode_block(&[[120, 80, 40, 255]; 16]);
            let white = bc7::encode_block(&[[230, 225, 220, 0]; 16]);
            let linear: Vec<u8> = (0..bw * bh).flat_map(|i| if i % bw < bw / 2 { iris } else { white }).collect();
            let pitch = bw * bc7::BLOCK;
            layout.tile(&mut source, level, 0, &linear, pitch, pitch * bh).expect("tiles");
        }
        let mut out = source.clone();
        let blue = Colours { zones: [None; 3], eye: Some([30, 60, 220]), eye_style: EyeStyle::Default, custom_gen: 0 };
        let written = recolour_tiled(eye, &blue, &layout, &source, &mut out, [0, 1], 1)
            .unwrap_or_else(|e| panic!("{swizzle:?}: {e:?}"));
        assert!(written > 0, "{swizzle:?}");
        for level in 0..2 {
            let m = &layout.mips[level as usize];
            let (bw, bh) = (m.width as usize, m.height as usize);
            let pitch = bw * bc7::BLOCK;
            let mut linear = vec![0u8; pitch * bh];
            layout.detile(&out, level, 0, &mut linear, pitch, pitch * bh).expect("detiles");
            let px = bc7::decode(&linear, bw, bh).expect("blocks");
            let w = bw * 4;
            let (left, right) = (px[w + 1], px[w + w - 2]);
            assert!(left[2] > left[0] && left[3] == 255, "{swizzle:?} {level}: iris {left:?}");
            let white = bc7::decode_block(&bc7::encode_block(&[[230, 225, 220, 0]; 16]))[0];
            assert_eq!(right, white, "{swizzle:?} {level}: sclera kept");
        }
    }
}

fn always_red(_: u64) -> (Colours, u64) {
    (red_main(), 1)
}

fn always_blue_eye(_: u64) -> (Colours, u64) {
    (Colours { zones: [None; 3], eye: Some([30, 60, 220]), eye_style: EyeStyle::Default, custom_gen: 0 }, 1)
}

#[test]
fn shifted_layout_accepts_valid_shift_and_refuses_invalid_or_corrupt_bounds() {
    let t = Tracker::with_wanted(|_| (Colours::default(), 0));
    let bc1 = layout(Swizzle::LINEAR, 3);
    let bc7 = layout_of(Swizzle::LINEAR, 3, 16);

    assert_eq!(t.track(1, M7, &bc1, 2, 71), Ok(()));
    assert_eq!(t.track(2, M7, &bc1, 13, 71), Ok(()), "shift 13 + 3 mips == MAX_MIPS (16)");
    assert_eq!(t.track(3, LEAD_ONLY, &bc7, 2, 99), Ok(()));

    assert_eq!(t.track(4, M7, &bc1, 14, 71), Err(Refusal::Shifted), "14 + 3 > MAX_MIPS");
    assert_eq!(t.track(5, M7, &bc1, u32::MAX, 71), Err(Refusal::Shifted), "u32 overflow");

    let mut truncated = (*bc1).clone();
    truncated.size -= 1;
    assert_eq!(t.track(6, M7, &Arc::new(truncated), 1, 71), Err(Refusal::Shape), "mip past size");

    let mut bad_offset = (*bc1).clone();
    bad_offset.mips[0].offset = bad_offset.size;
    assert_eq!(t.track(7, M7, &Arc::new(bad_offset), 1, 71), Err(Refusal::Shape), "offset at end");

    let mut zero_size = (*bc1).clone();
    zero_size.size = 0;
    assert_eq!(t.track(8, M7, &Arc::new(zero_size), 1, 71), Err(Refusal::Shape), "zero size");
}

#[test]
fn shifted_layout_landing_and_restage_recolour_mapped_levels() {
    let shift = 2u32;
    for swizzle in [Swizzle::LINEAR, Swizzle::SW_64KB_R_X, Swizzle::SW_4KB_S_X] {
        let l = layout(swizzle, 3);
        let t = Tracker::with_wanted(always_red);
        t.track(10, M7, &l, shift, 71).expect("valid shifted layout");
        let source = green_image(&l);

        // Logical levels 2..5 map to layout mips 0..3.
        let pieces: Vec<(u32, u32)> = (shift..shift + 3).map(|lvl| (lvl, 0)).collect();
        let landed = t.landing(10, &source, 0, &pieces).expect("recoloured shifted landing");
        for local in 0..3 {
            let got = texel(&l, &landed, local);
            assert!(got[0] >= 140 && got[1] < 8, "{swizzle:?} local {local}: {got:?}");
        }

        let restage = t.build(10, shift).expect("full shifted restage");
        assert_eq!(restage.shift, shift);
        assert_eq!(restage.bytes, landed);
        assert_eq!(restage.pieces(shift), Some(pieces));

        // Subset restage starting at first = shift + 1 recolours layout mips 1..3 only.
        let sub = t.build(10, shift + 1).expect("subset shifted restage");
        assert_eq!(sub.shift, shift);
        assert_eq!(sub.pieces(shift + 1), Some(vec![(shift + 1, 0), (shift + 2, 0)]));
        assert_eq!(texel(&l, &sub.bytes, 0), texel(&l, &source, 0), "{swizzle:?}: mip 0 untouched");
        for local in [1, 2] {
            let got = texel(&l, &sub.bytes, local);
            assert!(got[0] >= 140 && got[1] < 8, "{swizzle:?} subset local {local}: {got:?}");
        }
    }
}

#[test]
fn shifted_layout_partial_landings_track_and_build_per_mip() {
    let l = layout(Swizzle::LINEAR, 3);
    let shift = 2u32;
    let t = Tracker::with_wanted(always_red);
    t.track(20, M7, &l, shift, 71).expect("tracked");
    let source = green_image(&l);

    // Land only the smallest mip (logical level 4 -> layout mip 2).
    let (a2, b2) = mip_range(&l, 2).expect("mip 2 bounds");
    let part2 = t
        .landing(20, &source[a2 as usize..b2 as usize], a2, &[(shift + 2, 0)])
        .expect("recoloured logical level 4");
    assert_eq!(part2.len(), (b2 - a2) as usize);

    // Building from shift or shift+1 must refuse until those levels land; shift+2 succeeds.
    assert!(t.build(20, shift).is_none());
    assert!(t.build(20, shift + 1).is_none());
    let tail = t.build(20, shift + 2).expect("level 4 landed");
    assert_eq!(tail.pieces(shift + 2), Some(vec![(shift + 2, 0)]));
    assert!(texel(&l, &tail.bytes, 2)[0] >= 140);

    // Land remaining mips (logical levels 3 and 2 -> layout mips 1 and 0).
    let (a1, b1) = mip_range(&l, 1).expect("mip 1 bounds");
    let (a0, b0) = mip_range(&l, 0).expect("mip 0 bounds");
    t.landing(20, &source[a1 as usize..b1 as usize], a1, &[(shift + 1, 0)])
        .expect("recoloured logical level 3");
    t.landing(20, &source[a0 as usize..b0 as usize], a0, &[(shift, 0)])
        .expect("recoloured logical level 2");

    let full = t.build(20, shift).expect("all shifted levels landed");
    for local in 0..3 {
        let got = texel(&l, &full.bytes, local);
        assert!(got[0] >= 140 && got[1] < 8, "local {local}: {got:?}");
    }
}

#[test]
fn shifted_layout_refuses_out_of_range_levels_slices_and_byte_bounds() {
    let l = layout(Swizzle::LINEAR, 3);
    let shift = 2u32;
    let t = Tracker::with_wanted(always_red);
    t.track(30, M7, &l, shift, 71).expect("tracked");
    let source = green_image(&l);

    // Out-of-range logical levels (< shift, >= shift + mips, u32::MAX), non-zero slice, empty.
    assert!(t.landing(30, &source, 0, &[]).is_none(), "empty pieces");
    assert!(t.landing(30, &source, 0, &[(0, 0)]).is_none(), "below shift (0)");
    assert!(t.landing(30, &source, 0, &[(1, 0)]).is_none(), "below shift (1)");
    assert!(t.landing(30, &source, 0, &[(shift + 3, 0)]).is_none(), "past shifted mips");
    assert!(t.landing(30, &source, 0, &[(u32::MAX, 0)]).is_none(), "u32::MAX level");
    assert!(t.landing(30, &source, 0, &[(shift, 1)]).is_none(), "non-zero slice");

    // Truncated/wrong-offset read that does not cover the claimed mip's byte range.
    let (a0, b0) = mip_range(&l, 0).expect("mip 0 bounds");
    assert!(
        t.landing(30, &source[a0 as usize..(b0 - 1) as usize], a0, &[(shift, 0)]).is_none(),
        "read ends 1 byte short of mip 0"
    );
    assert!(
        t.landing(30, &source[(a0 + 1) as usize..b0 as usize], a0 + 1, &[(shift, 0)]).is_none(),
        "read starts 1 byte after mip 0"
    );
    assert!(
        t.landing(30, &source[..16], l.size, &[(shift, 0)]).is_none(),
        "offset past image size"
    );

    // None of the rejected landings should have marked any level as landed.
    assert!(t.build(30, shift).is_none());

    // Land valid shifted levels, then verify build() and Restage::pieces() refuse out-of-range first.
    let all: Vec<(u32, u32)> = (shift..shift + 3).map(|lvl| (lvl, 0)).collect();
    assert!(t.landing(30, &source, 0, &all).is_some());
    assert!(t.build(30, 0).is_none(), "first < shift (0)");
    assert!(t.build(30, 1).is_none(), "first < shift (1)");
    assert!(t.build(30, shift + 3).is_none(), "first >= shift + mips");
    assert!(t.build(30, u32::MAX).is_none(), "first == u32::MAX");

    let valid = t.build(30, shift).expect("valid restage");
    assert!(valid.pieces(0).is_none());
    assert!(valid.pieces(1).is_none());
    assert!(valid.pieces(shift + 3).is_none());
    assert!(valid.pieces(u32::MAX).is_none());
}

#[test]
fn shifted_eye_bc7_recolours_iris_only() {
    let shift = 2u32;
    let l = layout_of(Swizzle::SW_64KB_R_X, 2, 16);
    let t = Tracker::with_wanted(always_blue_eye);
    t.track(40, LEAD_ONLY, &l, shift, 99).expect("shifted BC7 eye tracked");

    let mut source = vec![0u8; l.size as usize];
    for local in 0..2 {
        let m = &l.mips[local as usize];
        let (bw, bh) = (m.width as usize, m.height as usize);
        let iris = bc7::encode_block(&[[120, 80, 40, 255]; 16]);
        let white = bc7::encode_block(&[[230, 225, 220, 0]; 16]);
        let linear: Vec<u8> =
            (0..bw * bh).flat_map(|i| if i % bw < bw / 2 { iris } else { white }).collect();
        let pitch = bw * bc7::BLOCK;
        l.tile(&mut source, local, 0, &linear, pitch, pitch * bh).expect("tiles");
    }

    let pieces = [(shift, 0), (shift + 1, 0)];
    let landed = t.landing(40, &source, 0, &pieces).expect("recoloured shifted eye");
    let restage = t.build(40, shift).expect("restage shifted eye");
    assert_eq!(restage.shift, shift);
    assert_eq!(restage.bytes, landed);
    assert_eq!(restage.pieces(shift), Some(pieces.to_vec()));

    let white = bc7::decode_block(&bc7::encode_block(&[[230, 225, 220, 0]; 16]))[0];
    for local in 0..2 {
        let m = &l.mips[local as usize];
        let (bw, bh) = (m.width as usize, m.height as usize);
        let pitch = bw * bc7::BLOCK;
        let mut linear = vec![0u8; pitch * bh];
        l.detile(&restage.bytes, local, 0, &mut linear, pitch, pitch * bh).expect("detiles");
        let px = bc7::decode(&linear, bw, bh).expect("blocks");
        let w = bw * 4;
        let (left, right) = (px[w + 1], px[w + w - 2]);
        assert!(left[2] > left[0] && left[3] == 255, "local {local}: iris {left:?}");
        assert_eq!(right, white, "local {local}: sclera kept");
    }
}
