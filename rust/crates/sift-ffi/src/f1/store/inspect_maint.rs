//! Split companion module for `core_f1_inspect_ops.rs`.

#[allow(unused_imports)]
use crate::f1::store::space_ops_ext::prelude::*;
#[allow(unused_imports)]
use crate::f1::store::space_ops_ext::{
    CMaintainResult, CPartRow, CSiftApiRel, CSiftApiSpace, CSiftF1VerifyOps, CSiftIndexStats,
    CSiftTblMaintain, CSpaceMove, CSpaceShift, CStatusRow, CUT_LOCK_NAP_MS, CUT_LOCK_WAIT_MS,
    PC_BYTES, PC_DEAD_ROWS, PC_EXTENTS, PC_GRANULES, PC_HAS_DV, PC_KIND, PC_LEVEL, PC_MAX_XID,
    PC_MIN_XID, PC_NCOLS, PC_PART_GEN, PC_PREAGG_BYTES, PC_ROWS, PC_UNFROZEN, SIFT_API_BM25,
    SIFT_API_COL, SIFT_API_TABLE, SIFT_BUDGET_MAINT_MEM, SIFT_CHAIN_BELOW_DEFER,
    SIFT_CHAIN_BELOW_FALLBACK, SIFT_CHECK_WHOLE, SIFT_JOB_MERGE, SIFT_JOB_PROMOTE,
    SIFT_JOB_REWRITE, SIFT_META_LONG_WORDS, SIFT_META_QUARANTINED, SIFT_SHRINK_LOCK,
    SIFT_SHRINK_OPEN, SIFT_SHRINK_SNAPSHOT, SIFT_SHRINK_STANDBY, SIFT_TBL_SEG_TOMB,
    SIFT_TBL_SEG_WBUF, SIFT_UX_QUANTITY, SKIP_FALLBACK, SKIP_LOCK, SKIP_SNAPSHOT, SKIP_STANDBY,
    ST_DATA_BYTES, ST_GRANULES, ST_L0_PARTS, ST_L0_SLABS, ST_L1_PARTS, ST_LAST_MAINT_AT,
    ST_MAINT_DUE, ST_MAINT_FAILURES, ST_META_BYTES, ST_NCOLS, ST_UTIL_PCT, ShrinkNote,
    SiftMaintSwitch, SpaceChainArg, SpaceShrinkArg, cut_lock_mode, cut_lock_try_rs,
    cut_say_relocated_rs, cut_say_skipped_rs, cut_say_truncated_rs, f1s_cut_lock_rs,
    f1s_lock_for_cut_rs, f1s_note_shrink_rs, f1s_online_fallback_possible,
    f1s_read_checked_page_rs, f1s_remap_page_rs, fmt_bytes_str, stamp_shrink_cb,
};
#[allow(unused_imports)]
use crate::f1::store::space_steps::{
    f1s_run_chain_step_rs, f1s_run_move_step_rs, f1s_run_shift_step_rs, f1s_run_shrink_step_rs,
    f1s_test_space_error_rs, run_step_pg_op, space_chain_rs, space_move_rs, space_shift_rs,
    space_shrink_rs, space_step_cb_dispatch, wt_publish_switch,
};

#[allow(unused_imports)]
use crate::f1::store::inspect_ops::{
    f1i_verify_run_rs, f1s_orphan_sweep_rs, insp_cb_dispatch, insp_parts_col_rs, insp_parts_tbl_rs,
    insp_seg_f1_rs, insp_space_dir_rs, insp_space_tbl_rs, part_begin, part_emit, part_set,
    status_put,
};

