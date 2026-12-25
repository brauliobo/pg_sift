//! One batch of the facet matches that row-level security decides (`bm25/facet/rls.c`).

use sift_host::SiftError;

use crate::SIFT_OFFMASK_WORDS;

/// The matches of one heap page: bit `i` is offset `i + 1`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct QueuedPage {
    pub blk: u32,
    pub mask: [u64; SIFT_OFFMASK_WORDS],
}

pub trait RlsHost {
    /// The version of the match that the caller's snapshot returns, packed `block << 16 | offset`; 0 for none.
    fn visible_version(&mut self, blk: u32, offset: u16) -> Result<u64, SiftError>;
    /// Replaces the head of `versions` with those the policies show and returns how many.
    fn readable(&mut self, versions: &mut [u64]) -> Result<usize, SiftError>;
    /// The matches of a page that passed; false stops the scan.
    fn emit(&mut self, blk: u32, mask: &[u64; SIFT_OFFMASK_WORDS]) -> Result<bool, SiftError>;
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BatchResult {
    pub passed: u64,
    pub stopped: bool,
}

fn offsets(mask: &[u64; SIFT_OFFMASK_WORDS]) -> impl Iterator<Item = usize> + '_ {
    mask.iter().enumerate().flat_map(|(w, &bits)| {
        core::iter::successors((bits != 0).then_some(bits), |m| {
            (m & (m - 1) != 0).then_some(m & (m - 1))
        })
        .map(move |m| w * 64 + m.trailing_zeros() as usize)
    })
}

/// Resolves the queued matches, asks the policies once, and emits what passed in page order.
pub fn decide_batch<H: RlsHost>(h: &mut H, pages: &[QueuedPage]) -> Result<BatchResult, SiftError> {
    let mut seen = Vec::new();
    for page in pages {
        for bit in offsets(&page.mask) {
            seen.push(h.visible_version(page.blk, bit as u16 + 1)?);
        }
    }
    let mut readable: Vec<u64> = seen.iter().copied().filter(|&v| v != 0).collect();
    if !readable.is_empty() {
        let n = h.readable(&mut readable)?;
        readable.truncate(n);
        readable.sort_unstable();
    }
    let mut out = BatchResult::default();
    let mut versions = seen.iter();
    for page in pages {
        let mut kept = [0u64; SIFT_OFFMASK_WORDS];
        for (bit, version) in offsets(&page.mask).zip(versions.by_ref()) {
            if readable.binary_search(version).is_ok() {
                kept[bit / 64] |= 1 << (bit % 64);
                out.passed += 1;
            }
        }
        if kept != [0; SIFT_OFFMASK_WORDS] && !h.emit(page.blk, &kept)? {
            out.stopped = true;
            break;
        }
    }
    Ok(out)
}
