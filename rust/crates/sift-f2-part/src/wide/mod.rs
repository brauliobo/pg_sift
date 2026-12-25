//! Format 2.1 Wide Column-Stream Parts (`SFWP` v1..v3, `SFWS`, `SFWI`) and
//! `SEC_DYN_JSONB` (`0x0113`) dynamic JSONB shredding integration matching
//! `src/col/f2/part/{wide.h,wide_int.h,wide.c,wide_write.c,dyn_part.c}`.

mod read;
mod write;

pub use read::WidePart;
pub use write::{WideWriteOpts, wide_should_write, write_wide_part};

use sift_f2_wire::tags::SiftSectionTag;
use sift_host::{RelHandle, SiftError};
use sift_shred::{DynBuilder, DynConfig, DynPart, JsonbContainer, JsonbOwned};

use crate::container::{Part, SecInput};
use crate::{PartHost, corrupt, invalid, le};

pub const SIFT_WIDE_META_MAGIC: u32 = 0x5346_5750; // "SFWP"
pub const SIFT_WIDE_STREAM_MAGIC: u32 = 0x5346_5753; // "SFWS"
pub const SIFT_WIDE_IDX_MAGIC: u32 = 0x5346_5749; // "SFWI"
pub const SIFT_WIDE_FORMAT_VER_1: u16 = 1;
pub const SIFT_WIDE_FORMAT_VER_V2: u16 = 2;
pub const SIFT_WIDE_FORMAT_VER: u16 = 3;
pub const SIFT_WIDE_MIN_COLS: u16 = 32;
pub const SIFT_WIDE_BLOCK_SIZE: u32 = 65_536;
pub const SIFT_WIDE_DEFAULT_GRANULE_BYTES: u32 = 10 << 20;
pub const SIFT_WIDE_STREAM_HDR: u32 = u32::MAX;

/// 80-byte inline `SEC_WIDE_STREAMS` metadata header (`SiftWideMeta`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftWideMeta {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nstreams: u32,
    pub ngranules: u32,
    pub block_size: u32,
    pub granule_bytes_target: u32,
    pub n_adaptive_marks: u32,
    pub crc32c: u32,
    pub idx_phys_off: u64,
    pub idx_phys_len: u64,
    pub phys_bytes: u64,
    pub granules_sec_off: u64,
    pub granules_sec_len: u64,
    pub stream_bytes: u64,
}

const _: () = assert!(core::mem::size_of::<SiftWideMeta>() == 80);

impl SiftWideMeta {
    pub const WIRE_SIZE: usize = 80;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftWideMeta truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            flags: le::u16_at(b, 6),
            nstreams: le::u32_at(b, 8),
            ngranules: le::u32_at(b, 12),
            block_size: le::u32_at(b, 16),
            granule_bytes_target: le::u32_at(b, 20),
            n_adaptive_marks: le::u32_at(b, 24),
            crc32c: le::u32_at(b, 28),
            idx_phys_off: le::u64_at(b, 32),
            idx_phys_len: le::u64_at(b, 40),
            phys_bytes: le::u64_at(b, 48),
            granules_sec_off: le::u64_at(b, 56),
            granules_sec_len: le::u64_at(b, 64),
            stream_bytes: le::u64_at(b, 72),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.len() < Self::WIRE_SIZE {
            return Err(invalid("SiftWideMeta output buffer too short"));
        }
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.flags);
        le::put_u32_at(dst, 8, self.nstreams);
        le::put_u32_at(dst, 12, self.ngranules);
        le::put_u32_at(dst, 16, self.block_size);
        le::put_u32_at(dst, 20, self.granule_bytes_target);
        le::put_u32_at(dst, 24, self.n_adaptive_marks);
        le::put_u32_at(dst, 28, self.crc32c);
        le::put_u64_at(dst, 32, self.idx_phys_off);
        le::put_u64_at(dst, 40, self.idx_phys_len);
        le::put_u64_at(dst, 48, self.phys_bytes);
        le::put_u64_at(dst, 56, self.granules_sec_off);
        le::put_u64_at(dst, 64, self.granules_sec_len);
        le::put_u64_at(dst, 72, self.stream_bytes);
        Ok(())
    }
}

