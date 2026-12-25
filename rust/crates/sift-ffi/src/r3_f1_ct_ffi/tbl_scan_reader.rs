//! Live C-ABI cutover for `src/table/f1/{scan,fetch,analyze,gscan/*,reader*}.c` (9 files deleted),
//! backed by `sift-table-f1`.
//!
//! All loops use pure scalar operations (no hardware POPCNT / AVX, no `mul_add`) so baseline
//! x86-64 ISA checks pass cleanly.

use crate::st_try;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::hash::SIFT_FIB64;
use sift_abi::pg::FIRST_NORMAL_XID;
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_table_f1::mvcc::DelState;

use crate::ffi_guard;
use crate::r3_f1_ct_ffi::limit_err;
use crate::r3_f1_ct_ffi::tbl_mvcc::{
    CSiftTblDel, CSiftTblRowVer, sift_tbl_del_state, sift_tbl_visible, sift_tbl_xid_removable,
};

const SIFT_TBL_REC_DEAD: u16 = 0x0001;
const ANALYZE_ROWS_PER_TARGET: f64 = 4.0;
const WIN_MIN_ROWS: u32 = 256;
const WIN_SHARE: u64 = 2;
const WIN_ROW_BYTES: u64 = 24;
const SIFT_COL_UNIT_MAX_ROWS: u32 = 74_496;

pub const BUILD_SKIP: i32 = 0;
pub const BUILD_LIVE: i32 = 1;
pub const BUILD_RECENTLY_DEAD: i32 = 2;

/// C-ABI `SiftTblScanSeg` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblScanSeg {
    pub generation: u64,
    pub vbase: u64,
    pub hdr: u32,
    pub vcap: u16,
    pub npages: u16,
}

const _: () = assert!(size_of::<CSiftTblScanSeg>() == 24);

/// C-ABI `SiftTblCursor` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblCursor {
    pub index: i32,
    pub first: u32,
    pub forward: bool,
    pub _pad: [u8; 7],
    pub requests: u64,
    pub comparisons: u64,
    pub transitions: u64,
    pub reversals: u64,
}

const _: () = assert!(size_of::<CSiftTblCursor>() == 48);

/// C-ABI PG `ItemPointerData` (6 bytes: `bi_hi`, `bi_lo`, `ip_posid`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CItemPointer {
    pub bi_hi: u16,
    pub bi_lo: u16,
    pub posid: u16,
}

const _: () = assert!(size_of::<CItemPointer>() == 6);

impl CItemPointer {
    #[inline]
    fn block(self) -> u32 {
        ((self.bi_hi as u32) << 16) | (self.bi_lo as u32)
    }
}

/// Compact `(vbase, count)` range passed from C for write-buffer window queries.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWbufSpan {
    pub vbase: u64,
    pub count: u32,
    pub _pad: u32,
}

use crate::f1_tbl_dml_ffi::f1_leaf::{
    t1_xact_wait_try as sift_t1_xact_wait_try, t1_xid_did_commit as sift_t1_xid_did_commit,
    t1_xid_follows as sift_t1_xid_follows, t1_xid_in_progress as sift_t1_xid_in_progress,
    t1_xid_is_current as sift_t1_xid_is_current, t1_xid_precedes as sift_t1_xid_precedes,
};

/// Pure scalar 64-bit popcount (safe under x86-64 baseline ISA checks).
#[inline]
fn popcnt_u64(mut x: u64) -> u32 {
    x = x - ((x >> 1) & 0x5555_5555_5555_5555);
    x = (x & 0x3333_3333_3333_3333) + ((x >> 2) & 0x3333_3333_3333_3333);
    x = (x + (x >> 4)) & 0x0F0F_0F0F_0F0F_0F0F;
    ((x.wrapping_mul(0x0101_0101_0101_0101)) >> 56) as u32
}

