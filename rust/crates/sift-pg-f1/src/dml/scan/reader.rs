use crate::abi::consts::SIFT_TBL_REC_DEAD;
use crate::dml::mvcc::{
    CSiftTblDel, CSiftTblRowVer, sift_tbl_del_state, sift_tbl_visible, sift_tbl_xid_removable,
};
use sift_abi::HostRel;
use sift_abi::pg::FIRST_NORMAL_XID;
use sift_table_f1::mvcc::DelState;
const WIN_MIN_ROWS: u32 = 256;
const WIN_SHARE: u64 = 2;
const WIN_ROW_BYTES: u64 = 24;
pub(crate) use crate::consts::SIFT_COL_UNIT_MAX_ROWS;
use crate::dml::leaf::{
    t1_xact_wait_try as sift_t1_xact_wait_try, t1_xid_did_commit as sift_t1_xid_did_commit,
    t1_xid_follows as sift_t1_xid_follows, t1_xid_in_progress as sift_t1_xid_in_progress,
    t1_xid_is_current as sift_t1_xid_is_current, t1_xid_precedes as sift_t1_xid_precedes,
};
pub use crate::table::lock::row::CItemPointer;
pub use sift_f1_store::dml_scan_reader_abi_types::{
    BUILD_LIVE, BUILD_RECENTLY_DEAD, BUILD_SKIP, CSiftTblCursor, CSiftTblScanSeg,
};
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
    loop {
        if ordinal >= c.first || c.index <= 0 {
            break;
        }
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
    let vb = vblock as u64;
    segs.binary_search_by(|seg| {
        if vb < seg.vbase {
            core::cmp::Ordering::Greater
        } else if vb >= seg.vbase + seg.vcap as u64 {
            core::cmp::Ordering::Less
        } else {
            core::cmp::Ordering::Equal
        }
    })
    .map_or(-1, |mid| mid as i32)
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
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_f1_analyze_group_block(
    an_p: u64,
    ndpages: u32,
    an_m: u64,
    an_v: u64,
    c: u64,
    cur_out: &mut u64,
    end_out: &mut u64,
    weight_out: &mut f64,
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_build_verdict(
    rel: *mut HostRel,
    st: *const sift_abi::HostTableState,
    rv: *const CSiftTblRowVer,
    oldest: u32,
    anyvisible: bool,
    mvcc: bool,
    snap: *mut sift_abi::HostSnap,
) -> Result<i32, sift_host::SiftError> {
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
                                return Ok(BUILD_LIVE);
                            }
                            sift_pg_base::guard::call_host(|eb| {
                                sift_t1_xact_wait_try(rel, r.xmin, eb)
                            })?;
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
        Ok(verdict)
    }
}
pub(crate) fn sift_rs_f1_gscan_block_start(tids: &[CItemPointer], n: u32, vblock: u32) -> u32 {
    if n == 0 || tids.is_empty() {
        return 0;
    }
    tids.partition_point(|t| t.block() < vblock) as u32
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
