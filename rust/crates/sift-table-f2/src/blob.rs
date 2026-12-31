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

impl SiftTblBlobRefHdr {
    /// The reference with the blocks of the value, each run as its start and length, or the value itself.
    pub fn encode(&self, extents: &[(u32, u32)], inline: &[u8]) -> Vec<u8> {
        let mut to = Vec::with_capacity(size_of::<Self>() + extents.len() * 8 + inline.len());
        for word in [self.magic, self.raw_len, self.stored_len, self.crc32c] {
            to.extend(word.to_ne_bytes());
        }
        to.extend(self.flags.to_ne_bytes());
        to.extend(self.nextents.to_ne_bytes());
        to.extend(self.pad.to_ne_bytes());
        to.extend(self.generation.to_ne_bytes());
        extents.iter().for_each(|(start, len)| to.extend([start.to_ne_bytes(), len.to_ne_bytes()].as_flattened()));
        to.extend(inline);
        to
    }
}
