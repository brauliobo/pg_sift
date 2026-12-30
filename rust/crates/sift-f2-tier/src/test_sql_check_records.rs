//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

pub const F2T_SCOPEREF_HELD: u8 = 1 | 2 | 4;

pub const F2T_L0_DIR_HEAPREF: u16 = 1 << 0;

pub const F2T_L0_SLAB_HEAPREF: u16 = 1 << 3;

pub const F2T_DVG_KIND_MASK: u16 = 0x0F;

pub const F2T_DV_ARRAY16: u16 = 1;

#[derive(Debug)]
#[repr(C)]
pub struct CPackedSlotHead {
    pub off: u16,
    pub _len: u16,
}

#[derive(Debug)]
#[repr(C)]
pub struct CPackedPageHead {
    pub _magic: u32,
    pub _version: u16,
    pub _nslots: u16,
    pub _crc32c: u32,
    pub _used_end: u16,
    pub _reserved: u16,
    pub slots: [CPackedSlotHead; 32],
}

#[derive(Debug)]
#[repr(C)]
pub struct CDvGranEntry {
    pub granule_id: u32,
    pub kind: u16,
    pub ndead: u16,
    pub payload_off: u32,
    pub xmax_off: u32,
    pub xid_max: u64,
}

#[derive(Debug)]
#[repr(C)]
pub struct CTblBlobRefHead {
    pub _magic: u32,
    pub _raw_len: u32,
    pub _stored_len: u32,
    pub _crc32c: u32,
    pub _flags: u16,
    pub nextents: u16,
    pub _pad: u32,
    pub _gen: u64,
    pub ext0_start: u32,
}
