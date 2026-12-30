//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

pub const F2T_ROW_PACK_MAGIC: u32 = 0x5250_4B32;

pub const F2T_ROW_PACK_VER_1: u16 = 1;

pub const F2T_ROW_PACK_ROWS: u16 = 64;

pub const F2T_RPACK_CODEC_RAW: u16 = 0;

pub const F2T_RPACK_CODEC_LZ4: u16 = 1;

pub const F2T_TBL_BLOB_MAGIC: u32 = 0x424C_4F42;

pub const F2T_BLOB_FLAG_LZ4: u16 = 1;

pub const F2T_CENC_INT_CONST: u16 = 4;

pub const F2T_CENC_STR_INLINE: u16 = 6;

pub const F2T_TID_HASH_MAGIC: u32 = 0x4844_4954;

pub const F2T_TID_HASH_VER_V2: u16 = 2;

pub const F2T_PREAGG_VERSION: u16 = 5;

pub const F2T_L0_COMPACT_HDR: u32 = 16;

#[derive(Debug)]
#[repr(C)]
pub struct CL0BatchHdrHead {
    pub nrows: u16,
    pub flags: u16,
    pub bytes: u32,
}

#[derive(Debug)]
#[repr(C)]
pub struct CL0SlabPageHead {
    pub _words: [u64; 5],
}