/// Resolves ordinal page index using the stateful scan cursor (`scan_load_ordinal`).
///
/// # Safety
/// `segs` must hold `nseg` elements; `cursor`, `seg_idx_out`, `page_idx_out` must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_resolve_ordinal(
    segs: *const CSiftTblScanSeg,
    nseg: i32,
    cursor: *mut CSiftTblCursor,
    ordinal: u32,
    seg_idx_out: *mut i32,
    page_idx_out: *mut u32,
) -> bool {
    if nseg <= 0 || segs.is_null() {
        return false;
    }
    // SAFETY: `segs` has `nseg` valid entries and `cursor` is writable.
    let seg_slice = unsafe { slice::from_raw_parts(segs, nseg as usize) };
    // SAFETY: `cursor` is valid and properly aligned per caller contract.
    let c = unsafe { &mut *cursor };
    c.comparisons += 2;
    while ordinal < c.first && c.index > 0 {
        c.index -= 1;
        c.first = c
            .first
            .wrapping_sub(seg_slice[c.index as usize].npages as u32);
        c.transitions += 1;
        c.comparisons += 1;
    }
    while (c.index as usize) < seg_slice.len()
        && ordinal >= c.first + seg_slice[c.index as usize].npages as u32
    {
        c.first += seg_slice[c.index as usize].npages as u32;
        c.index += 1;
        c.transitions += 1;
        c.comparisons += 1;
    }
    if c.index < 0 || (c.index as usize) >= seg_slice.len() {
        return false;
    }
    // SAFETY: outputs are writable.
    unsafe {
        *seg_idx_out = c.index;
        *page_idx_out = ordinal - c.first;
    }
    true
}

/// Binary searches `segs[0..nseg]` for the segment whose `[vbase, vbase + vcap)` holds `vblock`.
///
/// # Safety
/// `segs` must hold `nseg` ascending segments.
pub(crate) unsafe fn sift_rs_f1_scan_find_vblock_seg(
    segs: *const CSiftTblScanSeg,
    nseg: i32,
    vblock: u32,
) -> i32 {
    if nseg <= 0 || segs.is_null() {
        return -1;
    }
    // SAFETY: `segs` has `nseg` valid entries.
    let seg_slice = unsafe { slice::from_raw_parts(segs, nseg as usize) };
    let vb = vblock as u64;
    let mut lo = 0usize;
    let mut hi = seg_slice.len();
    while lo < hi {
        let mid = (lo + hi) / 2;
        let seg = &seg_slice[mid];
        if vb < seg.vbase {
            hi = mid;
        } else if vb >= seg.vbase + seg.vcap as u64 {
            lo = mid + 1;
        } else {
            return mid as i32;
        }
    }
    -1
}

/// Builds the column-group vblock complement ranges and thinning factor for ANALYZE.
///
/// # Safety
/// `segs` holds `nseg` entries; `ranges_out` holds `(nseg + 1) * 2` `u64` entries.
pub(crate) unsafe fn sift_rs_f1_analyze_plan(
    segs: *const CSiftTblScanSeg,
    nseg: i32,
    next_vblock: u64,
    ndocs: u64,
    stat_target: i32,
    ranges_out: *mut u64,
    nranges_out: *mut i32,
    total_v_out: *mut u64,
    keep_out: *mut u32,
) {
    let n = nseg.max(0) as usize;
    // SAFETY: `segs` (when `n > 0`) and `ranges_out` are valid per caller contract.
    let seg_slice = if n > 0 {
        // SAFETY: `segs` is valid and readable for the slice length.
        unsafe { slice::from_raw_parts(segs, n) }
    } else {
        &[]
    };
    // SAFETY: `ranges_out` is valid and writable for the slice length.
    let ranges = unsafe { slice::from_raw_parts_mut(ranges_out, (n + 1) * 2) };
    let mut at = 0u64;
    let mut nranges = 0usize;
    let mut total_v = 0u64;
    for seg in seg_slice.iter().take(n) {
        let end = seg.vbase;
        if end > at {
            ranges[2 * nranges] = at;
            ranges[2 * nranges + 1] = end;
            nranges += 1;
            total_v += end - at;
        }
        at = seg.vbase + seg.vcap as u64;
    }
    if next_vblock > at {
        ranges[2 * nranges] = at;
        ranges[2 * nranges + 1] = next_vblock;
        nranges += 1;
        total_v += next_vblock - at;
    }
    let denom = ANALYZE_ROWS_PER_TARGET * 300.0 * (stat_target.max(1) as f64);
    let keep = ((ndocs as f64) / denom) as u64;
    // SAFETY: output pointers are writable.
    unsafe {
        *nranges_out = nranges as i32;
        *total_v_out = total_v;
        *keep_out = keep.max(1) as u32;
    }
}

