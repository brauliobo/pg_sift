#![forbid(unsafe_code)]

//! Safe faceting chunk-sizing, superblock lookup, row popcount, bitmap
//! liveness filtering, and forward-vs-dict cost logic drained from
//! `src/bm25/facet/facet.c`.

use crate::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
use sift_abi::format::SIFT_OFFMASK_WORDS;

/// C-ABI mirror of `QSb` in `src/bm25/facet/facet.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct FacetQSb {
    pub sb: u32,
    pub row: i64,
    pub pages: [u64; SIFT_PAGEMASK_WORDS],
}

/// Counts total set bits across `nrows` 512-bit rows (`count_rows_total` in `facet.c`).
#[must_use]
pub fn count_rows_total(rows: &[[u64; SIFT_OFFMASK_WORDS]]) -> i64 {
    let mut n = 0i64;
    for r in rows {
        for &w in r {
            n += i64::from(w.count_ones());
        }
    }
    n
}

/// Binary searches `qsb[lo..]` for the first entry with `sb >= target` (`q_lower` in `facet.c`).
#[must_use]
pub fn qsb_lower_bound(qsb: &[FacetQSb], lo: usize, target: u32) -> usize {
    lo + qsb[lo..].partition_point(|q| q.sb < target)
}

/// Tests whether document `key` is set in group `(pages, off_rows)` (`grp_has` in `facet.c`).
#[must_use]
pub fn grp_has_key(
    pages: &[u64; SIFT_PAGEMASK_WORDS],
    off_rows: &[[u64; SIFT_OFFMASK_WORDS]],
    key: u64,
) -> bool {
    let page = ((key >> 16) as usize) & (SIFT_SB_PAGES - 1);
    let off = ((key & 0xffff) as usize).saturating_sub(1);
    let pw = page / 64;
    let pb = page % 64;
    if ((pages[pw] >> pb) & 1) == 0 {
        return false;
    }
    let mut row = 0usize;
    for &w in &pages[..pw] {
        row += w.count_ones() as usize;
    }
    row += (pages[pw] & ((1u64 << pb) - 1)).count_ones() as usize;
    ((off_rows[row][off / 64] >> (off % 64)) & 1) != 0
}

#[derive(Debug)]
pub struct AddPagePlanArgs {
    pub sb: u32,
    pub nqsb: i64,
    pub last_sb: u32,
    pub qsbcap: i64,
    pub nrows: i64,
    pub rowcap: i64,
    pub viewbytes: usize,
    pub chunk_sbs: u32,
    pub work_mem_kb: usize,
    pub qsb_sizeof: usize,
    pub grp_sizeof: usize,
    pub row_sizeof: usize,
}
/// Evaluates `add_page` admission & growth plan (`facet.c:add_page`).
/// Returns `0` to cut chunk (`new_sb` says whether to roll back last SB),
/// or `1` to accept (with updated `next_qsbcap`, `next_rowcap`).
#[must_use]
pub fn add_page_plan(
    AddPagePlanArgs {
        sb,
        nqsb,
        last_sb,
        qsbcap,
        nrows,
        rowcap,
        viewbytes,
        chunk_sbs,
        work_mem_kb,
        qsb_sizeof,
        grp_sizeof,
        row_sizeof,
    }: AddPagePlanArgs,
) -> (bool, bool, i64, i64) {
    let new_sb = nqsb == 0 || last_sb != sb;
    let next_qsbcap = if new_sb && nqsb == qsbcap {
        (2 * qsbcap).max(64)
    } else {
        qsbcap
    };
    let next_nqsb = if new_sb { nqsb + 1 } else { nqsb };
    let next_rowcap = if nrows == rowcap {
        (2 * rowcap).max(256)
    } else {
        rowcap
    };
    let next_bytes = (next_qsbcap as usize)
        .saturating_mul(qsb_sizeof)
        .saturating_add((next_nqsb as usize).saturating_mul(grp_sizeof))
        .saturating_add((next_rowcap as usize).saturating_mul(row_sizeof))
        .saturating_add(viewbytes);
    let fits = next_bytes / 1024 <= work_mem_kb;
    let cut =
        (new_sb && nqsb == i64::from(chunk_sbs)) || (!fits && (nqsb > 1 || (nqsb == 1 && new_sb)));
    (!cut, new_sb, next_qsbcap, next_rowcap)
}

#[derive(Debug)]
pub struct PrepareTrimKeepArgs {
    pub n_dirty: usize,
    pub nqsb: i64,
    pub qsbcap: i64,
    pub rowcap: i64,
    pub work_mem_kb: usize,
    pub qsb_sizeof: usize,
    pub grp_sizeof: usize,
    pub row_sizeof: usize,
    pub ptr_size: usize,
}
/// Computes how many `QSb` entries fit within `work_mem` when dirty segment views are opened
/// (`prepare_fsegs` in `facet.c`). Returns `0` when no trim is needed.
#[must_use]
pub fn prepare_trim_keep(
    PrepareTrimKeepArgs {
        n_dirty,
        nqsb,
        qsbcap,
        rowcap,
        work_mem_kb,
        qsb_sizeof,
        grp_sizeof,
        row_sizeof,
        ptr_size,
    }: PrepareTrimKeepArgs,
) -> i64 {
    if n_dirty == 0 || nqsb <= 1 {
        return 0;
    }
    let ptr_per_qsb = n_dirty.saturating_mul(ptr_size + 1);
    let fixed = (qsbcap as usize)
        .saturating_mul(qsb_sizeof)
        .saturating_add((rowcap as usize).saturating_mul(row_sizeof));
    let total = fixed.saturating_add((nqsb as usize).saturating_mul(grp_sizeof + ptr_per_qsb));
    if total / 1024 <= work_mem_kb {
        return 0;
    }
    let budget = work_mem_kb.saturating_mul(1024);
    let keep = if budget > fixed {
        ((budget - fixed) / (grp_sizeof + ptr_per_qsb)) as i64
    } else {
        0
    };
    if keep >= 1 && keep < nqsb { keep } else { 0 }
}

/// Computes the `want_forward` dictionary-term threshold (`facet.c:want_forward`).
#[must_use]
pub fn forward_dict_threshold(
    chunk_cut: bool,
    nqsb: i64,
    first_qsb_sb: u32,
    cutoff_sb: u32,
    lo_sb: u32,
    heap_blocks: u64,
    total_matches: i64,
) -> u64 {
    let span = if chunk_cut && nqsb > 0 && cutoff_sb > first_qsb_sb {
        u64::from(cutoff_sb - first_qsb_sb)
    } else {
        1
    };
    let first_sb = if nqsb > 0 {
        u64::from(first_qsb_sb)
    } else {
        u64::from(lo_sb)
    };
    let heap_sbs = if chunk_cut {
        heap_blocks
            .div_ceil(SIFT_SB_PAGES as u64)
            .max(u64::from(cutoff_sb))
    } else {
        0
    };
    let est_chunks = if chunk_cut || lo_sb > 0 {
        let diff = if heap_sbs > first_sb {
            heap_sbs - first_sb
        } else {
            1
        };
        (diff / span).clamp(1, 256)
    } else {
        1
    };
    ((total_matches.max(0) as u64).saturating_mul(32) / est_chunks).max(1)
}
