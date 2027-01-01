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
pub use sift_f1_store::dml_scan_reader_abi_types::{
    BUILD_LIVE, BUILD_RECENTLY_DEAD, BUILD_SKIP, CSiftTblCursor, CSiftTblScanSeg,
};
pub(super) fn resolve_ordinal<'a>(
    segs: &'a [CSiftTblScanSeg],
    c: &mut CSiftTblCursor,
    ordinal: u32,
) -> Option<(&'a CSiftTblScanSeg, u32)> {
    if segs.is_empty() {
        return None;
    }
    c.comparisons += 2;
    for seg in segs.get(..c.index as usize)?.iter().rev() {
        if ordinal >= c.first {
            break;
        }
        c.index -= 1;
        c.first = c.first.wrapping_sub(u32::from(seg.npages));
        c.transitions += 1;
        c.comparisons += 1;
    }
    for seg in &segs[c.index as usize..] {
        if ordinal < c.first + u32::from(seg.npages) {
            return Some((seg, ordinal - c.first));
        }
        c.first += u32::from(seg.npages);
        c.index += 1;
        c.transitions += 1;
        c.comparisons += 1;
    }
    None
}
pub(super) fn find_vblock(segs: &[CSiftTblScanSeg], vblock: u32) -> Option<&CSiftTblScanSeg> {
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
    .ok()
    .map(|i| &segs[i])
}
pub(super) fn group_vblock(ranges: &[[u64; 2]], mut n: u64) -> Option<u32> {
    for &[from, to] in ranges {
        let len = to - from;
        if n < len {
            return Some((from + n) as u32);
        }
        n -= len;
    }
    None
}
pub(super) fn group_block(an_p: u64, ndpages: u32, an_m: u64, an_v: u64, c: u64) -> (u64, u64, f64) {
    let g = an_p.saturating_sub(ndpages as u64).max(1);
    let from = c.saturating_mul(an_v) / g;
    let to = c.saturating_add(1).saturating_mul(an_v) / g;
    if to <= from {
        (from, from, 1.0)
    } else if an_m == an_p {
        (from, to, 1.0)
    } else {
        let pick = from + c.wrapping_mul(2_654_435_761) % (to - from);
        (pick, pick + 1, (to - from) as f64)
    }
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
            sift_pg_base::guard::call_host(|eb| sift_t1_xact_wait_try(table.host(), row.xmin, eb))?;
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
pub(crate) fn sift_rs_f1_gscan_win_rows(point: bool, work_mem_bytes: u64, natts: i32) -> u32 {
    if point {
        return WIN_MIN_ROWS;
    }
    let cols = natts.max(1) as u64;
    let raw = work_mem_bytes / WIN_SHARE / WIN_ROW_BYTES / cols;
    let clamped = raw.max(WIN_MIN_ROWS as u64).min(SIFT_COL_UNIT_MAX_ROWS as u64) as u32;
    clamped & !63u32
}
