//! Pure-Rust C-ABI value structs for BM25 segment headers and references (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDocSBRef {
    pub sb: u32,
    pub ndocs: u32,
    pub off: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAttrRef {
    pub off: u64,
    pub len: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAttrColHdr {
    pub base: i64,
    pub unk: u64,
    pub reserved: u32,
    pub width: u8,
    pub flags: u8,
    pub pad: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAttrDirEntry {
    pub rf: CSiftAttrRef,
    pub zone: CSiftAttrColHdr,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftFieldDlRef {
    pub off: u64,
    pub len: u32,
    pub dlcode: u8,
    pub pad: [u8; 3],
}

pub use sift_host::engine_abi_types::SiftLive2HeaderDataC as CSiftLive2HeaderData;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLive2RegionRef {
    pub after: u32,
    pub end: u64,
}
