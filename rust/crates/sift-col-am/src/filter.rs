//! Pure-Rust TIDBitmap superblock/offset mask filter math (`src/core/filter.c`).

/// Number of `u64` words per page offset mask (`SIFT_OFFMASK_WORDS`).
pub const FILTER_OFFMASK_WORDS: usize = 8;

/// Counts exact (non-lossy) active pages before `page` inside one superblock's bitmasks.
pub fn exact_before_words(pages: &[u64], lossy: &[u64], page: usize) -> i64 {
    let mut n = 0i64;
    let word_idx = page / 64;
    for wd in 0..word_idx {
        n += (pages[wd] & !lossy[wd]).count_ones() as i64;
    }
    let below_mask = (1u64 << (page & 63)) - 1;
    n + (pages[word_idx] & !lossy[word_idx] & below_mask).count_ones() as i64
}

/// Sets 1-based heap tuple offsets `offs` into `row`.
pub fn set_tbm_offsets(row: &mut [u64; FILTER_OFFMASK_WORDS], offs: &[u16]) {
    for &raw_off in offs {
        let off = (raw_off as usize).wrapping_sub(1);
        row[off / 64] |= 1u64 << (off & 63);
    }
}

/// Copies an exact page `offmask` into `row`, returning total bits set.
pub fn copy_page_offmask(
    row: &mut [u64; FILTER_OFFMASK_WORDS],
    offmask: &[u64; FILTER_OFFMASK_WORDS],
) -> i64 {
    let mut count = 0i64;
    for (dst, &w) in row.iter_mut().zip(offmask.iter()) {
        *dst = w;
        count += w.count_ones() as i64;
    }
    count
}

/// Tests whether `(page, off_1based)` is kept by superblock `(pages, lossy, base_row)` and `rows`.
pub fn filter_sb_has_tid(
    pages: &[u64],
    lossy: &[u64],
    base_row: u32,
    rows: &[[u64; FILTER_OFFMASK_WORDS]],
    page: usize,
    off_1based: usize,
) -> bool {
    if ((pages[page / 64] >> (page & 63)) & 1) == 0 {
        return false;
    }
    if ((lossy[page / 64] >> (page & 63)) & 1) != 0 {
        return true;
    }
    let idx = (base_row as usize).wrapping_add(exact_before_words(pages, lossy, page) as usize);
    let off = off_1based.wrapping_sub(1);
    ((rows[idx][off / 64] >> (off & 63)) & 1) != 0
}

/// Fills `out[0..blk_pages]` with offset masks for scoring block `b` of one superblock.
pub fn filter_extract_block(
    pages: &[u64],
    lossy: &[u64],
    base_row: u32,
    rows: &[[u64; FILTER_OFFMASK_WORDS]],
    b: usize,
    blk_pages: usize,
    out: &mut [[u64; FILTER_OFFMASK_WORDS]],
) {
    let shift = (b % 4) * blk_pages;
    let mut pm = (pages[b / 4] >> shift) & 0xFFFF;
    let lm = (lossy[b / 4] >> shift) & 0xFFFF;
    let mut idx =
        (base_row as usize).wrapping_add(exact_before_words(pages, lossy, b * blk_pages) as usize);

    for slot in out.iter_mut().take(blk_pages) {
        *slot = [0u64; FILTER_OFFMASK_WORDS];
    }
    while pm != 0 {
        let pg = pm.trailing_zeros() as usize;
        pm &= pm - 1;
        if ((lm >> pg) & 1) != 0 {
            out[pg] = [u64::MAX; FILTER_OFFMASK_WORDS];
        } else {
            out[pg] = rows[idx];
            idx += 1;
        }
    }
}
