//! Split companion module for `core_f1_space_ops.rs`.

#[allow(unused_imports)]
use crate::f1::store::inspect_maint::{
    insp_long_words_rs, insp_maint_dir_rs, insp_maint_tbl_rs, insp_prog_rs, insp_q_mark_rs,
    sift_cut_say_relocated, sift_cut_say_skipped, sift_cut_say_truncated, stamp_q_cb,
};
#[allow(unused_imports)]
use crate::f1::store::inspect_ops::{f1i_verify_run_rs, f1s_orphan_sweep_rs, insp_cb_dispatch};
#[allow(unused_imports)]
use crate::f1::store::inspect_ops::{
    insp_parts_col_rs, insp_parts_tbl_rs, insp_seg_f1_rs, insp_space_dir_rs, insp_space_tbl_rs,
    part_begin, part_emit, part_set, status_put,
};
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
    f1s_read_checked_page_rs, f1s_remap_page_rs, fmt_bytes_str, sift_maint_switch_segments,
    stamp_shrink_cb,
};

pub(crate) unsafe fn space_step_cb_dispatch(
    which: u32,
    rel: *mut c_void,
    wt: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        pg_rs_call(rel, |eb| match which {
            0 => space_move_rs(rel, wt, arg.cast(), eb),
            1 => space_shift_rs(rel, wt, arg.cast(), eb),
            2 => space_shrink_rs(rel, wt, arg.cast(), eb),
            3 => space_chain_rs(wt, arg.cast(), eb),
            _ => SiftStatus::Ok,
        });
    }
}

pub(crate) fn wt_publish_switch(
    wt: *mut c_void,
    old_gen: u64,
    fresh: &CSiftSegEntry,
    nadd: i32,
    release: *mut CSiftExtent,
    nrelease: i32,
    chain_below: u32,
    chain_below_mode: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sw = SiftMaintSwitch::one(&old_gen, fresh);
    let chg = CSiftDirChange {
        fn_cb: Some(sift_maint_switch_segments),
        arg: ptr::from_mut(&mut sw).cast(),
        nadd,
        release,
        nrelease,
        chain_below,
        chain_below_mode,
        extra: INVALID_BUFFER,
        ..CSiftDirChange::default()
    };
    let mut pa = SiftF1PgArgs::default();
    pa.n[0] = 10;
    pa.p[0] = wt;
    pa.p[1] = ptr::from_ref(&chg).cast_mut().cast();
    pg_op(5, &mut pa, err)
}

pub(crate) unsafe fn space_move_rs(
    rel: *mut c_void,
    wt: *mut c_void,
    move_p: *mut CSpaceMove,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mv = unsafe { &mut *move_p };
    let ops = unsafe { sift_mops_of(rel) };
    let mut fresh = CSiftSegEntry::default();
    let mut written = 0u64;
    crate::try_status!(unsafe {
        sift_rs_f1_store_relocate(
            rel,
            wt,
            mv.entry,
            mv.release,
            mv.nrelease,
            mv.limit,
            mv.budget,
            &mut fresh,
            mv.relocate_page,
            &mut written,
            err,
        )
    });
    mv.written = written;
    if written == 0 {
        return SiftStatus::Ok;
    }
    mv.header = fresh.header_blk;
    if !ops.is_null() {
        let mut ra = SiftF1PgArgs::default();
        ra.n[0] = 18;
        ra.n[1] = 0;
        ra.p[0] = ops.cast_mut();
        ra.p[1] = rel;
        ra.u[0] = unsafe { (*mv.entry).generation };
        ra.u[1] = fresh.generation;
        ra.u[2] = mv.recut;
        crate::try_status!(pg_op(19, &mut ra, err));
    }
    let old_gen = unsafe { (*mv.entry).generation };
    crate::try_status!(wt_publish_switch(
        wt,
        old_gen,
        &fresh,
        0,
        mv.release,
        mv.nrelease,
        0,
        0,
        err
    ));
    if !ops.is_null() {
        let mut sa = SiftF1PgArgs::default();
        sa.n[0] = 18;
        sa.n[1] = 1;
        sa.p[0] = ops.cast_mut();
        sa.p[1] = rel;
        crate::try_status!(pg_op(19, &mut sa, err));
    }
    let ndocs = unsafe { (*mv.entry).ndocs };
    unsafe {
        sift_log_maint(
            rel,
            c"relocated".as_ptr(),
            GetCurrentTimestamp(),
            ndocs as i64,
            fresh.bytes as i64,
        )
    };
    SiftStatus::Ok
}

