//! C-ABI FFI helpers for Format 2 `col_delta` (`watch`, CDDIR v2 coverage, `mapcache`, `plan`)
//! backed by `sift-table-f2::col_delta`.

use core::mem::{offset_of, size_of};
use core::slice;

use sift_shred::crc32c;
use sift_table_f2::col_delta::{
    ColDeltaHeadSeen, ColDeltaMapCache, ColDeltaReason, ColDeltaVerdict, ColDeltaWatch,
    SIFT_COL_DELTA_MAX_COLS_PER_REC,
};

/// C-ABI `SiftCdCoverage` matching `src/table/f2/col_delta/dir_cov.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftCdCoverage {
    pub part_gen: u64,
    pub word_no: u32,
    pub page_ordinal: u16,
    pub flags: u16,
    pub granules: u64,
}

const _: () = assert!(size_of::<CSiftCdCoverage>() == 24);
const _: () = assert!(offset_of!(CSiftCdCoverage, part_gen) == 0);
const _: () = assert!(offset_of!(CSiftCdCoverage, word_no) == 8);
const _: () = assert!(offset_of!(CSiftCdCoverage, page_ordinal) == 12);
const _: () = assert!(offset_of!(CSiftCdCoverage, flags) == 14);
const _: () = assert!(offset_of!(CSiftCdCoverage, granules) == 16);

/// C-ABI `SiftColDeltaHeadSeen` matching `src/table/f2/col_delta/col_delta.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftColDeltaHeadSeen {
    pub generation: u64,
    pub used: u32,
    pub sum: u32,
    pub chain_pages: u16,
    pub _pad: u16,
    pub prev_blk: u32,
}

const _: () = assert!(size_of::<CSiftColDeltaHeadSeen>() == 24);
const _: () = assert!(offset_of!(CSiftColDeltaHeadSeen, chain_pages) == 16);
const _: () = assert!(offset_of!(CSiftColDeltaHeadSeen, prev_blk) == 20);

/// C-ABI `SiftColDeltaWatch` matching `src/table/f2/col_delta/col_delta.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftColDeltaWatch {
    pub manifest_blk: u32,
    pub _pad: u32,
    pub manifest_gen: u64,
    pub tail_blk: u32,
    pub delta_head_blkno: u32,
    pub npages: i32,
    pub blk: u32,
    pub head: CSiftColDeltaHeadSeen,
}

const _: () = assert!(size_of::<CSiftColDeltaWatch>() == 56);
const _: () = assert!(offset_of!(CSiftColDeltaWatch, manifest_gen) == 8);
const _: () = assert!(offset_of!(CSiftColDeltaWatch, npages) == 24);
const _: () = assert!(offset_of!(CSiftColDeltaWatch, head) == 32);

/// Sorts and merges `SiftCdCoverage` entries in place (`sift_cddir_cov_sort_merge` backend).
///
/// # Safety
/// When `n > 0`, `cov` must point to `n` writable `CSiftCdCoverage` entries.
pub(crate) unsafe fn sift_rs_cddir_cov_sort_merge(cov: *mut CSiftCdCoverage, n: u32) -> u32 {
    if n == 0 || cov.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `cov` points to `n` writable entries.
    let items = unsafe { slice::from_raw_parts_mut(cov, n as usize) };
    items.sort_unstable_by(|a, b| {
        a.part_gen
            .cmp(&b.part_gen)
            .then_with(|| a.word_no.cmp(&b.word_no))
            .then_with(|| a.page_ordinal.cmp(&b.page_ordinal))
    });
    let mut out = 0usize;
    for i in 0..items.len() {
        let cur = items[i];
        if cur.granules == 0 {
            continue;
        }
        if out > 0
            && items[out - 1].part_gen == cur.part_gen
            && items[out - 1].word_no == cur.word_no
            && items[out - 1].page_ordinal == cur.page_ordinal
        {
            items[out - 1].granules |= cur.granules;
            items[out - 1].flags |= cur.flags;
        } else {
            items[out] = cur;
            out += 1;
        }
    }
    out as u32
}

