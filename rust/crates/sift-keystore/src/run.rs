use sift_abi::bytes::{read_u32_le, read_u64_le};
use sift_host::SiftError;

use crate::VRUN_MAGIC;

const VRUN_HEAD_SIZE: usize = 32;

/// 32-byte `VRunHead` preceding the serialized run dictionary inside a `VALRUN` stream.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VRunHead {
    pub magic: u32,
    pub version: u32,
    pub epoch: u64,
    pub base: u64,
    pub n: u32,
    pub pad: u32,
}

impl VRunHead {
    pub const WIRE_SIZE: usize = VRUN_HEAD_SIZE;

    pub fn new(epoch: u64, base: u64, n: u32) -> Self {
        Self { magic: VRUN_MAGIC, version: 1, epoch, base, n, pad: 0 }
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.epoch.to_le_bytes());
        out.extend_from_slice(&self.base.to_le_bytes());
        out.extend_from_slice(&self.n.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(SiftError::corrupt_other_data("scope key store VRunHead truncated"));
        }
        let magic = read_u32_le(bytes, 0);
        let version = read_u32_le(bytes, 4);
        let epoch = read_u64_le(bytes, 8);
        let base = read_u64_le(bytes, 16);
        let n = read_u32_le(bytes, 24);
        let pad = read_u32_le(bytes, 28);
        if magic != VRUN_MAGIC || version != 1 {
            return Err(SiftError::corrupt_other_data(format!(
                "invalid VRunHead magic=0x{magic:08x} version={version}"
            )));
        }
        Ok(Self { magic, version, epoch, base, n, pad })
    }
}