/// Clears the step's written count and returns its start time with an empty target entry.
fn begin_space_step(written: &mut u64) -> (i64, CSiftSegEntry) {
    *written = 0;
    // SAFETY: reads the server clock.
    (unsafe { GetCurrentTimestamp() }, CSiftSegEntry::default())
}

/// Logs a published space step of `entry` and succeeds.
///
/// # Safety
/// `rel` and `entry` must be live.
unsafe fn log_space_step(
    rel: *mut c_void,
    what: &CStr,
    start: i64,
    entry: *const CSiftSegEntry,
    fresh: &CSiftSegEntry,
) -> SiftStatus {
    // SAFETY: forwarded from the caller.
    unsafe {
        sift_log_maint(
            rel,
            what.as_ptr(),
            start,
            (*entry).ndocs as i64,
            fresh.bytes as i64,
        )
    };
    SiftStatus::Ok
}

pub(crate) unsafe fn space_shift_rs(
    rel: *mut c_void,
    wt: *mut c_void,
    shift_p: *mut CSpaceShift,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sh = unsafe { &mut *shift_p };
    let (start, mut fresh) = begin_space_step(&mut sh.written);
    crate::try_status!(unsafe {
        sift_rs_f1_store_shift(
            rel,
            wt,
            sh.entry,
            sh.budget,
            &mut fresh,
            &mut sh.release,
            &mut sh.nrelease,
            &mut sh.written,
            err,
        )
    });
    if sh.written == 0 {
        return SiftStatus::Ok;
    }
    let old_gen = unsafe { (*sh.entry).generation };
    crate::try_status!(wt_publish_switch(
        wt,
        old_gen,
        &fresh,
        1,
        sh.release,
        sh.nrelease,
        0,
        0,
        err
    ));
    unsafe { log_space_step(rel, c"shifted", start, sh.entry, &fresh) }
}

pub(crate) unsafe fn space_shrink_rs(
    rel: *mut c_void,
    wt: *mut c_void,
    sh_p: *mut SpaceShrinkArg,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sh = unsafe { &mut *sh_p };
    let (start, mut fresh) = begin_space_step(&mut sh.written);
    crate::try_status!(unsafe {
        sift_rs_f1_store_shrink(
            rel,
            wt,
            sh.entry,
            sh.keep,
            sh.budget,
            &mut fresh,
            &mut sh.release,
            &mut sh.nrelease,
            &mut sh.written,
            err,
        )
    });
    if sh.written == 0 {
        return SiftStatus::Ok;
    }
    let mut tp = SiftF1PgArgs::default();
    tp.n[0] = 6;
    tp.i[0] = 5;
    pg_query(7, &mut tp);
    let old_gen = unsafe { (*sh.entry).generation };
    crate::try_status!(wt_publish_switch(
        wt,
        old_gen,
        &fresh,
        1,
        sh.release,
        sh.nrelease,
        sh.keep,
        SIFT_CHAIN_BELOW_FALLBACK,
        err,
    ));
    tp.i[0] = 6;
    pg_query(7, &mut tp);
    unsafe { log_space_step(rel, c"shrunk", start, sh.entry, &fresh) }
}

