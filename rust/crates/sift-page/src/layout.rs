use sift_host::{BlockNo, SiftError};

use crate::page::{PageWriter, SIFT_PAGE_DATA_OFFSET, SiftPageOpaque, page_init, page_layout_ok, page_used};
use crate::source::PageBytes;

/// What the special space of a page must say.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PageId {
    pub kind: u16,
    pub generation: u64,
    pub part: u32,
}

impl PageId {
    pub const fn new(kind: u16, generation: u64) -> Self {
        Self { kind, generation, part: 0 }
    }

    pub const fn in_part(self, part: u32) -> Self {
        Self { part, ..self }
    }
}

/// The used bytes of a page, after checking its layout and identity.
pub fn payload(block: BlockNo, page: &PageBytes, id: PageId) -> Result<&[u8], SiftError> {
    let used = check(block, page, id)?;
    Ok(&page[SIFT_PAGE_DATA_OFFSET..][..used])
}

fn check(block: BlockNo, page: &PageBytes, id: PageId) -> Result<usize, SiftError> {
    if !page_layout_ok(page) {
        let [lower, upper, special] = [12, 14, 16].map(|at| sift_abi::bytes::u16_at(page, at));
        return Err(SiftError::corrupt_index(format!(
            "Block {} has an invalid page layout (lower {lower}, upper {upper}, special {special}).",
            block.as_u32()
        )));
    }
    let SiftPageOpaque { page_type, flags, part_id, generation } = SiftPageOpaque::decode(page);
    if page_type != id.kind || generation != id.generation {
        return Err(SiftError::corrupt_index(format!(
            "Block {}: expected page type {} generation {}, found type {page_type} generation {generation}.",
            block.as_u32(),
            id.kind,
            id.generation
        )));
    }
    if flags != 0 || part_id != id.part {
        return Err(SiftError::corrupt_index(format!(
            "Block {}: the page flags ({flags}) or partition word ({part_id}) of the special space are not {}.",
            block.as_u32(),
            if id.part == 0 { "zero".to_owned() } else { format!("0 and {}", id.part) }
        )));
    }
    Ok(page_used(page))
}

/// Turns any buffer into an empty page.
pub fn init_page(page: &mut PageBytes, id: PageId) {
    page_init(page, id.kind, id.generation, id.part);
}

pub fn set_used(page: &mut PageBytes, used: usize) -> Result<(), SiftError> {
    PageWriter::from_existing(page)?.set_used(used)
}
