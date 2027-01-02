//! Format 2.1 Wide Column-Stream Parts (`SFWP` v1..v3, `SFWS`, `SFWI`) and
//! `SEC_DYN_JSONB` (`0x0113`) dynamic JSONB shredding integration matching
//! `src/col/f2/part/{wide.h,wide_int.h,wide.c,wide_write.c,dyn_part.c}`.

mod read;

pub(crate) use read::WidePart;

use sift_host::SiftError;

pub const SIFT_WIDE_META_MAGIC: u32 = 0x5346_5750; // "SFWP"
pub const SIFT_WIDE_STREAM_MAGIC: u32 = 0x5346_5753; // "SFWS"
pub const SIFT_WIDE_IDX_MAGIC: u32 = 0x5346_5749; // "SFWI"
pub const SIFT_WIDE_FORMAT_VER_1: u16 = 1;
pub const SIFT_WIDE_FORMAT_VER: u16 = 3;
pub(crate) const SIFT_WIDE_BLOCK_SIZE: u32 = 65_536;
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
}

sift_f2_wire::impl_seq_wire_codec!(SiftWideMeta, SiftWideMeta::WIRE_SIZE, {
    magic,
    version,
    flags,
    nstreams,
    ngranules,
    block_size,
    granule_bytes_target,
    n_adaptive_marks,
    crc32c,
    idx_phys_off,
    idx_phys_len,
    phys_bytes,
    granules_sec_off,
    granules_sec_len,
    stream_bytes,
});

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
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode SiftWideStreamLoc, SiftWideStreamLoc::WIRE_SIZE, {
    phys_off,
    phys_len,
});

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
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode SiftWideStreamHdr, SiftWideStreamHdr::WIRE_SIZE, {
    magic,
    version,
    pad,
    stream_id,
    block_size,
    nblocks,
    crc32c,
    raw_bytes,
    disk_bytes,
});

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
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode SiftWideBlockDesc, SiftWideBlockDesc::WIRE_SIZE, {
    file_off,
    comp_len,
    raw_len,
    crc32c,
    alg,
    flags,
});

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
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode SiftWideNonGranSeg, SiftWideNonGranSeg::WIRE_SIZE, {
    virt_off,
    len,
    hdr_raw_off,
});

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
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode SiftWideGranIdx, SiftWideGranIdx::WIRE_SIZE, {
    virt_off,
    hdr_raw_off,
    data_len,
    hdr_len,
    chunk_base,
    nchunks_stored,
});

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
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode SiftWideChunkLoc, SiftWideChunkLoc::WIRE_SIZE, {
    virt_off,
    len,
    raw_off,
    stream_id,
    pad,
    pad2,
});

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
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode SiftWideAdaptiveMark, SiftWideAdaptiveMark::WIRE_SIZE, {
    row_start,
    cum_bytes,
    first_granule,
    ngranules,
});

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
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode WideIdxHdr, WideIdxHdr::WIRE_SIZE, {
    magic,
    version,
    pad,
    ngranules,
    nstreams,
    n_nongran,
    n_chunks,
    n_marks,
    crc32c,
});

pub(crate) trait WideWireItem: Sized {
    const SIZE: usize;
    fn decode_item(src: &[u8]) -> Result<Self, SiftError>;
}

macro_rules! impl_wide_item {
    ($($ty:ty),+ $(,)?) => {
        $(impl WideWireItem for $ty {
            const SIZE: usize = Self::WIRE_SIZE;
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
    SiftWideBlockDesc,
);

pub(crate) fn decode_wide_items<T: WideWireItem>(
    blob: &[u8],
    pos: &mut usize,
    count: usize,
) -> Result<Vec<T>, SiftError> {
    let start = *pos;
    *pos += count * T::SIZE;
    blob[start..*pos].chunks_exact(T::SIZE).map(T::decode_item).collect()
}

pub const SIFT_WIDE_MIN_COLS: u16 = 32;