pub(crate) unsafe fn space_chain_rs(
    wt: *mut c_void,
    sc_p: *mut SpaceChainArg,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = unsafe { &mut *sc_p };
    sc.deferred = false;
    let chg = CSiftDirChange {
        chain_below: sc.keep,
        chain_below_mode: SIFT_CHAIN_BELOW_DEFER,
        chain_deferred: &mut sc.deferred,
        extra: INVALID_BUFFER,
        ..CSiftDirChange::default()
    };
    let mut pa = SiftF1PgArgs::default();
    pa.n[0] = 10;
    pa.p[0] = wt;
    pa.p[1] = ptr::from_ref(&chg).cast_mut().cast();
    pg_op(5, &mut pa, err)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_step_pg_op(
    rel: *mut c_void,
    step_id: u32,
    arg: *mut c_void,
    done_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs {
        n: [13, step_id, 0, 0],
        p: [
            rel,
            arg,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ],
        ..Default::default()
    };
    let st = pg_op(12, &mut a, err);
    if st.is_ok() {
        unsafe { *done_out = a.b[0] };
    }
    st
}

pub(crate) unsafe fn f1s_run_move_step_rs(
    rel: *mut c_void,
    entry: *const CSiftSegEntry,
    release: *mut CSiftExtent,
    nrelease: i32,
    limit: u32,
    budget: u64,
    relocate_page: *const c_void,
    done_out: *mut bool,
    written_out: *mut u64,
    header_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut m = CSpaceMove {
        entry,
        release,
        nrelease,
        limit,
        budget,
        written: 0,
        header: 0,
        _pad: 0,
        relocate_page,
        recut: 0,
    };
    let st = run_step_pg_op(rel, 0, ptr::from_mut(&mut m).cast(), done_out, err);
    if st.is_ok() {
        unsafe {
            *written_out = m.written;
            *header_out = m.header;
        }
    }
    st
}

fn run_step_with_written(
    rel: *mut c_void,
    step_id: u32,
    arg: *mut c_void,
    written: *const u64,
    done_out: *mut bool,
    written_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(run_step_pg_op(rel, step_id, arg, done_out, err));
    unsafe { *written_out = *written };
    SiftStatus::Ok
}

pub(crate) unsafe fn f1s_run_shift_step_rs(
    rel: *mut c_void,
    entry: *const CSiftSegEntry,
    budget: u64,
    done_out: *mut bool,
    written_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sh = CSpaceShift {
        entry,
        budget,
        release: ptr::null_mut(),
        nrelease: 0,
        written: 0,
    };
    let st = run_step_pg_op(rel, 1, ptr::from_mut(&mut sh).cast(), done_out, err);
    if st.is_ok() {
        unsafe { *written_out = sh.written };
    }
    st
}

pub(crate) unsafe fn f1s_run_shrink_step_rs(
    rel: *mut c_void,
    entry: *const CSiftSegEntry,
    keep: u32,
    budget: u64,
    done_out: *mut bool,
    written_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sh = SpaceShrinkArg {
        entry,
        keep,
        budget,
        release: ptr::null_mut(),
        nrelease: 0,
        written: 0,
    };
    let wp = ptr::from_ref(&sh.written);
    run_step_with_written(
        rel,
        2,
        ptr::from_mut(&mut sh).cast(),
        wp,
        done_out,
        written_out,
        err,
    )
}

pub(crate) unsafe fn f1s_run_chain_step_rs(
    rel: *mut c_void,
    keep: u32,
    done_out: *mut bool,
    deferred_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sc = SpaceChainArg {
        keep,
        deferred: false,
    };
    let st = run_step_pg_op(rel, 3, ptr::from_mut(&mut sc).cast(), done_out, err);
    if st.is_ok() {
        unsafe { *deferred_out = sc.deferred };
    }
    st
}

pub(crate) fn f1s_test_space_error_rs(
    old_hdr: u32,
    new_hdr: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut qa = SiftF1PgArgs::default();
    qa.n[0] = 12;
    pg_query(7, &mut qa);
    if qa.b[1] {
        let msg = format!(
            "sift test: error after open buffer relocation publication (header {old_hdr} to {new_hdr})"
        );
        return raise_ereport(PG_ELEVEL_ERROR, 0, &msg, None, None, err);
    }
    SiftStatus::Ok
}
