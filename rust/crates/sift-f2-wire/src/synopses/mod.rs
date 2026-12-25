//! Block 0 inline planner synopsis wire codecs (`PCSY`, `CPSY`, `SPSY`).

pub mod cpsy;
pub mod pcsy;
pub mod spsy;

pub use cpsy::*;
pub use pcsy::*;
pub use spsy::*;

use crate::page::crc32c;
use sift_host::SiftError;

pub(crate) fn check_synopsis_crc(
    tag: &str,
    tail: &[u8],
    crc_from: usize,
    stored: u32,
) -> Result<(), SiftError> {
    let computed = crc32c(&tail[crc_from..]);
    if stored != computed {
        return Err(SiftError::CorruptIndex {
            msg: format!("{tag} CRC32C mismatch"),
            detail: format!("stored=0x{stored:08x} computed=0x{computed:08x}"),
        });
    }
    Ok(())
}

pub(crate) fn check_synopsis_len(
    tag: &str,
    actual: usize,
    expected: usize,
) -> Result<(), SiftError> {
    if actual != expected {
        return Err(SiftError::CorruptIndex {
            msg: format!("{tag} byte length mismatch"),
            detail: format!("got {actual}, expected {expected}"),
        });
    }
    Ok(())
}

pub(crate) trait LinkedSynopsis: Sized {
    const TAG: &'static str;
    const CAP_BIT: u64;
    const BIT_NUM: u32;
    fn decode_raw_tail(tail: &[u8]) -> Result<Self, SiftError>;
    fn link_anchor(&self) -> (u64, u32, u32);
}

pub(crate) fn decode_linked<T: LinkedSynopsis>(
    tail: &[u8],
    compat_flags: u64,
    expected: (u64, u32, u32),
) -> Result<T, SiftError> {
    if (compat_flags & T::CAP_BIT) == 0 {
        return Err(SiftError::corrupt_index(format!(
            "{} capability bit {} is not set on metapage",
            T::TAG,
            T::BIT_NUM
        )));
    }
    let syn = T::decode_raw_tail(tail)?;
    if syn.link_anchor() != expected {
        return Err(SiftError::corrupt_index(format!(
            "{} derived link anchor does not match metapage",
            T::TAG
        )));
    }
    Ok(syn)
}