/// 16-byte physical stream location (`SiftWideStreamLoc`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftWideStreamLoc {
    pub phys_off: u64,
    pub phys_len: u64,
}

const _: () = assert!(core::mem::size_of::<SiftWideStreamLoc>() == 16);

impl SiftWideStreamLoc {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftWideStreamLoc truncated"));
        }
        Ok(Self {
            phys_off: le::u64_at(b, 0),
            phys_len: le::u64_at(b, 8),
        })
    }

    pub fn encode(self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.phys_off);
        le::put_u64_at(dst, 8, self.phys_len);
    }
}

/// 40-byte per-column stream header (`SFWS`, `SiftWideStreamHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftWideStreamHdr {
    pub magic: u32,
    pub version: u16,
    pub pad: u16,
    pub stream_id: u32,
    pub block_size: u32,
    pub nblocks: u32,
    pub crc32c: u32,
    pub raw_bytes: u64,
    pub disk_bytes: u64,
}

const _: () = assert!(core::mem::size_of::<SiftWideStreamHdr>() == 40);

impl SiftWideStreamHdr {
    pub const WIRE_SIZE: usize = 40;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftWideStreamHdr truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            pad: le::u16_at(b, 6),
            stream_id: le::u32_at(b, 8),
            block_size: le::u32_at(b, 12),
            nblocks: le::u32_at(b, 16),
            crc32c: le::u32_at(b, 20),
            raw_bytes: le::u64_at(b, 24),
            disk_bytes: le::u64_at(b, 32),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.pad);
        le::put_u32_at(dst, 8, self.stream_id);
        le::put_u32_at(dst, 12, self.block_size);
        le::put_u32_at(dst, 16, self.nblocks);
        le::put_u32_at(dst, 20, self.crc32c);
        le::put_u64_at(dst, 24, self.raw_bytes);
        le::put_u64_at(dst, 32, self.disk_bytes);
    }
}

/// 24-byte 64 KiB block descriptor inside a wide stream (`SiftWideBlockDesc`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftWideBlockDesc {
    pub file_off: u64,
    pub comp_len: u32,
    pub raw_len: u32,
    pub crc32c: u32,
    pub alg: u16,
    pub flags: u16,
}

const _: () = assert!(core::mem::size_of::<SiftWideBlockDesc>() == 24);

impl SiftWideBlockDesc {
    pub const WIRE_SIZE: usize = 24;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftWideBlockDesc truncated"));
        }
        Ok(Self {
            file_off: le::u64_at(b, 0),
            comp_len: le::u32_at(b, 8),
            raw_len: le::u32_at(b, 12),
            crc32c: le::u32_at(b, 16),
            alg: le::u16_at(b, 20),
            flags: le::u16_at(b, 22),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.file_off);
        le::put_u32_at(dst, 8, self.comp_len);
        le::put_u32_at(dst, 12, self.raw_len);
        le::put_u32_at(dst, 16, self.crc32c);
        le::put_u16_at(dst, 20, self.alg);
        le::put_u16_at(dst, 22, self.flags);
    }
}

/// 24-byte non-granule segment stored in `hdr_stream` (`SiftWideNonGranSeg`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftWideNonGranSeg {
    pub virt_off: u64,
    pub len: u64,
    pub hdr_raw_off: u64,
}

const _: () = assert!(core::mem::size_of::<SiftWideNonGranSeg>() == 24);

impl SiftWideNonGranSeg {
    pub const WIRE_SIZE: usize = 24;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        Ok(Self {
            virt_off: le::u64_at(b, 0),
            len: le::u64_at(b, 8),
            hdr_raw_off: le::u64_at(b, 16),
        })
    }

    pub fn encode(self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.virt_off);
        le::put_u64_at(dst, 8, self.len);
        le::put_u64_at(dst, 16, self.hdr_raw_off);
    }
}

