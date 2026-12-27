//! Safe Format 2 visibility-map page bit operations (`src/core/f2/vm_xlog.c`).

use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};

/// Visibility map payload bytes per 8 KiB page (`BLCKSZ - MAXALIGN(SizeOfPageHeaderData)`).
pub(crate) const SIFT_VM_MAPSIZE: usize = BLCKSZ - SIFT_PAGE_DATA_OFFSET;
/// Number of virtual heap blocks per byte (2 bits per block).
pub(crate) const SIFT_VM_BLOCKS_PER_BYTE: usize = 4;
/// Number of virtual heap blocks per visibility-map page (`8168 * 4 == 32672`).
pub(crate) const SIFT_VM_BLOCKS_PER_PAGE: usize = SIFT_VM_MAPSIZE * SIFT_VM_BLOCKS_PER_BYTE;
/// Number of 64-bit little-endian words per visibility-map page (`8168 / 8 == 1021`).
pub(crate) const SIFT_VM_WORDS_PER_PAGE: usize = SIFT_VM_MAPSIZE / 8;
/// Valid visibility-map bit mask for one block (`VISIBILITYMAP_ALL_VISIBLE | VISIBILITYMAP_ALL_FROZEN`).
pub(crate) const VM_VALID_BITS: u8 = 0x03;

/// Reads 64-bit little-endian word `word` from the visibility map page (`sift_vm_page_word`).
#[inline]
pub fn vm_page_word(page: &[u8; BLCKSZ], word: usize) -> u64 {
    if word >= SIFT_VM_WORDS_PER_PAGE {
        return 0;
    }
    let off = SIFT_PAGE_DATA_OFFSET + word * 8;
    u64::from_le_bytes([
        page[off],
        page[off + 1],
        page[off + 2],
        page[off + 3],
        page[off + 4],
        page[off + 5],
        page[off + 6],
        page[off + 7],
    ])
}

/// Returns `true` iff every visibility-map word on `page` is zero (`page_blank`).
pub fn vm_page_blank(page: &[u8; BLCKSZ]) -> bool {
    (0..SIFT_VM_WORDS_PER_PAGE).all(|w| vm_page_word(page, w) == 0)
}

/// Returns the number of leading words up to and including the last non-zero word (`log_vm_buffer`).
pub fn vm_page_nonzero_words(page: &[u8; BLCKSZ]) -> usize {
    let mut words = SIFT_VM_WORDS_PER_PAGE;
    while words > 0 && vm_page_word(page, words - 1) == 0 {
        words -= 1;
    }
    words
}

/// ORs `(word_idx[i], bit_or[i])` into `page` (`page_or`).
pub fn vm_page_or_words(page: &mut [u8; BLCKSZ], word_idx: &[u16], bit_or: &[u64]) {
    let n = word_idx.len().min(bit_or.len());
    for i in 0..n {
        let w = usize::from(word_idx[i]);
        if w >= SIFT_VM_WORDS_PER_PAGE {
            continue;
        }
        let off = SIFT_PAGE_DATA_OFFSET + w * 8;
        let bytes = bit_or[i].to_le_bytes();
        for b in 0..8 {
            page[off + b] |= bytes[b];
        }
    }
}

/// Reads the 2-bit visibility state of `vblock` from `page` (`page_bits`).
#[inline]
pub fn vm_page_bits(page: &[u8; BLCKSZ], vblock: u32) -> u8 {
    let in_page = (vblock as usize) % SIFT_VM_BLOCKS_PER_PAGE;
    let byte = page[SIFT_PAGE_DATA_OFFSET + in_page / SIFT_VM_BLOCKS_PER_BYTE];
    (byte >> ((in_page % SIFT_VM_BLOCKS_PER_BYTE) * 2)) & VM_VALID_BITS
}

/// Clears `flags` bits of `vblock` in `page` (`page_clear`).
#[inline]
pub fn vm_page_clear_block(page: &mut [u8; BLCKSZ], vblock: u32, flags: u8) {
    let in_page = (vblock as usize) % SIFT_VM_BLOCKS_PER_PAGE;
    let shift = (in_page % SIFT_VM_BLOCKS_PER_BYTE) * 2;
    page[SIFT_PAGE_DATA_OFFSET + in_page / SIFT_VM_BLOCKS_PER_BYTE] &= !(flags << shift);
}

/// Clears both visibility bits for every block whose low bit is set in `words`
/// (`sift_vm_apply_clear_words`). Returns `true` if any byte on `page` changed.
pub fn vm_page_clear_words(page: &mut [u8; BLCKSZ], words: &[u64]) -> bool {
    let mut changed = false;
    for (i, &w) in words.iter().take(SIFT_VM_WORDS_PER_PAGE).enumerate() {
        let mut bits = w | (w << 1);
        let mut b = 0usize;
        while bits != 0 {
            let idx = SIFT_PAGE_DATA_OFFSET + i * 8 + b;
            let keep = page[idx] & !(bits as u8);
            changed |= keep != page[idx];
            page[idx] = keep;
            b += 1;
            bits >>= 8;
        }
    }
    changed
}

/// Filters `(word_idx, bit_or)` to only words that actually set new bits on `page`
/// (`sift_vm_apply_set` in `vm_xlog.c`). Returns `(filtered_idx, filtered_bits, page_was_blank)`.
pub fn vm_page_filter_set(
    page: &[u8; BLCKSZ],
    word_idx: &[u16],
    bit_or: &[u64],
) -> (Vec<u16>, Vec<u64>, bool) {
    let blank = vm_page_blank(page);
    let n = word_idx.len().min(bit_or.len());
    let mut out_idx = Vec::with_capacity(n);
    let mut out_bits = Vec::with_capacity(n);
    for i in 0..n {
        let cur = vm_page_word(page, usize::from(word_idx[i]));
        if (cur | bit_or[i]) != cur {
            out_idx.push(word_idx[i]);
            out_bits.push(bit_or[i]);
        }
    }
    (out_idx, out_bits, blank)
}

/// Unpacks and applies a `SIFT_XLOG_VM_SET` payload (`uint16 idx[nwords]` followed by
/// `uint64 bits[nwords]`) onto `page` (`redo_set` in `vm_xlog.c`).
/// Returns `Err(word_idx)` if any word index is out of range (`>= SIFT_VM_WORDS_PER_PAGE`).
pub fn vm_page_redo_set_payload(
    page: &mut [u8; BLCKSZ],
    nwords: usize,
    payload: &[u8],
) -> Result<(), u16> {
    let expected = nwords * (2 + 8);
    if payload.len() != expected {
        return Err(u16::MAX);
    }
    let packed_off = nwords * 2;
    let mut idx = Vec::with_capacity(nwords);
    let mut bits = Vec::with_capacity(nwords);
    for i in 0..nwords {
        let w = u16::from_le_bytes([payload[i * 2], payload[i * 2 + 1]]);
        if usize::from(w) >= SIFT_VM_WORDS_PER_PAGE {
            return Err(w);
        }
        let bo = packed_off + i * 8;
        let b = u64::from_le_bytes([
            payload[bo],
            payload[bo + 1],
            payload[bo + 2],
            payload[bo + 3],
            payload[bo + 4],
            payload[bo + 5],
            payload[bo + 6],
            payload[bo + 7],
        ]);
        idx.push(w);
        bits.push(b);
    }
    vm_page_or_words(page, &idx, &bits);
    Ok(())
}