/// Maps logical group vblock ordinal `n` to physical vblock using `ranges[0..2*nranges]`.
///
/// # Safety
/// `ranges` holds `2 * nranges` `u64` values; `vblock_out` is writable.
pub(crate) unsafe fn sift_rs_f1_analyze_group_vblock(
    ranges: *const u64,
    nranges: i32,
    mut n: u64,
    vblock_out: *mut u32,
) -> bool {
    if nranges <= 0 || ranges.is_null() {
        return false;
    }
    // SAFETY: `ranges` has `2 * nranges` values.
    let sl = unsafe { slice::from_raw_parts(ranges, (nranges as usize) * 2) };
    for i in 0..(nranges as usize) {
        let len = sl[2 * i + 1] - sl[2 * i];
        if n < len {
            // SAFETY: `vblock_out` is writable.
            unsafe { *vblock_out = (sl[2 * i] + n) as u32 };
            return true;
        }
        n -= len;
    }
    false
}

/// Computes ANALYZE chunk `[cur, end)` and weight for group chunk `c`.
///
/// # Safety
/// Output pointers must be writable.
pub(crate) unsafe fn sift_rs_f1_analyze_group_block(
    an_p: u64,
    ndpages: u32,
    an_m: u64,
    an_v: u64,
    c: u64,
    cur_out: *mut u64,
    end_out: *mut u64,
    weight_out: *mut f64,
) {
    let g = an_p.saturating_sub(ndpages as u64).max(1);
    let from = c.saturating_mul(an_v) / g;
    let to = c.saturating_add(1).saturating_mul(an_v) / g;
    let (cur, end, weight) = if to <= from {
        (from, from, 1.0)
    } else if an_m == an_p {
        (from, to, 1.0)
    } else {
        let pick = from + c.wrapping_mul(2_654_435_761) % (to - from);
        (pick, pick + 1, (to - from) as f64)
    };
    // SAFETY: output pointers are writable.
    unsafe {
        *cur_out = cur;
        *end_out = end;
        *weight_out = weight;
    }
}

/// Builds the Fibonacci-hashed thinning bitmask for an ANALYZE group vblock.
///
/// # Safety
/// `mask_out` must hold `(max_off + 63) / 64` `u64` words.
pub(crate) unsafe fn sift_rs_f1_analyze_thin_mask(
    vblock: u32,
    keep: u32,
    max_off: u32,
    mask_out: *mut u64,
) {
    let nwords = (max_off as usize).div_ceil(64);
    // SAFETY: `mask_out` holds `nwords` `u64` words.
    let mask = unsafe { slice::from_raw_parts_mut(mask_out, nwords) };
    mask.fill(0);
    let k = keep.max(1) as u64;
    let vb = vblock as u64;
    for o in 0..(max_off as usize) {
        let mix = ((o as u64 + 1).wrapping_mul(2_654_435_761))
            .wrapping_add(vb.wrapping_mul(40_503))
            .wrapping_mul(SIFT_FIB64);
        if (mix >> 40).is_multiple_of(k) {
            mask[o / 64] |= 1u64 << (o % 64);
        }
    }
}

/// Counts set bits in `offmask[0..4]` using scalar popcount.
///
/// # Safety
/// `offmask` must hold 4 `u64` words.
pub(crate) unsafe fn sift_rs_f1_offmask_popcount(offmask: *const u64) -> i32 {
    // SAFETY: `offmask` has 4 words.
    let m = unsafe { slice::from_raw_parts(offmask, SIFT_OFFMASK_WORDS) };
    let mut sum = 0u32;
    for &w in m {
        sum += popcnt_u64(w);
    }
    sum as i32
}

/// Clears `deleted[0..4]` bits from `offmask[0..4]` and returns remaining popcount.
///
/// # Safety
/// Both pointers must hold 4 `u64` words.
pub(crate) unsafe fn sift_rs_f1_offmask_andnot_count(
    offmask: *mut u64,
    deleted: *const u64,
) -> i32 {
    // SAFETY: both slices have 4 words.
    let m = unsafe { slice::from_raw_parts_mut(offmask, SIFT_OFFMASK_WORDS) };
    // SAFETY: `deleted` is valid and readable for the slice length.
    let d = unsafe { slice::from_raw_parts(deleted, SIFT_OFFMASK_WORDS) };
    let mut left = 0u32;
    for i in 0..SIFT_OFFMASK_WORDS {
        m[i] &= !d[i];
        left += popcnt_u64(m[i]);
    }
    left as i32
}

