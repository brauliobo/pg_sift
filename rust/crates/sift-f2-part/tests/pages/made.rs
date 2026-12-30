use sift_f2_wire::page::{PageWriter, SiftPageType};
use sift_host::SiftError;
use sift_page::{MemPages, PageSink};

use crate::pages::{page_bytes, put_page};

pub const GEN: u64 = 77;
pub const PART: u32 = 9;

pub fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_u32;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as u8
    };
    (0..len).map(|_| next()).collect()
}

pub fn text(error: &SiftError) -> String {
    format!("{error:?}")
}

/// Flips one byte of a page and leaves its checksum as it was.
pub fn damage(pages: &MemPages, block: u32, at: usize) -> Result<(), SiftError> {
    let mut page = page_bytes(pages, block)?;
    page[at] ^= 0x55;
    put_page(pages, block, page)
}

/// Writes a sealed page with this content.
pub fn put_payload(
    pages: &MemPages,
    block: u32,
    kind: SiftPageType,
    (generation, part): (u64, u32),
    payload: &[u8],
) -> Result<(), SiftError> {
    let mut page = pages.clone().new_page()?;
    let mut writer = PageWriter::init(&mut page, kind, generation, part);
    writer.write_payload_at(0, payload)?;
    writer.seal()?;
    put_page(pages, block, page)
}