/// Binary-searches sorted `cov[0..ncov]` for the slice covering `part_gen`
/// (`sift_cddir_cov_for_gen` backend).
///
/// # Safety
/// When `ncov > 0`, `cov` must point to `ncov` sorted `CSiftCdCoverage` entries;
/// `count_out` must be null or writable.
pub(crate) unsafe fn sift_rs_cddir_cov_for_gen(
    cov: *const CSiftCdCoverage,
    ncov: u32,
    part_gen: u64,
    count_out: *mut u32,
) -> *const CSiftCdCoverage {
    if !count_out.is_null() {
        // SAFETY: `count_out` is valid.
        unsafe { *count_out = 0 };
    }
    if ncov == 0 || cov.is_null() {
        return core::ptr::null();
    }
    // SAFETY: caller guarantees `cov` points to `ncov` readable sorted entries.
    let items = unsafe { slice::from_raw_parts(cov, ncov as usize) };
    let lo = items.partition_point(|c| c.part_gen < part_gen);
    if lo >= items.len() || items[lo].part_gen != part_gen {
        return core::ptr::null();
    }
    let hi = items[lo..].partition_point(|c| c.part_gen == part_gen);
    if !count_out.is_null() {
        // SAFETY: `count_out` is valid.
        unsafe { *count_out = hi as u32 };
    }
    // SAFETY: `lo < items.len()`.
    unsafe { cov.add(lo) }
}

/// Tests whether `granule_id` in `part_gen` is covered by any entry of sorted `cov[0..ncov]`
/// (`sift_cddir_cov_granule_dirty` backend).
///
/// # Safety
/// When `ncov > 0`, `cov` must point to `ncov` sorted `CSiftCdCoverage` entries.
pub(crate) unsafe fn sift_rs_cddir_cov_granule_dirty(
    cov: *const CSiftCdCoverage,
    ncov: u32,
    part_gen: u64,
    granule_id: u32,
) -> bool {
    if ncov == 0 || cov.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `cov` has `ncov` readable entries.
    let items = unsafe { slice::from_raw_parts(cov, ncov as usize) };
    let word_no = granule_id >> 6;
    let bit = 1u64 << (granule_id & 63);
    let mut lo = items.partition_point(|c| (c.part_gen, c.word_no) < (part_gen, word_no));
    while lo < items.len() && items[lo].part_gen == part_gen && items[lo].word_no == word_no {
        if (items[lo].granules & bit) != 0 {
            return true;
        }
        lo += 1;
    }
    false
}

/// Computes the CRC32C checksum over `records[0..len]` and validates a `CSiftColDeltaHeadSeen`
/// snapshot against the current head page metadata (`watch.c` + `sift-table-f2::col_delta::watch`).
///
/// # Safety
/// `held` must be valid; when `len > 0`, `records` must point to `len` readable bytes.
pub(crate) unsafe fn sift_rs_col_delta_watch_same_head(
    held: *const CSiftColDeltaHeadSeen,
    now_gen: u64,
    now_used: u32,
    now_chain_pages: u16,
    now_prev_blk: u32,
    records: *const u8,
    len: usize,
) -> bool {
    if held.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `held` is readable.
    let h = unsafe { &*held };
    let rs_held = ColDeltaHeadSeen {
        gen_id: h.generation,
        nentries: 0,
        chain_pages: h.chain_pages,
        prev_blk: h.prev_blk,
    };
    if rs_held.gen_id != now_gen
        || rs_held.chain_pages != now_chain_pages
        || rs_held.prev_blk != now_prev_blk
        || now_used < h.used
    {
        return false;
    }
    let slice = if len == 0 || records.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `records` points to `len` readable bytes.
        unsafe { slice::from_raw_parts(records, len) }
    };
    crc32c(slice) == h.sum
}

/// Computes the CRC32C checksum of a column-delta page's record prefix (`records_sum`).
///
/// # Safety
/// When `len > 0`, `records` must point to `len` readable bytes.
pub(crate) unsafe fn sift_rs_col_delta_records_crc(records: *const u8, len: usize) -> u32 {
    if len == 0 || records.is_null() {
        return crc32c(&[]);
    }
    // SAFETY: caller guarantees `records` points to `len` readable bytes.
    let slice = unsafe { slice::from_raw_parts(records, len) };
    crc32c(slice)
}

/// Resets a `CSiftColDeltaWatch` using `sift-table-f2::col_delta::ColDeltaWatch`.
///
/// # Safety
/// `w` must be null or a valid writable `CSiftColDeltaWatch`.
pub(crate) unsafe fn sift_rs_col_delta_watch_reset(w: *mut CSiftColDeltaWatch) {
    // SAFETY: caller guarantees `w` is null or a valid writable `CSiftColDeltaWatch`.
    if let Some(wr) = unsafe { w.as_mut() } {
        let mut rs = ColDeltaWatch::default();
        rs.reset();
        wr.npages = rs.npages as i32;
    }
}

/// Returns column-delta planner/cache constants from `sift-table-f2::col_delta` for parity checks.
pub(crate) fn sift_rs_col_delta_max_cols_per_rec() -> u32 {
    let _probe = (
        ColDeltaReason::Eligible,
        ColDeltaVerdict::Ok,
        ColDeltaMapCache::new(4096).hits,
    );
    SIFT_COL_DELTA_MAX_COLS_PER_REC as u32
}