pub(crate) unsafe fn insp_fill_f1_rs(
    row_p: *mut CStatusRow,
    r: *const CSiftApiRel,
    sp_p: *const CSiftApiSpace,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let row = unsafe { &mut *row_p };
    let sp = unsafe { &*sp_p };
    let (rel, am) = unsafe { ((*r).rel, (*r).am) };
    let table = am == SIFT_API_TABLE;
    let mut sum = CF1DirSummary::default();
    let mut granules = 0i64;
    let mut last_maint = 0i64;
    if !table && sp.has_dir_summary {
        sum.l0_open = sp.l0_open;
        sum.l0_sealed = sp.l0_sealed;
        sum.l1_parts = sp.l1_parts;
        sum.maint_failures = sp.maint_failures;
        granules = sp.granules;
        last_maint = sp.last_maint_at;
    } else {
        let dir = if table {
            let mut da = SiftF1PgArgs::default();
            da.n[0] = 19;
            da.p[0] = unsafe { sift_tbl_rel(rel) };
            pg_query(7, &mut da);
            da.p[1].cast::<CSiftDirSnapshot>()
        } else {
            let mut s = ptr::null_mut();
            crate::r3_core_ffi::st_try!(dir_read_rs(rel, true, ptr::null(), &mut s, err));
            s
        };
        let d = unsafe { &*dir };
        unsafe {
            sift_rs_f1_inspect_dir_summary(d.segs_ptr(), d.nsegs, d.meta_u32(20), table, &mut sum)
        };
        last_maint = if table {
            0
        } else {
            i64::from_ne_bytes(d.meta[672..680].try_into().unwrap_or([0; 8]))
        };
        if am == SIFT_API_COL {
            granules = unsafe { sift_cseg_dir_units(dir.cast()) } as i64;
        }
        if !table {
            unsafe { sift_dir_free(dir) };
        }
    }
    let mut size = 0i64;
    let mut meta_b = 0i64;
    let mut used_b = 0i64;
    unsafe {
        sift_rs_f1_inspect_status_bytes(
            sp.relation_blocks,
            sp.free_blocks,
            sp.bytes,
            &mut size,
            &mut meta_b,
            &mut used_b,
        )
    };
    status_put(row, ST_DATA_BYTES, sp.bytes as u64);
    status_put(row, ST_META_BYTES, meta_b as u64);
    let mut pa = SiftF1PgArgs::default();
    pa.n[0] = 2;
    pa.p[0] = row_p.cast();
    pa.i[0] = ST_UTIL_PCT as i64;
    pa.i[1] = used_b;
    pa.i[2] = size;
    crate::r3_core_ffi::st_try!(pg_op(19, &mut pa, err));
    status_put(row, ST_L0_SLABS, sum.l0_open as u64);
    status_put(row, ST_L0_PARTS, sum.l0_sealed as u64);
    status_put(row, ST_L1_PARTS, sum.l1_parts as u64);
    if am == SIFT_API_COL {
        status_put(row, ST_GRANULES, granules as u64);
    }
    if sum.l0_sealed > 0 {
        let mut ta = SiftF1PgArgs::default();
        ta.n[0] = 0;
        ta.p[0] = c"slab_flush".as_ptr().cast_mut().cast();
        crate::r3_core_ffi::st_try!(pg_op(19, &mut ta, err));
        status_put(row, ST_MAINT_DUE, ta.u[0]);
    }
    status_put(row, ST_MAINT_FAILURES, u64::from(sum.maint_failures));
    if !table && last_maint != 0 {
        status_put(row, ST_LAST_MAINT_AT, last_maint as u64);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn insp_maint_dir_rs(
    r: *const CSiftApiRel,
    res_p: *mut CMaintainResult,
    _force: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (rel, am) = unsafe { ((*r).rel, (*r).am) };
    let ops = unsafe { sift_mops_of(rel) };
    let mut oa = SiftF1PgArgs::default();
    oa.n[0] = 3;
    oa.p[0] = ops.cast_mut();
    oa.n[2] = rel_info(rel).oid;
    crate::r3_core_ffi::st_try!(pg_op(19, &mut oa, err));
    let index = oa.p[2];
    let start = unsafe { GetCurrentTimestamp() };
    let mut job = SIFT_JOB_PROMOTE;
    let res = unsafe { &mut *res_p };
    let mut nb_before = 0u32;
    let st = rel_nblocks(index, &mut nb_before, err);
    if !st.is_ok() {
        let mut ca = SiftF1PgArgs::default();
        ca.n[0] = 13;
        ca.p[0] = index;
        ca.i[0] = PG_ROW_EXCLUSIVE_LOCK;
        let _ = pg_op(18, &mut ca, err);
        return st;
    }
    res.blocks_before = i64::from(nb_before);

    let close_idx = |eb: *mut SiftErrBuf| {
        let mut ca = SiftF1PgArgs::default();
        ca.n[0] = 13;
        ca.p[0] = index;
        ca.i[0] = PG_ROW_EXCLUSIVE_LOCK;
        let _ = pg_op(18, &mut ca, eb);
    };

    let mut la = SiftF1PgArgs::default();
    la.n[0] = 4;
    la.p[1] = index;
    la.b[0] = false;
    let st = pg_op(19, &mut la, err);
    if !st.is_ok() {
        close_idx(err);
        return st;
    }
    if !la.b[0] {
        res.busy = true;
    } else {
        let mut before = CSiftIndexStats::default();
        let mut after = CSiftIndexStats::default();
        let mut sa = SiftF1PgArgs::default();
        sa.n[0] = 6;
        sa.p[0] = index;
        sa.p[2] = ptr::from_mut(&mut before).cast();
        sa.b[1] = am == SIFT_API_BM25;
        let fail_unlock = |err: *mut SiftErrBuf, st: SiftStatus| {
            unsafe { sift_maint_unlock(index) };
            close_idx(err);
            st
        };
        let st = pg_op(18, &mut sa, err);
        if !st.is_ok() {
            return fail_unlock(err, st);
        }

        let mut rda = SiftF1PgArgs::default();
        rda.n[0] = 5;
        rda.p[0] = ops.cast_mut();
        rda.p[1] = index;
        let st = pg_op(19, &mut rda, err);
        if !st.is_ok() {
            return fail_unlock(err, st);
        }

        if rda.b[0] {
            unsafe { sift_maint_unlock(index) };
            let rewritten = unsafe { sift_mops_rewrite_ex(ops.cast(), index, &mut res.promoted) };
            res.merged = rewritten.max(0);
            job = SIFT_JOB_REWRITE;
        } else {
            res.promoted = unsafe { promote_locked(ops.cast(), index, true, true) };
            loop {
                let mut ma = SiftF1PgArgs::default();
                ma.n[0] = 6;
                ma.p[0] = ops.cast_mut();
                ma.p[1] = index;
                let st = pg_op(19, &mut ma, err);
                if !st.is_ok() {
                    unsafe { sift_maint_unlock(index) };
                    close_idx(err);
                    return st;
                }
                if !ma.b[0] {
                    break;
                }
                res.merged += 1;
                let st = check_interrupts(err);
                if !st.is_ok() {
                    unsafe { sift_maint_unlock(index) };
                    close_idx(err);
                    return st;
                }
            }
            unsafe { sift_maint_unlock(index) };
            if res.merged > 0 {
                job = SIFT_JOB_MERGE;
            }
        }
        let mut la2 = SiftF1PgArgs::default();
        la2.n[0] = 4;
        la2.p[1] = index;
        la2.b[0] = true;
        let st = pg_op(19, &mut la2, err);
        if !st.is_ok() {
            close_idx(err);
            return st;
        }
        let mut rca = SiftF1PgArgs::default();
        rca.n[0] = 7;
        rca.p[0] = ops.cast_mut();
        rca.p[1] = index;
        let st = pg_op(19, &mut rca, err);
        unsafe { sift_maint_unlock(index) };
        if !st.is_ok() {
            close_idx(err);
            return st;
        }
        let mut sa2 = SiftF1PgArgs::default();
        sa2.n[0] = 6;
        sa2.p[0] = index;
        sa2.p[2] = ptr::from_mut(&mut after).cast();
        sa2.b[1] = am == SIFT_API_BM25;
        let st = pg_op(18, &mut sa2, err);
        if !st.is_ok() {
            close_idx(err);
            return st;
        }
        res.dead_rows = (before.dead_rows - after.dead_rows).max(0);
        let mut wa = SiftF1PgArgs::default();
        wa.n[0] = 8;
        wa.p[1] = index;
        wa.n[2] = job;
        wa.i[0] = start;
        let st = pg_op(19, &mut wa, err);
        if !st.is_ok() {
            close_idx(err);
            return st;
        }
    }
    let mut nb_after = 0u32;
    let st = rel_nblocks(index, &mut nb_after, err);
    if st.is_ok() {
        res.blocks_after = i64::from(nb_after);
    }
    close_idx(err);
    st
}

pub(crate) unsafe fn insp_maint_tbl_rs(
    r: *const CSiftApiRel,
    res_p: *mut CMaintainResult,
    _force: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rel = unsafe { (*r).rel };
    let relid = rel_info(rel).oid;
    let mut aa = SiftF1PgArgs {
        n: [9, 0, 0, 0],
        p: [
            ptr::null_mut(),
            rel,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ],
        ..Default::default()
    };
    crate::r3_core_ffi::st_try!(pg_op(19, &mut aa, err));
    let mut la = SiftF1PgArgs {
        n: [3, relid, 0, 0],
        i: [PG_SHARE_UPDATE_EXCLUSIVE_LOCK, 0, 0, 0],
        ..Default::default()
    };
    crate::r3_core_ffi::st_try!(pg_op(5, &mut la, err));
    let mut t = CSiftTblMaintain::default();
    if la.b[1] {
        let mut ma = SiftF1PgArgs::default();
        ma.n[0] = 11;
        ma.p[0] = rel;
        ma.p[1] = ptr::from_mut(&mut t).cast();
        ma.b[0] = false;
        ma.b[1] = true;
        let st = pg_op(18, &mut ma, err);
        unsafe { UnlockRelationOid(relid, PG_SHARE_UPDATE_EXCLUSIVE_LOCK as c_int) };
        if !st.is_ok() {
            return st;
        }
    } else {
        t.busy = true;
    }
    let res = unsafe { &mut *res_p };
    res.busy = t.busy;
    res.dead_rows = t.dead_rows;
    res.promoted = t.promoted;
    res.merged = t.merged;
    res.blocks_before = i64::from(t.blocks_before);
    res.blocks_after = i64::from(t.blocks_after);
    SiftStatus::Ok
}

pub(crate) unsafe fn insp_prog_rs(
    idx: *mut c_void,
    promote: bool,
    out: &mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut s = ptr::null_mut();
    crate::r3_core_ffi::st_try!(dir_read_rs(idx, true, ptr::null(), &mut s, err));
    unsafe {
        *out = sift_rs_f1_inspect_progress_total((*s).segs_ptr(), (*s).nsegs, promote);
        sift_dir_free(s);
    }
    SiftStatus::Ok
}

pub(crate) unsafe extern "C" fn stamp_q_cb(
    m: *mut c_void,
    _d: *mut c_void,
    _x: *mut c_void,
    _a: *mut c_void,
) {
    unsafe {
        let p = m.cast::<u8>().add(20).cast::<u32>();
        ptr::write_unaligned(p, ptr::read_unaligned(p) | SIFT_META_QUARANTINED);
    }
}

pub(crate) unsafe fn insp_q_mark_rs(
    rel: *mut c_void,
    already: bool,
    err: *mut SiftErrBuf,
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
    rel: *mut c_void,
    out: &mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut s = ptr::null_mut();
    crate::r3_core_ffi::st_try!(dir_read_rs(rel, true, ptr::null(), &mut s, err));
    unsafe {
        *out = i64::from(((*s).meta_u32(20) & SIFT_META_LONG_WORDS) != 0);
        sift_dir_free(s);
    }
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cut_say_truncated(
    rel: *mut c_void,
    what: *const c_char,
    elevel: c_int,
    freed: u32,
    online: bool,
) {
    cut_say_truncated_rs(rel, what, elevel, freed, online);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cut_say_relocated(rel: *mut c_void, elevel: c_int, bytes: u64) {
    cut_say_relocated_rs(rel, elevel, bytes);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cut_say_skipped(
    rel: *mut c_void,
    what: *const c_char,
    elevel: c_int,
    why: c_int,
    blocks: i64,
    waited: c_int,
    more: i64,
) -> u32 {
    u32::from(cut_say_skipped_rs(
        rel, what, elevel, why, blocks, waited, more,
    ))
}