/// Tests whether a HOT chain starting at `first` is dead for every snapshot (`index_delete_tuples`).
///
/// # Safety
/// `rel`, `st`, `first`, and `xid_out` must be valid pointers.
pub(crate) unsafe fn sift_rs_f1_fetch_chain_dead(
    rel: *mut c_void,
    st: *const c_void,
    first: *const CSiftTblDel,
    xid_out: *mut u32,
) -> bool {
    // SAFETY: `first` is valid.
    let mut del = unsafe { *first };
    let mut latest = 0u32;
    loop {
        let gone = (del.state == DelState::Deleted as i32 || del.state == DelState::Updated as i32)
            // SAFETY: checks removability via PG global vis horizon.
            && unsafe { sift_tbl_xid_removable(rel, del.xid) };
        if !gone {
            // SAFETY: `xid_out` is writable.
            unsafe { *xid_out = latest };
            return false;
        }
        // SAFETY: compares PG transaction IDs.
        if latest == 0 || unsafe { sift_t1_xid_follows(del.xid, latest) } {
            latest = del.xid;
        }
        if !del.hot {
            // SAFETY: `xid_out` is writable.
            unsafe { *xid_out = latest };
            return true;
        }
        let succ = del.succ;
        // SAFETY: queries deletion state of next HOT link.
        unsafe { sift_tbl_del_state(st, succ, &mut del) };
    }
}

/// Computes `BuildVerdict` for `sift_tbl_index_build_range_scan` (`analyze.c`).
///
/// # Safety
/// `rel`, `st`, `rv`, `verdict_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f1_build_verdict(
    rel: *mut c_void,
    st: *const c_void,
    rv: *const CSiftTblRowVer,
    oldest: u32,
    anyvisible: bool,
    mvcc: bool,
    snap: *mut c_void,
    verdict_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `rv` and `verdict_out` are valid.
    let r = unsafe { &*rv };
    let verdict = if mvcc {
        // SAFETY: checks MVCC visibility.
        if unsafe { sift_tbl_visible(rel, st, snap, rv) } {
            BUILD_LIVE
        } else {
            BUILD_SKIP
        }
    } else {
        let mut skip = false;
        if r.xmin >= FIRST_NORMAL_XID {
            if (r.flags & SIFT_TBL_REC_DEAD) != 0 {
                skip = true;
            } else {
                // SAFETY: checks transaction commit/current status.
                let is_cur = unsafe { sift_t1_xid_is_current(r.xmin) };
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_t1_xid_did_commit`.
                let committed = is_cur || unsafe { sift_t1_xid_did_commit(r.xmin) };
                if !committed {
                    // SAFETY: checks whether xid is still running.
                    if unsafe { sift_t1_xid_in_progress(r.xmin) } {
                        if anyvisible {
                            // SAFETY: `verdict_out` is writable.
                            unsafe { *verdict_out = BUILD_LIVE };
                            return SiftStatus::Ok;
                        }
                        // SAFETY: guarded `XactLockTableWait` hook catches PG errors.
                        st_try!(unsafe { sift_t1_xact_wait_try(rel, r.xmin, err) });
                        // SAFETY: re-checks commit after wait.
                        if !unsafe { sift_t1_xid_did_commit(r.xmin) } {
                            skip = true;
                        }
                    } else {
                        skip = true;
                    }
                }
            }
        }
        if skip {
            BUILD_SKIP
        } else {
            let mut del = CSiftTblDel::default();
            // SAFETY: queries deletion state.
            unsafe { sift_tbl_del_state(st, r.key, &mut del) };
            if del.state == DelState::None as i32 || del.state == DelState::InProgress as i32 {
                BUILD_LIVE
            } else if del.state == DelState::Self_ as i32 {
                BUILD_RECENTLY_DEAD
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_t1_xid_precedes`.
            } else if unsafe { sift_t1_xid_precedes(del.xid, oldest) } {
                BUILD_SKIP
            } else {
                BUILD_RECENTLY_DEAD
            }
        }
    };
    // SAFETY: `verdict_out` is writable.
    unsafe { *verdict_out = verdict };
    SiftStatus::Ok
}

