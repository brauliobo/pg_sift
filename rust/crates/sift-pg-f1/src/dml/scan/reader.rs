use crate::abi::consts::SIFT_TBL_REC_DEAD;
use crate::common::limit_err;
use crate::dml::mvcc::{
    CSiftTblDel, CSiftTblRowVer, sift_tbl_del_state, sift_tbl_visible, sift_tbl_xid_removable,
};
use core::ffi::c_char;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::hash::SIFT_FIB64;
use sift_abi::pg::FIRST_NORMAL_XID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_table_f1::mvcc::DelState;
use std::collections::HashMap;
const ANALYZE_ROWS_PER_TARGET: f64 = 4.0;
const WIN_MIN_ROWS: u32 = 256;
const WIN_SHARE: u64 = 2;
const WIN_ROW_BYTES: u64 = 24;
pub(crate) use crate::consts::SIFT_COL_UNIT_MAX_ROWS;
pub const BUILD_SKIP: i32 = 0;
pub const BUILD_LIVE: i32 = 1;
pub const BUILD_RECENTLY_DEAD: i32 = 2;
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
pub use crate::table::lock::row::CItemPointer;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWbufSpan {
    pub vbase: u64,
    pub count: u32,
    pub _pad: u32,
}
use crate::dml::leaf::{
    t1_xact_wait_try as sift_t1_xact_wait_try, t1_xid_did_commit as sift_t1_xid_did_commit,
    t1_xid_follows as sift_t1_xid_follows, t1_xid_in_progress as sift_t1_xid_in_progress,
    t1_xid_is_current as sift_t1_xid_is_current, t1_xid_precedes as sift_t1_xid_precedes,
};
#[inline]
fn popcnt_u64(mut x: u64) -> u32 {
    x = x - ((x >> 1) & 0x5555_5555_5555_5555);
    x = (x & 0x3333_3333_3333_3333) + ((x >> 2) & 0x3333_3333_3333_3333);
    x = (x + (x >> 4)) & 0x0F0F_0F0F_0F0F_0F0F;
    ((x.wrapping_mul(0x0101_0101_0101_0101)) >> 56) as u32
}
pub(crate) unsafe fn sift_rs_f1_scan_resolve_ordinal(
    segs: &[CSiftTblScanSeg],
    nseg: i32,
    cursor: *mut CSiftTblCursor,
    ordinal: u32,
    seg_idx_out: &mut i32,
    page_idx_out: &mut u32,
) -> bool {
    if nseg <= 0 || segs.is_empty() {
        return false;
    }
    let (seg_slice, c) = unsafe { (segs, &mut *cursor) };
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
    *seg_idx_out = c.index;
    *page_idx_out = ordinal - c.first;
    true
}
pub(crate) fn sift_rs_f1_scan_find_vblock_seg(
    segs: &[CSiftTblScanSeg],
    nseg: i32,
    vblock: u32,
) -> i32 {
    if nseg <= 0 || segs.is_empty() {
        return -1;
    }
    let seg_slice = segs;
    let (vb, mut lo) = (vblock as u64, 0usize);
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
pub(crate) struct SiftRsF1AnalyzePlanArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) segs: *const CSiftTblScanSeg,
    pub(crate) nseg: i32,
    pub(crate) next_vblock: u64,
    pub(crate) ndocs: u64,
    pub(crate) stat_target: i32,
    pub(crate) ranges_out: &'a0 mut [u64],
    pub(crate) nranges_out: &'a1 mut i32,
    pub(crate) total_v_out: &'a2 mut u64,
    pub(crate) keep_out: &'a3 mut u32,
}
pub(crate) unsafe fn sift_rs_f1_analyze_plan(
    SiftRsF1AnalyzePlanArgs {
        segs,
        nseg,
        next_vblock,
        ndocs,
        stat_target,
        ranges_out,
        nranges_out,
        total_v_out,
        keep_out,
    }: SiftRsF1AnalyzePlanArgs<'_, '_, '_, '_>,
) {
    unsafe {
        let n = nseg.max(0) as usize;
        let seg_slice = if n > 0 {
            slice::from_raw_parts(segs, n)
        } else {
            &[]
        };
        let ranges = ranges_out;
        let (mut at, mut nranges, mut total_v) = (0u64, 0usize, 0u64);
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
        *nranges_out = nranges as i32;
        *total_v_out = total_v;
        *keep_out = keep.max(1) as u32;
    }
}
pub(crate) fn sift_rs_f1_analyze_group_vblock(
    ranges: &[u64],
    nranges: i32,
    mut n: u64,
    vblock_out: &mut u32,
) -> bool {
    if nranges <= 0 || ranges.is_empty() {
        return false;
    }
    let sl = ranges;
    for i in 0..(nranges as usize) {
        let len = sl[2 * i + 1] - sl[2 * i];
        if n < len {
            *vblock_out = (sl[2 * i] + n) as u32;
            return true;
        }
        n -= len;
    }
    false
}
pub(crate) struct SiftRsF1AnalyzeGroupBlockArgs<'a0, 'a1, 'a2> {
    pub(crate) an_p: u64,
    pub(crate) ndpages: u32,
    pub(crate) an_m: u64,
    pub(crate) an_v: u64,
    pub(crate) c: u64,
    pub(crate) cur_out: &'a0 mut u64,
    pub(crate) end_out: &'a1 mut u64,
    pub(crate) weight_out: &'a2 mut f64,
}
pub(crate) fn sift_rs_f1_analyze_group_block(
    SiftRsF1AnalyzeGroupBlockArgs {
        an_p,
        ndpages,
        an_m,
        an_v,
        c,
        cur_out,
        end_out,
        weight_out,
    }: SiftRsF1AnalyzeGroupBlockArgs<'_, '_, '_>,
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
    *cur_out = cur;
    *end_out = end;
    *weight_out = weight;
}
pub(crate) unsafe fn sift_rs_f1_analyze_thin_mask(
    vblock: u32,
    keep: u32,
    max_off: u32,
    mask_out: *mut u64,
) {
    let nwords = (max_off as usize).div_ceil(64);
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
pub(crate) unsafe fn sift_rs_f1_offmask_popcount(offmask: *const u64) -> i32 {
    let m = unsafe { slice::from_raw_parts(offmask, SIFT_OFFMASK_WORDS) };
    let mut sum = 0u32;
    for &w in m {
        sum += popcnt_u64(w);
    }
    sum as i32
}
pub(crate) unsafe fn sift_rs_f1_offmask_andnot_count(
    offmask: *mut u64,
    deleted: *const u64,
) -> i32 {
    let (m, d) = unsafe {
        (
            slice::from_raw_parts_mut(offmask, SIFT_OFFMASK_WORDS),
            slice::from_raw_parts(deleted, SIFT_OFFMASK_WORDS),
        )
    };
    let mut left = 0u32;
    for i in 0..SIFT_OFFMASK_WORDS {
        m[i] &= !d[i];
        left += popcnt_u64(m[i]);
    }
    left as i32
}
pub(crate) unsafe fn sift_rs_f1_fetch_chain_dead(
    rel: *mut HostRel,
    st: *const sift_abi::HostTableState,
    first: &CSiftTblDel,
    xid_out: &mut u32,
) -> bool {
    unsafe {
        let (mut del, mut latest) = (*first, 0u32);
        loop {
            let gone = (del.state == DelState::Deleted as i32
                || del.state == DelState::Updated as i32)
                && sift_tbl_xid_removable(rel, del.xid);
            if !gone {
                *xid_out = latest;
                return false;
            }
            if latest == 0 || sift_t1_xid_follows(del.xid, latest) {
                latest = del.xid;
            }
            if !del.hot {
                *xid_out = latest;
                return true;
            }
            let succ = del.succ;
            sift_tbl_del_state(st, succ, &mut del);
        }
    }
}
pub(crate) struct SiftRsF1BuildVerdictArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) st: *const sift_abi::HostTableState,
    pub(crate) rv: *const CSiftTblRowVer,
    pub(crate) oldest: u32,
    pub(crate) anyvisible: bool,
    pub(crate) mvcc: bool,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) verdict_out: *mut i32,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f1_build_verdict(
    SiftRsF1BuildVerdictArgs {
        rel,
        st,
        rv,
        oldest,
        anyvisible,
        mvcc,
        snap,
        verdict_out,
        err,
    }: SiftRsF1BuildVerdictArgs<'_>,
) -> SiftStatus {
    unsafe {
        let r = &*rv;
        let verdict = if mvcc {
            if sift_tbl_visible(rel, st, snap, rv) {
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
                    let is_cur = sift_t1_xid_is_current(r.xmin);
                    let committed = is_cur || sift_t1_xid_did_commit(r.xmin);
                    if !committed {
                        if sift_t1_xid_in_progress(r.xmin) {
                            if anyvisible {
                                *verdict_out = BUILD_LIVE;
                                return SiftStatus::Ok;
                            }
                            crate::try_status!(sift_t1_xact_wait_try(rel, r.xmin, err));
                            if !sift_t1_xid_did_commit(r.xmin) {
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
                sift_tbl_del_state(st, r.key, &mut del);
                if del.state == DelState::None as i32 || del.state == DelState::InProgress as i32 {
                    BUILD_LIVE
                } else if del.state == DelState::Self_ as i32 {
                    BUILD_RECENTLY_DEAD
                } else if sift_t1_xid_precedes(del.xid, oldest) {
                    BUILD_SKIP
                } else {
                    BUILD_RECENTLY_DEAD
                }
            }
        };
        *verdict_out = verdict;
        SiftStatus::Ok
    }
}
pub(crate) fn sift_rs_f1_gscan_block_start(tids: &[CItemPointer], n: u32, vblock: u32) -> u32 {
    if n == 0 || tids.is_empty() {
        return 0;
    }
    let sl = tids;
    let (mut lo, mut hi) = (0usize, sl.len());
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
pub(crate) unsafe fn sift_rs_f1_gscan_exc_find(
    base: *const u8,
    total_len: u32,
    attno: i32,
    ptr_out: &mut *const u8,
    len_out: &mut u32,
) -> bool {
    unsafe {
        if base.is_null() || total_len < 6 {
            return false;
        }
        let buf = slice::from_raw_parts(base, total_len as usize);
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
                *ptr_out = base.add(off);
                *len_out = l;
                return true;
            }
            off += len;
        }
        false
    }
}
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
pub(crate) unsafe fn sift_rs_f1_reader_wbuf_window(
    spans: *const CSiftWbufSpan,
    nwbuf: i32,
    sb: u32,
    range_hi: u32,
    sb_pages: u64,
) -> u32 {
    let n = nwbuf.max(0) as usize;
    let sl = if n > 0 {
        unsafe { slice::from_raw_parts(spans, n) }
    } else {
        &[]
    };
    let (mut next, sb64) = (range_hi, sb as u64);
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
pub(crate) unsafe fn sift_rs_f1_reader_wbuf_has(
    spans: *const CSiftWbufSpan,
    nwbuf: i32,
    sb: u32,
    sb_pages: u64,
) -> bool {
    let n = nwbuf.max(0) as usize;
    let sl = if n > 0 {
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
pub(crate) unsafe fn sift_rs_f1_reader_exact_share(
    vcaps: *const u32,
    nwbuf: i32,
    dead: f64,
    nsb: f64,
    sb_pages: u64,
) -> f64 {
    let n = nwbuf.max(0) as usize;
    let sl = if n > 0 {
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
#[derive(Debug)]
pub struct RsWideDict {
    limit: usize,
    map: HashMap<Vec<u8>, u32>,
    offsets: Vec<u32>,
    bytes: Vec<u8>,
}
pub(crate) fn sift_rs_f1_wide_dict_new(limit: usize) -> *mut RsWideDict {
    Box::into_raw(Box::new(RsWideDict {
        limit,
        map: HashMap::with_capacity(64),
        offsets: vec![0u32],
        bytes: Vec::with_capacity(4096),
    }))
}
pub(crate) unsafe fn sift_rs_f1_wide_dict_intern(
    d: &mut RsWideDict,
    img: *const u8,
    len: u32,
    col_name: *const c_char,
    code_out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let data = if len == 0 {
            &[]
        } else {
            slice::from_raw_parts(img, len as usize)
        };
        if let Some(&code) = d.map.get(data) {
            *code_out = code;
            return SiftStatus::Ok;
        }
        let aligned = (data.len().max(1) + 7) & !7;
        let end = d.bytes.len().saturating_add(aligned);
        if end > d.limit {
            let col = if col_name.is_null() {
                "?"
            } else {
                core::ffi::CStr::from_ptr(col_name).to_str().unwrap_or("?")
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
            return crate::guard::run_ffi(err, || Err(e));
        }
        let code = (d.offsets.len() - 1) as u32;
        d.bytes.extend_from_slice(data);
        d.bytes.resize(end, 0);
        d.offsets.push(end as u32);
        d.map.insert(data.to_vec(), code);
        *code_out = code;
        SiftStatus::Ok
    }
}
pub(crate) fn sift_rs_f1_wide_dict_view(
    d: &RsWideDict,
    nd_out: &mut u32,
    off_ptr_out: &mut *const u32,
    bytes_ptr_out: &mut *const u8,
    nbytes_out: &mut usize,
) {
    *nd_out = (d.offsets.len() - 1) as u32;
    *off_ptr_out = d.offsets.as_ptr();
    *bytes_ptr_out = if d.bytes.is_empty() {
        ptr::null()
    } else {
        d.bytes.as_ptr()
    };
    *nbytes_out = d.bytes.len();
}
pub(crate) unsafe fn sift_rs_f1_wide_dict_drop(dict: *mut RsWideDict) {
    if !dict.is_null() {
        drop(unsafe { Box::from_raw(dict) });
    }
}
