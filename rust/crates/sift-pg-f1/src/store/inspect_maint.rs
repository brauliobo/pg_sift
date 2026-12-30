use crate::store::host::{InspectRuntime, StoreCatalog, StoreColumn, StoreLock};
use crate::store::inspect_ops::status_put;
use crate::store::space_relocation::prelude::*;
use crate::store::space_relocation::{
    CApiSpace, CSiftIndexStats, CSiftTblMaintain, InspectRelation, SIFT_API_BM25, SIFT_API_COL,
    SIFT_API_TABLE, SIFT_JOB_PROMOTE, SIFT_META_LONG_WORDS, SIFT_META_QUARANTINED, ST_DATA_BYTES,
    ST_L0_PARTS, ST_L0_SLABS, ST_L1_PARTS, ST_LAST_MAINT_AT, ST_MAINT_DUE, ST_META_BYTES,
    ST_UTIL_PCT, STATUS_GRANULES_COLUMN, STATUS_MAINT_FAILURES_COLUMN, STORE_JOB_MERGE,
    STORE_JOB_REWRITE, StoreMaintenanceResult, StoreStatusRow, cut_say_relocated_rs,
    cut_say_truncated_rs,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg_leaf;
pub(crate) unsafe fn insp_fill_f1_rs(
    row_p: *mut StoreStatusRow,
    r: *const InspectRelation,
    sp_p: *const CApiSpace,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (row, sp) = (&mut *row_p, &*sp_p);
        let (rel, am) = ((*r).rel, (*r).am);
        let table = am == SIFT_API_TABLE;
        let (mut sum, mut granules) = (CF1DirSummary::default(), 0i64);
        let last_maint;
        if !table && sp.has_dir_summary {
            sum.l0_open = sp.l0_open;
            sum.l0_sealed = sp.l0_sealed;
            sum.l1_parts = sp.l1_parts;
            sum.maint_failures = sp.maint_failures;
            granules = sp.granules;
            last_maint = sp.last_maint_at;
        } else {
            let dir = if table {
                let mut da = pg_leaf!(InspectRuntime; n0: 19);
                da.p0 = sift_tbl_rel(rel);
                da.read();
                da.p1.cast::<CSiftDirSnapshot>()
            } else {
                let mut s = ptr::null_mut();
                crate::try_status!(dir_read_rs(rel, true, ptr::null(), &mut s, err));
                s
            };
            let d = &*dir;
            sift_rs_f1_inspect_dir_summary(d.segs_ptr(), d.nsegs, d.meta_u32(20), table, &mut sum);
            last_maint = if table {
                0
            } else {
                i64::from_ne_bytes(d.meta[672..680].try_into().unwrap_or([0; 8]))
            };
            if am == SIFT_API_COL {
                granules = sift_cseg_dir_units(dir.cast()) as i64;
            }
            if !table {
                sift_dir_free(dir);
            }
        }
        let (mut size, mut meta_b, mut used_b) = (0i64, 0i64, 0i64);
        sift_rs_f1_inspect_status_bytes(
            sp.relation_blocks,
            sp.free_blocks,
            sp.bytes,
            &mut size,
            &mut meta_b,
            &mut used_b,
        );
        status_put(row, ST_DATA_BYTES, sp.bytes as u64);
        status_put(row, ST_META_BYTES, meta_b as u64);
        let mut pa =
            pg_leaf!(StoreColumn; n0: 2, p0: row_p, i0: ST_UTIL_PCT as i64, i1: used_b, i2: size);
        crate::try_status!(pa.call(err));
        status_put(row, ST_L0_SLABS, sum.l0_open as u64);
        status_put(row, ST_L0_PARTS, sum.l0_sealed as u64);
        status_put(row, ST_L1_PARTS, sum.l1_parts as u64);
        if am == SIFT_API_COL {
            status_put(row, STATUS_GRANULES_COLUMN, granules as u64);
        }
        if sum.l0_sealed > 0 {
            let mut ta = pg_leaf!(StoreColumn; n0: 0, p0: c"slab_flush".as_ptr().cast_mut());
            crate::try_status!(ta.call(err));
            status_put(row, ST_MAINT_DUE, ta.u0);
        }
        status_put(
            row,
            STATUS_MAINT_FAILURES_COLUMN,
            u64::from(sum.maint_failures),
        );
        if !table && last_maint != 0 {
            status_put(row, ST_LAST_MAINT_AT, last_maint as u64);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn insp_maint_dir_rs(
    r: *const InspectRelation,
    res_p: *mut StoreMaintenanceResult,
    _force: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (rel, am) = ((*r).rel, (*r).am);
        let ops = sift_mops_of(rel);
        let mut oa = pg_leaf!(StoreColumn; n0: 3, p0: ops.cast_mut(), n2: rel_info(rel).oid);
        crate::try_status!(oa.call(err));
        let index = oa.p2;
        let start = GetCurrentTimestamp();
        let mut job = SIFT_JOB_PROMOTE;
        let res = &mut *res_p;
        let mut nb_before = 0u32;
        let st = rel_nblocks(index.cast(), &mut nb_before, err);
        if !st.is_ok() {
            let mut ca = pg_leaf!(StoreCatalog; n0: 13, p0: index, i0: PG_ROW_EXCLUSIVE_LOCK);
            let _ = ca.call(err);
            return st;
        }
        res.blocks_before = i64::from(nb_before);
        let close_idx = |eb: *mut SiftErrBuf| {
            let mut ca = pg_leaf!(StoreCatalog; n0: 13, p0: index, i0: PG_ROW_EXCLUSIVE_LOCK);
            let _ = ca.call(eb);
        };
        let mut la = pg_leaf!(StoreColumn; n0: 4, p1: index, b0: false);
        let st = la.call(err);
        if !st.is_ok() {
            close_idx(err);
            return st;
        }
        if !la.b0 {
            res.busy = true;
        } else {
            let mut before = CSiftIndexStats::default();
            let mut after = CSiftIndexStats::default();
            let mut sa = pg_leaf!(StoreCatalog; n0: 6, p0: index, p2: ptr::from_mut(&mut before), b1: am == SIFT_API_BM25);
            let fail_unlock = |err: *mut SiftErrBuf, st: SiftStatus| {
                sift_maint_unlock(index.cast());
                close_idx(err);
                st
            };
            let st = sa.call(err);
            if !st.is_ok() {
                return fail_unlock(err, st);
            }
            let mut rda = pg_leaf!(StoreColumn; n0: 5, p0: ops.cast_mut(), p1: index);
            let st = rda.call(err);
            if !st.is_ok() {
                return fail_unlock(err, st);
            }
            if rda.b0 {
                sift_maint_unlock(index.cast());
                let rewritten = sift_mops_rewrite_ex(ops.cast(), index.cast(), &mut res.promoted);
                res.merged = rewritten.max(0);
                job = STORE_JOB_REWRITE as i32;
            } else {
                res.promoted = promote_locked(ops.cast(), index.cast(), true, true);
                loop {
                    let mut ma = pg_leaf!(StoreColumn; n0: 6, p0: ops.cast_mut(), p1: index);
                    let st = ma.call(err);
                    if !st.is_ok() {
                        sift_maint_unlock(index.cast());
                        close_idx(err);
                        return st;
                    }
                    if !ma.b0 {
                        break;
                    }
                    res.merged += 1;
                    let st = check_interrupts(err);
                    if !st.is_ok() {
                        sift_maint_unlock(index.cast());
                        close_idx(err);
                        return st;
                    }
                }
                sift_maint_unlock(index.cast());
                if res.merged > 0 {
                    job = STORE_JOB_MERGE as i32;
                }
            }
            let mut la2 = pg_leaf!(StoreColumn; n0: 4, p1: index, b0: true);
            let st = la2.call(err);
            if !st.is_ok() {
                close_idx(err);
                return st;
            }
            let mut rca = pg_leaf!(StoreColumn; n0: 7, p0: ops.cast_mut(), p1: index);
            let st = rca.call(err);
            sift_maint_unlock(index.cast());
            if !st.is_ok() {
                close_idx(err);
                return st;
            }
            let mut sa2 = pg_leaf!(StoreCatalog; n0: 6, p0: index, p2: ptr::from_mut(&mut after), b1: am == SIFT_API_BM25);
            let st = sa2.call(err);
            if !st.is_ok() {
                close_idx(err);
                return st;
            }
            res.dead_rows = (before.dead_rows - after.dead_rows).max(0);
            let mut wa = pg_leaf!(StoreColumn; n0: 8, p1: index, n2: job as u32, i0: start);
            let st = wa.call(err);
            if !st.is_ok() {
                close_idx(err);
                return st;
            }
        }
        let mut nb_after = 0u32;
        let st = rel_nblocks(index.cast(), &mut nb_after, err);
        if st.is_ok() {
            res.blocks_after = i64::from(nb_after);
        }
        close_idx(err);
        st
    }
}
pub(crate) unsafe fn insp_maint_tbl_rs(
    r: *const InspectRelation,
    res_p: *mut StoreMaintenanceResult,
    _force: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rel = (*r).rel;
        let relid = rel_info(rel).oid;
        let mut aa = pg_leaf!(StoreColumn; p1: rel, n3: 0, n2: 0, n1: 0, n0: 9);
        crate::try_status!(aa.call(err));
        let mut la =
            pg_leaf!(StoreLock; i0: PG_SHARE_UPDATE_EXCLUSIVE_LOCK, n3: 0, n2: 0, n1: relid, n0: 3);
        crate::try_status!(la.call(err));
        let mut t = CSiftTblMaintain::default();
        if la.b1 {
            let mut ma = pg_leaf!(StoreCatalog; n0: 11, p0: rel, p1: ptr::from_mut(&mut t), b0: false, b1: true);
            let st = ma.call(err);
            UnlockRelationOid(relid, PG_SHARE_UPDATE_EXCLUSIVE_LOCK as i32);
            sift_pg_base::try_status!(st);
        } else {
            t.busy = true;
        }
        let res = &mut *res_p;
        res.busy = t.busy;
        res.dead_rows = t.dead_rows;
        res.promoted = t.promoted;
        res.merged = t.merged;
        res.blocks_before = i64::from(t.blocks_before);
        res.blocks_after = i64::from(t.blocks_after);
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn insp_prog_rs(
    idx: *mut sift_abi::HostRel,
    promote: bool,
    out: &mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut s = ptr::null_mut();
    crate::try_status!(dir_read_rs(idx, true, ptr::null(), &mut s, err));
    unsafe {
        *out = sift_rs_f1_inspect_progress_total(
            opt_slice((*s).segs_ptr(), (*s).nsegs.max(0) as usize),
            (*s).nsegs,
            promote,
        );
        sift_dir_free(s);
    }
    SiftStatus::Ok
}
pub(crate) unsafe extern "C" fn stamp_q_cb(
    m: *mut sift_abi::handles::SiftMetaPageData,
    _d: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    _a: *mut c_void,
) {
    unsafe {
        let mp = m.cast::<crate::store::types::CSiftF1MetaPage>();
        let p = &raw mut (*mp).flags;
        ptr::write_unaligned(p, ptr::read_unaligned(p) | SIFT_META_QUARANTINED);
    }
}
pub(crate) fn insp_q_mark_rs(
    rel: *mut sift_abi::HostRel,
    already: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    if already {
        return SiftStatus::Ok;
    }
    let chg = CSiftDirChange {
        fn_cb: Some(stamp_q_cb),
        extra: INVALID_BUFFER,
        ..CSiftDirChange::default()
    };
    dir_update_rs(rel, &chg, err)
}
pub(crate) unsafe fn insp_long_words_rs(
    rel: *mut sift_abi::HostRel,
    out: &mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut s = ptr::null_mut();
    crate::try_status!(dir_read_rs(rel, true, ptr::null(), &mut s, err));
    unsafe {
        *out = i64::from(((*s).meta_u32(20) & SIFT_META_LONG_WORDS) != 0);
        sift_dir_free(s);
    }
    SiftStatus::Ok
}
pub fn sift_cut_say_truncated(
    rel: *mut sift_abi::HostRel,
    what: *const c_char,
    elevel: c_int,
    freed: u32,
    online: bool,
) {
    cut_say_truncated_rs(rel, what, elevel, freed, online);
}
pub fn sift_cut_say_relocated(rel: *mut sift_abi::HostRel, elevel: c_int, bytes: u64) {
    cut_say_relocated_rs(rel, elevel, bytes);
}