/// Binary searches `tids[0..n]` for the first entry with `block >= vblock` (`gscan/cache.c`).
///
/// # Safety
/// `tids` must hold `n` sorted `ItemPointerData` entries.
pub(crate) unsafe fn sift_rs_f1_gscan_block_start(
    tids: *const CItemPointer,
    n: u32,
    vblock: u32,
) -> u32 {
    if n == 0 || tids.is_null() {
        return 0;
    }
    // SAFETY: `tids` has `n` valid entries.
    let sl = unsafe { slice::from_raw_parts(tids, n as usize) };
    let mut lo = 0usize;
    let mut hi = sl.len();
    while lo < hi {
        let mid = (lo + hi) / 2;
        if sl[mid].block() < vblock {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo as u32
}

/// Scans an exception payload blob `(u16 attno, u32 len, bytes)*` for `attno` (`gscan/row.c`).
///
/// # Safety
/// `base` holds `total_len` bytes; `ptr_out` and `len_out` are writable.
pub(crate) unsafe fn sift_rs_f1_gscan_exc_find(
    base: *const u8,
    total_len: u32,
    attno: i32,
    ptr_out: *mut *const u8,
    len_out: *mut u32,
) -> bool {
    if base.is_null() || total_len < 6 {
        return false;
    }
    // SAFETY: `base` points to `total_len` readable bytes.
    let buf = unsafe { slice::from_raw_parts(base, total_len as usize) };
    let mut off = 0usize;
    while off + 6 <= buf.len() {
        let a = u16::from_ne_bytes([buf[off], buf[off + 1]]);
        let l = u32::from_ne_bytes([buf[off + 2], buf[off + 3], buf[off + 4], buf[off + 5]]);
        off += 6;
        let len = l as usize;
        if off + len > buf.len() {
            return false;
        }
        if a as i32 == attno {
            // SAFETY: outputs are writable and `base.add(off)` is in-bounds.
            unsafe {
                *ptr_out = base.add(off);
                *len_out = l;
            }
            return true;
        }
        off += len;
    }
    false
}

/// Computes `win_rows` for a group scan (`gscan/gscan.c`).
pub(crate) fn sift_rs_f1_gscan_win_rows(point: bool, work_mem_bytes: u64, natts: i32) -> u32 {
    if point {
        return WIN_MIN_ROWS;
    }
    let cols = natts.max(1) as u64;
    let raw = work_mem_bytes / WIN_SHARE / WIN_ROW_BYTES / cols;
    let clamped = raw
        .max(WIN_MIN_ROWS as u64)
        .min(SIFT_COL_UNIT_MAX_ROWS as u64) as u32;
    clamped & !63u32
}

/// Computes the next write-buffer window boundary for `reader.c` (`wbuf_window`).
///
/// # Safety
/// `spans` holds `nwbuf` elements (when `nwbuf > 0`).
pub(crate) unsafe fn sift_rs_f1_reader_wbuf_window(
    spans: *const CSiftWbufSpan,
    nwbuf: i32,
    sb: u32,
    range_hi: u32,
    sb_pages: u64,
) -> u32 {
    let n = nwbuf.max(0) as usize;
    let sl = if n > 0 {
        // SAFETY: `spans` holds `n` entries.
        unsafe { slice::from_raw_parts(spans, n) }
    } else {
        &[]
    };
    let mut next = range_hi;
    let sb64 = sb as u64;
    let sbp = sb_pages.max(1);
    for sp in sl {
        if sp.count == 0 {
            continue;
        }
        let first = sp.vbase / sbp;
        let last = (sp.vbase + sp.count as u64 - 1) / sbp;
        if sb64 >= first && sb64 <= last {
            return range_hi.min(sb.saturating_add(1));
        }
        if first > sb64 {
            next = next.min(first as u32);
        }
    }
    next
}

/// Checks whether superblock `sb` overlaps any non-empty write-buffer span (`wbuf_has`).
///
/// # Safety
/// `spans` holds `nwbuf` elements (when `nwbuf > 0`).
pub(crate) unsafe fn sift_rs_f1_reader_wbuf_has(
    spans: *const CSiftWbufSpan,
    nwbuf: i32,
    sb: u32,
    sb_pages: u64,
) -> bool {
    let n = nwbuf.max(0) as usize;
    let sl = if n > 0 {
        // SAFETY: `spans` holds `n` entries.
        unsafe { slice::from_raw_parts(spans, n) }
    } else {
        &[]
    };
    let sb64 = sb as u64;
    let sbp = sb_pages.max(1);
    for sp in sl {
        if sp.count == 0 {
            continue;
        }
        let first = sp.vbase / sbp;
        let last = (sp.vbase + sp.count as u64 - 1) / sbp;
        if sb64 >= first && sb64 <= last {
            return true;
        }
    }
    false
}

/// Computes `exact_share` for `sift_f1_tbl_stats` (`reader_meta.c`).
///
/// # Safety
/// `vcaps` holds `nwbuf` elements (when `nwbuf > 0`).
pub(crate) unsafe fn sift_rs_f1_reader_exact_share(
    vcaps: *const u32,
    nwbuf: i32,
    dead: f64,
    nsb: f64,
    sb_pages: u64,
) -> f64 {
    let n = nwbuf.max(0) as usize;
    let sl = if n > 0 {
        // SAFETY: `vcaps` has `n` entries.
        unsafe { slice::from_raw_parts(vcaps, n) }
    } else {
        &[]
    };
    let sbp = sb_pages.max(1) as f64;
    let mut wbuf = 0.0f64;
    for &vc in sl {
        wbuf += (vc as f64 / sbp).ceil();
    }
    let dirty = wbuf + nsb * (1.0 - (-dead / nsb).exp());
    (1.0 - dirty / nsb).max(0.0)
}

/// Opaque Rust wide-leaf image dictionary builder (`reader_read.c`).
#[derive(Debug)]
pub struct RsWideDict {
    limit: usize,
    map: HashMap<Vec<u8>, u32>,
    offsets: Vec<u32>,
    bytes: Vec<u8>,
}

/// Creates a new wide-leaf dictionary builder.
pub(crate) fn sift_rs_f1_wide_dict_new(limit: usize) -> *mut RsWideDict {
    Box::into_raw(Box::new(RsWideDict {
        limit,
        map: HashMap::with_capacity(64),
        offsets: vec![0u32],
        bytes: Vec::with_capacity(4096),
    }))
}

/// Interns one datum image into `dict`, padding each entry to 8-byte alignment.
///
/// # Safety
/// `dict`, `img`, `code_out`, `col_name`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f1_wide_dict_intern(
    dict: *mut RsWideDict,
    img: *const u8,
    len: u32,
    col_name: *const c_char,
    code_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `dict` and `img` are valid.
    let d = unsafe { &mut *dict };
    let data = if len == 0 {
        &[]
    } else {
        // SAFETY: `img` is valid and readable for the slice length.
        unsafe { slice::from_raw_parts(img, len as usize) }
    };
    if let Some(&code) = d.map.get(data) {
        // SAFETY: `code_out` is writable.
        unsafe { *code_out = code };
        return SiftStatus::Ok;
    }
    let aligned = (data.len().max(1) + 7) & !7;
    let end = d.bytes.len().saturating_add(aligned);
    if end > d.limit {
        let col = if col_name.is_null() {
            "?"
        } else {
            // SAFETY: `col_name` is a NUL-terminated PG attribute name.
            unsafe { core::ffi::CStr::from_ptr(col_name) }
                .to_str()
                .unwrap_or("?")
        };
        let e = limit_err(
            format!(
                "the distinct values of column \"{col}\" in the rows of one unit take more than {} bytes",
                d.limit
            ),
            "",
            format!(
                "A unit holds up to {SIFT_COL_UNIT_MAX_ROWS} rows: values of a wide column that are that large and distinct cannot be read together."
            ),
        );
        return ffi_guard!(err, { Err(e) });
    }
    let code = (d.offsets.len() - 1) as u32;
    d.bytes.extend_from_slice(data);
    d.bytes.resize(end, 0);
    d.offsets.push(end as u32);
    d.map.insert(data.to_vec(), code);
    // SAFETY: `code_out` is writable.
    unsafe { *code_out = code };
    SiftStatus::Ok
}

/// Returns sizes and pointers of the built wide dictionary before C copies them into `wcxt`.
///
/// # Safety
/// `dict` and all output pointers must be valid.
pub(crate) unsafe fn sift_rs_f1_wide_dict_view(
    dict: *const RsWideDict,
    nd_out: *mut u32,
    off_ptr_out: *mut *const u32,
    bytes_ptr_out: *mut *const u8,
    nbytes_out: *mut usize,
) {
    // SAFETY: `dict` and outputs are valid.
    let d = unsafe { &*dict };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `is_empty`, `null`.
    unsafe {
        *nd_out = (d.offsets.len() - 1) as u32;
        *off_ptr_out = d.offsets.as_ptr();
        *bytes_ptr_out = if d.bytes.is_empty() {
            ptr::null()
        } else {
            d.bytes.as_ptr()
        };
        *nbytes_out = d.bytes.len();
    }
}

/// Drops a `RsWideDict` built by `sift_rs_f1_wide_dict_new`.
///
/// # Safety
/// `dict` must be null or returned by `sift_rs_f1_wide_dict_new`.
pub(crate) unsafe fn sift_rs_f1_wide_dict_drop(dict: *mut RsWideDict) {
    if !dict.is_null() {
        // SAFETY: `dict` was allocated with `Box::into_raw`.
        drop(unsafe { Box::from_raw(dict) });
    }
}
