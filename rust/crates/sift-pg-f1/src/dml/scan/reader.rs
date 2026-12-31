use crate::abi::consts::SIFT_TBL_REC_DEAD;
use crate::dml::fetch::BuildRules;
use crate::dml::mvcc::{CSiftTblRowVer, Deletion};
use crate::dml::open_table::F1Table;
use crate::xact;
use sift_abi::pg::FIRST_NORMAL_XID;
use sift_host::SiftError;
use sift_table_f1::mvcc::DelState;
const WIN_MIN_ROWS: u32 = 256;
const WIN_SHARE: u64 = 2;
const WIN_ROW_BYTES: u64 = 24;
pub(crate) use crate::consts::SIFT_COL_UNIT_MAX_ROWS;
use crate::dml::leaf::t1_xact_wait_try as sift_t1_xact_wait_try;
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
        c.first = c.first.wrapping_sub(seg_slice[c.index as usize].npages as u32);
        c.transitions += 1;
        c.comparisons += 1;
    }
    while (c.index as usize) < seg_slice.len() && ordinal >= c.first + seg_slice[c.index as usize].npages as u32 {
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
pub(crate) fn sift_rs_f1_scan_find_vblock_seg(segs: &[CSiftTblScanSeg], nseg: i32, vblock: u32) -> i32 {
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
pub(crate) fn sift_rs_f1_analyze_group_vblock(ranges: &[u64], nranges: i32, mut n: u64, vblock_out: &mut u32) -> bool {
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
/// The last transaction that ended a version, when nobody needs any version of the chain.
pub(crate) fn chain_dead(table: &mut F1Table<'_>, mut del: Deletion) -> Result<Option<u32>, SiftError> {
    let mut latest = 0;
    loop {
        if !del.removable(table.host())? {
            return Ok(None);
        }
        if latest == 0 || sift_abi::xid::xid_follows(del.xid, latest) {
            latest = del.xid;
        }
        let Some(succ) = del.hot_next() else {
            return Ok(Some(latest));
        };
        del = table.deletion(succ)?;
    }
}
/// What an index build makes of a row version.
pub(crate) fn build_verdict(
    table: &mut F1Table<'_>,
    row: &CSiftTblRowVer,
    rules: BuildRules<'_>,
) -> Result<i32, SiftError> {
    if let Some(snap) = rules.mvcc {
        return Ok(if table.sees(snap, row)? { BUILD_LIVE } else { BUILD_SKIP });
    }
    if row.xmin >= FIRST_NORMAL_XID {
        if (row.flags & SIFT_TBL_REC_DEAD) != 0 {
            return Ok(BUILD_SKIP);
        }
        if !xact::is_own(row.xmin) && !xact::did_commit(row.xmin)? {
            if !xact::in_progress(row.xmin)? {
                return Ok(BUILD_SKIP);
            }
            if rules.any_visible {
                return Ok(BUILD_LIVE);
            }
            sift_pg_base::guard::call_host(|eb| sift_t1_xact_wait_try(table.rel(), row.xmin, eb))?;
            if !xact::did_commit(row.xmin)? {
                return Ok(BUILD_SKIP);
            }
        }
    }
    let del = table.deletion(row.key)?;
    Ok(match del.state {
        DelState::None | DelState::InProgress => BUILD_LIVE,
        DelState::Self_ => BUILD_RECENTLY_DEAD,
        DelState::Deleted | DelState::Updated if sift_abi::xid::xid_precedes(del.xid, rules.oldest) => BUILD_SKIP,
        DelState::Deleted | DelState::Updated => BUILD_RECENTLY_DEAD,
    })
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
    let clamped = raw.max(WIN_MIN_ROWS as u64).min(SIFT_COL_UNIT_MAX_ROWS as u64) as u32;
    clamped & !63u32
}