/// 32-byte granule mapping entry (`SiftWideGranIdx`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftWideGranIdx {
    pub virt_off: u64,
    pub hdr_raw_off: u64,
    pub data_len: u32,
    pub hdr_len: u32,
    pub chunk_base: u32,
    pub nchunks_stored: u32,
}

const _: () = assert!(core::mem::size_of::<SiftWideGranIdx>() == 32);

impl SiftWideGranIdx {
    pub const WIRE_SIZE: usize = 32;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        Ok(Self {
            virt_off: le::u64_at(b, 0),
            hdr_raw_off: le::u64_at(b, 8),
            data_len: le::u32_at(b, 16),
            hdr_len: le::u32_at(b, 20),
            chunk_base: le::u32_at(b, 24),
            nchunks_stored: le::u32_at(b, 28),
        })
    }

    pub fn encode(self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.virt_off);
        le::put_u64_at(dst, 8, self.hdr_raw_off);
        le::put_u32_at(dst, 16, self.data_len);
        le::put_u32_at(dst, 20, self.hdr_len);
        le::put_u32_at(dst, 24, self.chunk_base);
        le::put_u32_at(dst, 28, self.nchunks_stored);
    }
}

/// 24-byte chunk location mapping granule offset to column stream (`SiftWideChunkLoc`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftWideChunkLoc {
    pub virt_off: u32,
    pub len: u32,
    pub raw_off: u64,
    pub stream_id: u16,
    pub pad: u16,
    pub pad2: u32,
}

const _: () = assert!(core::mem::size_of::<SiftWideChunkLoc>() == 24);

impl SiftWideChunkLoc {
    pub const WIRE_SIZE: usize = 24;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        Ok(Self {
            virt_off: le::u32_at(b, 0),
            len: le::u32_at(b, 4),
            raw_off: le::u64_at(b, 8),
            stream_id: le::u16_at(b, 16),
            pad: le::u16_at(b, 18),
            pad2: le::u32_at(b, 20),
        })
    }

    pub fn encode(self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.virt_off);
        le::put_u32_at(dst, 4, self.len);
        le::put_u64_at(dst, 8, self.raw_off);
        le::put_u16_at(dst, 16, self.stream_id);
        le::put_u16_at(dst, 18, self.pad);
        le::put_u32_at(dst, 20, self.pad2);
    }
}

/// 24-byte adaptive byte-sized granule mark (`SiftWideAdaptiveMark`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftWideAdaptiveMark {
    pub row_start: u64,
    pub cum_bytes: u64,
    pub first_granule: u32,
    pub ngranules: u32,
}

const _: () = assert!(core::mem::size_of::<SiftWideAdaptiveMark>() == 24);

impl SiftWideAdaptiveMark {
    pub const WIRE_SIZE: usize = 24;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        Ok(Self {
            row_start: le::u64_at(b, 0),
            cum_bytes: le::u64_at(b, 8),
            first_granule: le::u32_at(b, 16),
            ngranules: le::u32_at(b, 20),
        })
    }

    pub fn encode(self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.row_start);
        le::put_u64_at(dst, 8, self.cum_bytes);
        le::put_u32_at(dst, 16, self.first_granule);
        le::put_u32_at(dst, 20, self.ngranules);
    }
}

/// 32-byte wide footer index header (`SFWI`, `WideIdxHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WideIdxHdr {
    pub magic: u32,
    pub version: u16,
    pub pad: u16,
    pub ngranules: u32,
    pub nstreams: u32,
    pub n_nongran: u32,
    pub n_chunks: u32,
    pub n_marks: u32,
    pub crc32c: u32,
}

const _: () = assert!(core::mem::size_of::<WideIdxHdr>() == 32);

