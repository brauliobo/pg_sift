use sift_abi::SIFT_RS_BLCKSZ;
use sift_abi::bytes::{put_u16_at, u16_at, u32_at, u64_at};
use sift_host::{
    BlockNo, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_OFFSET, SIFT_PT_FSM_META, SiftError,
};

use crate::source::PageBytes;

const PD_LOWER: usize = 12;
const PD_UPPER: usize = 14;
const PD_SPECIAL: usize = 16;
const PD_PAGESIZE_VERSION: usize = 18;
const PAGE_LAYOUT_VERSION: u16 = 4;
const DATA: usize = SIFT_PAGE_DATA_OFFSET as usize;
const SPECIAL: usize = SIFT_PAGE_SPECIAL_OFFSET as usize;

/// What the special space of a page must say.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PageId {
    pub kind: u16,
    pub generation: u64,
    pub part: u32,
}

impl PageId {
    pub const fn new(kind: u16, generation: u64) -> Self {
        Self {
            kind,
            generation,
            part: 0,
        }
    }

    pub const fn in_part(self, part: u32) -> Self {
        Self { part, ..self }
    }
}

/// The used bytes of a page, after checking its layout and identity.
pub fn payload(block: BlockNo, page: &PageBytes, id: PageId) -> Result<&[u8], SiftError> {
    let used = &page[DATA..check(block, page, id)?];
    Ok(used)
}

fn check(block: BlockNo, page: &PageBytes, id: PageId) -> Result<usize, SiftError> {
    let [lower, upper, special] =
        [PD_LOWER, PD_UPPER, PD_SPECIAL].map(|at| usize::from(u16_at(page, at)));
    let kind = u16_at(page, SPECIAL);
    let framed = special == SPECIAL && DATA <= lower && lower <= upper && upper <= special;
    if !framed || (upper != special && kind != SIFT_PT_FSM_META) {
        return Err(SiftError::corrupt_index(format!(
            "Block {} has an invalid page layout (lower {lower}, upper {upper}, special {special}).",
            block.as_u32()
        )));
    }
    let (flags, part, generation) = (
        u16_at(page, SPECIAL + 2),
        u32_at(page, SPECIAL + 4),
        u64_at(page, SPECIAL + 8),
    );
    if kind != id.kind || generation != id.generation {
        return Err(SiftError::corrupt_index(format!(
            "Block {}: expected page type {} generation {}, found type {kind} generation {generation}.",
            block.as_u32(),
            id.kind,
            id.generation
        )));
    }
    if flags != 0 || part != id.part {
        return Err(SiftError::corrupt_index(format!(
            "Block {}: the page flags ({flags}) or partition word ({part}) of the special space are not {}.",
            block.as_u32(),
            if id.part == 0 {
                "zero".to_owned()
            } else {
                format!("0 and {}", id.part)
            }
        )));
    }
    Ok(lower)
}

/// Turns any buffer into an empty page.
pub fn init_page(page: &mut PageBytes, id: PageId) {
    sift_host::init_sift_page(page, id.kind, 0, id.part, id.generation);
    put_u16_at(
        page,
        PD_PAGESIZE_VERSION,
        SIFT_RS_BLCKSZ as u16 | PAGE_LAYOUT_VERSION,
    );
}

pub fn set_used(page: &mut PageBytes, used: usize) -> Result<(), SiftError> {
    let fits = u16::try_from(used)
        .map_err(|_| SiftError::invariant(format!("a page cannot hold {used} bytes")))?;
    sift_host::set_page_used(page, fits)
}
