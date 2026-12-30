use std::collections::HashMap;

use sift_abi::bytes::u32_at;
use sift_f2_part::Codecs;
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

/// Reads LZ4 blocks, and knows what each ZSTD frame of a fixture holds by its checksum and length.
#[derive(Debug, Default)]
pub struct Recorded(HashMap<(u32, usize), Vec<u8>>);

impl Recorded {
    pub fn new(mut file: &[u8]) -> Option<Self> {
        let mut frames = HashMap::new();
        while let Some(head) = file.split_off(..12) {
            let raw = file.split_off(..u32_at(head, 8) as usize)?;
            frames.insert((u32_at(head, 0), u32_at(head, 4) as usize), raw.to_vec());
        }
        file.is_empty().then_some(Self(frames))
    }
}

/// The length a token starts: 15 goes on with bytes until one is not 255.
fn lz4_length(src: &mut &[u8], nibble: u8) -> Option<usize> {
    let mut len = usize::from(nibble);
    let mut more = nibble == 15;
    while more {
        let byte = *src.split_off_first()?;
        len += usize::from(byte);
        more = byte == 255;
    }
    Some(len)
}

fn lz4_block(mut src: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let token = *src.split_off_first()?;
        let literals = lz4_length(&mut src, token >> 4)?;
        out.extend_from_slice(src.split_off(..literals)?);
        if src.is_empty() {
            return Some(out);
        }
        let back = usize::from(u16::from_le_bytes(*src.split_off(..2)?.as_array()?));
        let len = lz4_length(&mut src, token & 15)? + 4;
        let from = out.len().checked_sub(back).filter(|_| back > 0)?;
        for at in from..from + len {
            out.push(out[at]);
        }
    }
}

fn unsupported() -> SiftError {
    SiftError::unsupported("the fixtures are not compressed again", "Give the stored bytes.")
}

impl Codecs for Recorded {
    fn lz4_compress(&self, _: &[u8], _: &mut [u8]) -> Result<usize, SiftError> {
        Err(unsupported())
    }

    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        let raw = lz4_block(src).filter(|raw| raw.len() == dst.len());
        dst.copy_from_slice(&raw.ok_or_else(|| SiftError::corrupt_index("not an LZ4 block"))?);
        Ok(())
    }

    fn zstd_compress(&self, _: &[u8], _: i32, _: &mut [u8]) -> Result<usize, SiftError> {
        Err(unsupported())
    }

    fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        let raw = self.0.get(&(crc32c(src), src.len())).filter(|raw| raw.len() == dst.len());
        dst.copy_from_slice(raw.ok_or_else(|| SiftError::corrupt_index("not a recorded frame"))?);
        Ok(())
    }
}
