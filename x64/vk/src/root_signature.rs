pub const VERSION_1_0: u32 = 1;
pub const VERSION_1_1: u32 = 2;
pub const VERSION_1_2: u32 = 3;

pub const PARAM_DESCRIPTOR_TABLE: u32 = 0;
pub const PARAM_32BIT_CONSTANTS: u32 = 1;
pub const PARAM_CBV: u32 = 2;
pub const PARAM_SRV: u32 = 3;
pub const PARAM_UAV: u32 = 4;

pub const RANGE_SRV: u32 = 0;
pub const RANGE_UAV: u32 = 1;
pub const RANGE_CBV: u32 = 2;
pub const RANGE_SAMPLER: u32 = 3;

/// Default v1.1 flags implied by v1.0 descriptor ranges (`DESCRIPTORS_VOLATILE | DATA_VOLATILE`).
pub const V10_DEFAULT_RANGE_FLAGS: u32 = 0x1 | 0x2;
/// Default v1.1 flags implied by v1.0 root descriptors (`DATA_VOLATILE`).
pub const V10_DEFAULT_DESCRIPTOR_FLAGS: u32 = 0x2;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DescriptorRange1 {
    pub range_type: u32,
    pub num_descriptors: u32,
    pub base_shader_register: u32,
    pub register_space: u32,
    pub flags: u32,
    pub offset_in_descriptors_from_table_start: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootConstants {
    pub shader_register: u32,
    pub register_space: u32,
    pub num_32bit_values: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootDescriptor1 {
    pub shader_register: u32,
    pub register_space: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StaticSamplerDesc1 {
    pub filter: u32,
    pub address_u: u32,
    pub address_v: u32,
    pub address_w: u32,
    pub mip_lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison_func: u32,
    pub border_color: u32,
    pub min_lod: f32,
    pub max_lod: f32,
    pub shader_register: u32,
    pub register_space: u32,
    pub shader_visibility: u32,
    pub flags: u32,
}

pub const fn version_supported(version: u32) -> bool {
    matches!(version, VERSION_1_0 | VERSION_1_1 | VERSION_1_2)
}

#[derive(Clone)]
pub enum ParsedParam {
    Table(Vec<DescriptorRange1>),
    Constants(RootConstants),
    Descriptor { kind: u32, desc: RootDescriptor1 },
}

#[derive(Clone)]
pub struct ParsedParameter {
    pub visibility: u32,
    pub body: ParsedParam,
}

#[derive(Clone)]
pub struct ParsedRootSignature {
    pub version: u32,
    pub parameters: Vec<ParsedParameter>,
    pub samplers: Vec<StaticSamplerDesc1>,
    pub flags: u32,
}

fn read_u32(data: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    data.get(at..end)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn extract_rts0_strict(data: &[u8]) -> Option<&[u8]> {
    if data.len() < 32 || !data.starts_with(b"DXBC") {
        return None;
    }
    if read_u32(data, 20)? != 1 {
        return None;
    }
    let total = read_u32(data, 24)? as usize;
    if total < 32 || total > data.len() {
        return None;
    }
    let data = &data[..total];
    let chunks = read_u32(data, 28)? as usize;
    if chunks > 256 || 32usize.checked_add(chunks.checked_mul(4)?)? > total {
        return None;
    }
    for i in 0..chunks {
        let off = read_u32(data, 32 + 4 * i)? as usize;
        let tag = data.get(off..off + 4)?;
        let size = read_u32(data, off + 4)? as usize;
        let end = off.checked_add(8)?.checked_add(size)?;
        let body = data.get(off + 8..end)?;
        if tag == b"RTS0" {
            return Some(body);
        }
    }
    None
}

pub fn parse_dxbc_rts0(blob: &[u8]) -> Option<ParsedRootSignature> {
    let r = extract_rts0_strict(blob)?;
    if r.len() < 24 {
        return None;
    }
    let version = read_u32(r, 0)?;
    if !version_supported(version) {
        return None;
    }
    let param_count = read_u32(r, 4)? as usize;
    let param_off = read_u32(r, 8)? as usize;
    let sampler_count = read_u32(r, 12)? as usize;
    let sampler_off = read_u32(r, 16)? as usize;
    let flags = read_u32(r, 20)?;

    if param_count > 0 && param_off.checked_add(param_count.checked_mul(12)?)? > r.len() {
        return None;
    }
    let mut parameters = Vec::with_capacity(param_count);
    for i in 0..param_count {
        let base = param_off + 12 * i;
        let kind = read_u32(r, base)?;
        let visibility = read_u32(r, base + 4)?;
        let data_off = read_u32(r, base + 8)? as usize;
        let body = match kind {
            PARAM_DESCRIPTOR_TABLE => {
                let range_count = read_u32(r, data_off)? as usize;
                let range_off = read_u32(r, data_off + 4)? as usize;
                let stride = if version == VERSION_1_0 { 20 } else { 24 };
                if range_count > 0
                    && range_off.checked_add(range_count.checked_mul(stride)?)? > r.len()
                {
                    return None;
                }
                let mut ranges = Vec::with_capacity(range_count);
                for j in 0..range_count {
                    let at = range_off + stride * j;
                    let range_type = read_u32(r, at)?;
                    if range_type > RANGE_SAMPLER {
                        return None;
                    }
                    let num_descriptors = read_u32(r, at + 4)?;
                    let base_shader_register = read_u32(r, at + 8)?;
                    let register_space = read_u32(r, at + 12)?;
                    let (range_flags, offset_in_descriptors_from_table_start) =
                        if version == VERSION_1_0 {
                            (V10_DEFAULT_RANGE_FLAGS, read_u32(r, at + 16)?)
                        } else {
                            (read_u32(r, at + 16)?, read_u32(r, at + 20)?)
                        };
                    ranges.push(DescriptorRange1 {
                        range_type,
                        num_descriptors,
                        base_shader_register,
                        register_space,
                        flags: range_flags,
                        offset_in_descriptors_from_table_start,
                    });
                }
                ParsedParam::Table(ranges)
            }
            PARAM_32BIT_CONSTANTS => ParsedParam::Constants(RootConstants {
                shader_register: read_u32(r, data_off)?,
                register_space: read_u32(r, data_off + 4)?,
                num_32bit_values: read_u32(r, data_off + 8)?,
            }),
            PARAM_CBV | PARAM_SRV | PARAM_UAV => {
                let shader_register = read_u32(r, data_off)?;
                let register_space = read_u32(r, data_off + 4)?;
                let desc_flags = if version == VERSION_1_0 {
                    V10_DEFAULT_DESCRIPTOR_FLAGS
                } else {
                    read_u32(r, data_off + 8)?
                };
                ParsedParam::Descriptor {
                    kind,
                    desc: RootDescriptor1 {
                        shader_register,
                        register_space,
                        flags: desc_flags,
                    },
                }
            }
            _ => return None,
        };
        parameters.push(ParsedParameter { visibility, body });
    }

    let sampler_stride = if version == VERSION_1_2 { 56 } else { 52 };
    if sampler_count > 0
        && sampler_off.checked_add(sampler_count.checked_mul(sampler_stride)?)? > r.len()
    {
        return None;
    }
    let mut samplers = Vec::with_capacity(sampler_count);
    for i in 0..sampler_count {
        let at = sampler_off + sampler_stride * i;
        samplers.push(StaticSamplerDesc1 {
            filter: read_u32(r, at)?,
            address_u: read_u32(r, at + 4)?,
            address_v: read_u32(r, at + 8)?,
            address_w: read_u32(r, at + 12)?,
            mip_lod_bias: f32::from_bits(read_u32(r, at + 16)?),
            max_anisotropy: read_u32(r, at + 20)?,
            comparison_func: read_u32(r, at + 24)?,
            border_color: read_u32(r, at + 28)?,
            min_lod: f32::from_bits(read_u32(r, at + 32)?),
            max_lod: f32::from_bits(read_u32(r, at + 36)?),
            shader_register: read_u32(r, at + 40)?,
            register_space: read_u32(r, at + 44)?,
            shader_visibility: read_u32(r, at + 48)?,
            flags: if version == VERSION_1_2 {
                read_u32(r, at + 52)?
            } else {
                0
            },
        });
    }

    Some(ParsedRootSignature {
        version,
        parameters,
        samplers,
        flags,
    })
}
