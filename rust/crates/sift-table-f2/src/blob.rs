use core::mem::{offset_of, size_of};

/// 32-byte wire header of `SiftTblBlobRef`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTblBlobRefHdr {
    pub magic: u32,
    pub raw_len: u32,
    pub stored_len: u32,
    pub crc32c: u32,
    pub flags: u16,
    pub nextents: u16,
    pub pad: u32,
    pub generation: u64,
}

const _: () = assert!(size_of::<SiftTblBlobRefHdr>() == 32);
const _: () = assert!(offset_of!(SiftTblBlobRefHdr, generation) == 24);