impl WideIdxHdr {
    pub const WIRE_SIZE: usize = 32;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("WideIdxHdr truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            pad: le::u16_at(b, 6),
            ngranules: le::u32_at(b, 8),
            nstreams: le::u32_at(b, 12),
            n_nongran: le::u32_at(b, 16),
            n_chunks: le::u32_at(b, 20),
            n_marks: le::u32_at(b, 24),
            crc32c: le::u32_at(b, 28),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.pad);
        le::put_u32_at(dst, 8, self.ngranules);
        le::put_u32_at(dst, 12, self.nstreams);
        le::put_u32_at(dst, 16, self.n_nongran);
        le::put_u32_at(dst, 20, self.n_chunks);
        le::put_u32_at(dst, 24, self.n_marks);
        le::put_u32_at(dst, 28, self.crc32c);
    }
}

/// Builds a `SEC_DYN_JSONB` (`0x0113`) section payload from raw JSONB documents
/// using `sift-shred::DynBuilder` (`dyn_part.c`).
pub fn build_dyn_jsonb_section(
    cfg: DynConfig,
    docs: &[Option<&JsonbOwned>],
    zones_only: bool,
) -> Result<Option<SecInput>, SiftError> {
    if docs.is_empty() {
        return Ok(None);
    }
    let mut b = DynBuilder::new(cfg);
    let mut non_empty = 0usize;
    for doc in docs {
        if let Some(jb) = doc {
            let bytes = jb.to_container_bytes()?;
            let container = JsonbContainer::parse(&bytes)?;
            b.add_jsonb(Some(&container))?;
            non_empty += 1;
        } else {
            b.begin_row();
            b.end_row();
        }
    }
    if non_empty == 0 {
        return Ok(None);
    }
    let dp = b.finish();
    let wire = if zones_only {
        dp.serialize_zones()
    } else {
        dp.serialize()
    };
    if wire.is_empty() {
        return Ok(None);
    }
    Ok(Some(SecInput::new(SiftSectionTag::SecDynJsonb, wire)))
}

/// Reads and deserializes `SEC_DYN_JSONB` (`0x0113`) from an opened [`Part`].
pub fn open_dyn_jsonb_section<H: PartHost>(
    host: &H,
    rel: RelHandle,
    part: &Part,
) -> Result<Option<DynPart>, SiftError> {
    let Some(bytes) = part.read_section(host, rel, SiftSectionTag::SecDynJsonb as u16)? else {
        return Ok(None);
    };
    let dp = DynPart::deserialize(&bytes)?;
    Ok(Some(dp))
}

pub(crate) trait WideWireItem: Sized {
    const SIZE: usize;
    fn encode_item(&self, dst: &mut [u8]);
    fn decode_item(src: &[u8]) -> Result<Self, SiftError>;
}

macro_rules! impl_wide_item {
    ($($ty:ty),+ $(,)?) => {
        $(impl WideWireItem for $ty {
            const SIZE: usize = Self::WIRE_SIZE;
            fn encode_item(&self, dst: &mut [u8]) {
                self.encode(dst);
            }
            fn decode_item(src: &[u8]) -> Result<Self, SiftError> {
                Self::decode(src)
            }
        })+
    };
}

impl_wide_item!(
    SiftWideStreamLoc,
    SiftWideNonGranSeg,
    SiftWideGranIdx,
    SiftWideChunkLoc,
    SiftWideAdaptiveMark,
);

pub(crate) fn encode_wide_items<T: WideWireItem>(dst: &mut [u8], pos: &mut usize, items: &[T]) {
    for item in items {
        item.encode_item(&mut dst[*pos..*pos + T::SIZE]);
        *pos += T::SIZE;
    }
}

pub(crate) fn decode_wide_items<T: WideWireItem>(
    blob: &[u8],
    pos: &mut usize,
    count: usize,
) -> Result<Vec<T>, SiftError> {
    let start = *pos;
    *pos += count * T::SIZE;
    blob[start..*pos]
        .chunks_exact(T::SIZE)
        .map(T::decode_item)
        .collect()
}
