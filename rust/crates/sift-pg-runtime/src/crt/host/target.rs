//! New pages of an index, for a writer that owns them until they are logged.
use super::io_stream::with_target;
use sift_abi::HostWriteTarget;
use sift_host::{BlockNo, SiftError};
use sift_page::{Extent, PageBytes};

const LOGGED_AT_ONCE: usize = 16;

/// The blocks that the whole write is expected to need, if known.
pub fn sift_target_expects(target: &HostWriteTarget) -> Option<u64> {
    let blocks = with_target(target, |wt| wt.expect);
    (blocks > 0).then_some(blocks)
}

pub fn sift_target_is_bulk(target: &HostWriteTarget) -> bool {
    with_target(target, |wt| wt.is_bulk())
}

pub fn sift_target_take(target: &HostWriteTarget, want: u32, min: u32) -> Result<Extent, SiftError> {
    let (start, nblocks) = with_target(target, |wt| wt.take(want, min))?;
    Ok(Extent { start, nblocks })
}

pub fn sift_target_give_back(target: &HostWriteTarget, unused: Extent) -> Result<(), SiftError> {
    with_target(target, |wt| wt.push_spare(unused.start, unused.nblocks))
}

pub fn sift_target_write(target: &HostWriteTarget, pages: &[(BlockNo, Box<PageBytes>)]) -> Result<(), SiftError> {
    with_target(target, |wt| {
        if wt.is_bulk() {
            for (block, page) in pages {
                wt.put_page(page, block.as_u32())?;
            }
        } else {
            for batch in pages.chunks(LOGGED_AT_ONCE) {
                wt.log_pages(batch.iter().map(|(block, page)| (block.as_u32(), page.as_ref())))?;
            }
        }
        Ok(())
    })
}
