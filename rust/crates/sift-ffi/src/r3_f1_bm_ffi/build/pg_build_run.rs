//! `ColBuild` lifecycle, batch/page flushing, heap/SB scanning, serial build,
//! and `sift_cpg_bld_op` driver (`src/host_pg/f1_leaf_a1.c` op 2).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::{
    SiftColRowC, sift_cbatch_create, sift_cbatch_reset, sift_cbatch_trim,
};
use crate::flip2_f1::order_bound::sift_colk_unit_rows;
use crate::flip2_f1::pagg_build::sift_cpagg_spec_keep;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::scope_decl::sift_rs_scope_resolve;
use crate::r3_col_ffi::scope_journal::sift_rs_scope_start;
use crate::r3_f1_bm_ffi::abi::SiftMemTrackerC;
use crate::r3_f1_bm_ffi::build::choices::{sift_rs_col_choices_say, sift_rs_scope_report};
use crate::r3_f1_bm_ffi::build::orch::sift_rs_colb_copy_row;
use crate::r3_f1_bm_ffi::build::pg_btree_ops::{BtPlan, colb_btree_scan};
use crate::r3_f1_bm_ffi::build::pg_build_ops::{
    ColBuild, F1_PROGRESS_SUBPHASE, F1_PROGRESS_TUPLES_DONE, INVALID_BLOCK_NUMBER,
    PROGRESS_SCAN_BLOCKS_DONE, SCOPE_ROWS_FACTOR, SIFT_COL_BUILD_RUNS, SIFT_COL_PHASE_SCAN,
    SIFT_COL_PHASE_WRITE, SIFT_DIR_WIDE_MAX_I32, SIFT_JOURNAL_DEFER, SIFT_JOURNAL_EMPTY,
    SIFT_JOURNAL_PLAIN, SIFT_SB_PAGES, SIFT_SB_SHIFT, SIFT_SEG_SCOPE,
    SIFT_TEST_PHASE_COL_BUILD_SCAN, SIFT_TEST_PHASE_COL_BUILD_WRITE, SIFT_TEST_PHASE_COL_TAIL,
    SIFT_WRITE_BULK, SIFT_WRITE_SHARED, build_env_info, col_rel_info, colb_flush_batch_cb,
    colb_scan_report, colb_scan_watch, pg_build_heap_total, pg_make_row, pg_mem_assert_within,
    pg_mem_budget, pg_mem_init_sub, pg_progress_incr, pg_progress_update, pg_rel_nblocks,
    pg_test_phase_wait, pg_wt_begin, pg_wt_finish,
};
use crate::r3_f1_bm_ffi::build::pg_build_spill::{
    colb_make_room, colb_open_finish, colb_segs_room, colb_spill_batch, colb_spill_finish,
    colb_spill_sample, colb_spill_start, colb_writer_begin, end_segment, next_gen, segs_sum,
};
use crate::r3_f1_bm_ffi::build::pg_choices_par::{
    r3_peak_begin, sift_colb_peak_note, sift_colp_build_impl,
};
use crate::r3_f1_bm_ffi::build::ranges::{sift_rs_colb_init_meta, sift_rs_colb_publish};
use crate::r3_f1_bm_ffi::build::run::sift_rs_colb_budget;
use crate::r3_f1_bm_ffi::build::spill_orch::sift_rs_colb_flush_page;
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::conn::conn_driver::{sift_rs_conn_auto, sift_rs_conn_lifecycle};
use crate::r3_f1_bm_ffi::keycols::cube::{
    sift_rs_col_auto_arrlen, sift_rs_col_auto_cube, sift_rs_col_auto_paths, sift_rs_col_auto_rows,
};
use crate::r3_f1_bm_ffi::keycols::point_auto::{sift_rs_col_auto_gorder, sift_rs_col_auto_point};
use crate::r3_f1_bm_ffi::keycols::report::sift_rs_col_auto_keys_report;
use crate::r3_f1_bm_ffi::keycols::sift_rs_col_auto_keys;
use crate::r3_f1_bm_ffi::order::sift_rs_colk_write;
use crate::r3_f1_bm_ffi::pg_req_a::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_PROGRAM_LIMIT_EXCEEDED, SiftF1APgReq, f1a2_try,
};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, NO_LOCK, cur_mcxt, mcxt_allocated, mcxt_create, mcxt_delete, mcxt_reset,
    mcxt_switch, palloc_cur, pg_error, rel_meta_info, repalloc, table_close, table_open,
};
use crate::r3_f1_bm_ffi::root::rowkey::{row_key_prepare_impl, sift_col_track_on};
use crate::r3_f1_bm_ffi::root::tomblog::sift_rs_col_log_create;
use crate::r3_f1_bm_ffi::scope::fill::{
    sift_rs_scope_fill_begin, sift_rs_scope_fill_members, sift_scope_cut, sift_scope_fill_fk_leaf,
    sift_scope_fill_hook,
};
use crate::r3_f1_bm_ffi::scope::fill_expand::sift_rs_scope_fill_expand;
use crate::r3_f1_bm_ffi::scope::floor_sample::{
    sift_rs_scope_floor_after_build, sift_rs_scope_precheck,
};
use crate::r3_f1_bm_ffi::seg_write::begin::sift_rs_colw_begin;
use crate::r3_f1_bm_ffi::seg_write::finish::sift_rs_colw_finish;
use crate::r3_f1_bm_ffi::seg_write::types::{
    ColSegWriter, sift_colw_full, sift_colw_set_index_rows,
};
use crate::r3_f1_bm_ffi::seg_write::{
    sift_rs_colw_add, sift_rs_colw_set_fill, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg,
};
use crate::r3_f1_bm_ffi::track::track::{sift_rs_col_track_check, sift_rs_col_track_install};
use crate::r3_f1_ct_ffi::core_f1_eng::sift_colk_run_rows;
use crate::r3_f1_ct_ffi::core_store::sift_rs_f1_store_new_gen;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};
use crate::r3_f1_ws_ffi::wbuf::arena::ops::sift_rs_cwbuf_arena_forget;
use crate::r3_f1_ws_ffi::wbuf::batches::cache::sift_cwbuf_batches_forget;
use crate::r3_f1_ws_ffi::wbuf::lookup::sift_cwbuf_lookup_forget;
use crate::r3_f1_ws_ffi::wbuf::pending::{sift_cwbuf_discard, sift_rs_cwbuf_pending};
use crate::r3_tbl2_ffi::col_am_conn::sift_rs_conn_route_check_parents;

pub(super) unsafe fn colb_write_run(b: &mut ColBuild, last: bool) -> Result<(), SiftError> {
    let arr: Vec<*mut SiftColBatchC> = core::mem::take(&mut b.held);
    let n = arr.len() as c_int;
    b.aim = if b.spill_aim > 0 {
        b.spill_aim
    } else {
        unsafe { sift_colk_run_rows(b.index, arr.as_ptr().cast(), n) }
    };
    b.w = unsafe { colb_writer_begin(b, b.budget)? };
    let old = unsafe { mcxt_switch(b.wcxt) };
    let mut written = 0i32;
    let mut eb = SiftErrBuf::zeroed();
    let ubase = if b.spill_final { b.unit_base } else { 0 };
    let st = unsafe {
        sift_rs_colk_write(
            b.w.cast(),
            arr.as_ptr(),
            n,
            b.r.schema,
            b.r.cut,
            b.r.ncut,
            sift_colk_unit_rows(b.aim),
            b.wcxt,
            ubase,
            &mut written,
            &mut eb,
        )
    };
    unsafe { mcxt_switch(old) };
    check_host_st(st, &eb)?;
    if b.spill_final {
        b.unit_base += written as u32;
    }
    unsafe {
        sift_colb_peak_note();
        end_segment(b)?;
        *b.lvl.add((b.nsegs - 1) as usize) = 0;
        b.held_rows = 0;
        b.trimmed = 0;
        mcxt_reset(b.heldcxt);
    }
    if !last {
        unsafe { colb_make_room(b)? };
    }
    Ok(())
}

unsafe fn colb_scope_feed(b: &mut ColBuild, src: *const SiftColBatchC) -> Result<(), SiftError> {
    for s in 0..b.scopes.len() {
        let fk_leaf = unsafe { sift_scope_fill_fk_leaf(b.sfill, s as c_int) } as usize;
        let mut members: *const i64 = ptr::null();
        let mut eb = SiftErrBuf::zeroed();
        let st1 =
            unsafe { sift_rs_scope_fill_members(b.sfill, s as c_int, src, &mut members, &mut eb) };
        check_host_st(st1, &eb)?;
        let nulls = unsafe { (*(*src).col.add(fk_leaf)).nulls };
        let nrows = unsafe { (*src).nrows };
        let mut n = 0u32;
        let st2 = unsafe {
            sift_rs_scope_fill_expand(
                b.sfill,
                s as c_int,
                members,
                nulls,
                nrows,
                &mut b.srow,
                &mut b.skey,
                &mut b.scap,
                &mut n,
                &mut eb,
            )
        };
        check_host_st(st2, &eb)?;
        let sb = &mut *b.scopes[s];
        unsafe {
            (*sb.batch).keyed = true;
            (*sb.batch).unsorted = true;
        }
        let scols = unsafe {
            sb.r.scope_cols
                .add(s * crate::flip2_f1::pagg_types::SIFT_COL_MAX_COLS)
        };
        for i in 0..n as usize {
            let mut ra = SiftF1APgReq::sub(0)
                .i(1, 1)
                .i(2, 5)
                .p(0, sb.batch.cast())
                .p(1, src.cast_mut().cast())
                .u(0, unsafe { *b.srow.add(i) })
                .i(3, sb.scope_leaf)
                .i64v(0, unsafe { *b.skey.add(i) })
                .p(2, scols.cast_mut().cast());
            unsafe { call1(2, &mut ra)? };
        }
        unsafe { colb_flush_batch(sb)? };
    }
    Ok(())
}

pub(super) unsafe fn colb_flush_batch(b: &mut ColBuild) -> Result<(), SiftError> {
    if b.batch.is_null() || unsafe { (*b.batch).nrows } == 0 {
        return Ok(());
    }
    unsafe { sift_colb_peak_note() };
    let cur_batch = b.batch;
    unsafe { colb_scope_feed(b, cur_batch)? };
    if b.spill.is_some() {
        unsafe {
            colb_spill_batch(b, cur_batch)?;
            sift_cbatch_reset(b.batch, 0);
        }
        return Ok(());
    }
    if b.r.key_cut {
        let bef = unsafe { mcxt_allocated(b.heldcxt, true) } as usize;
        unsafe { sift_cbatch_trim(b.batch) };
        let held = unsafe { mcxt_allocated(b.heldcxt, true) } as usize;
        b.trimmed += bef.saturating_sub(held);
        b.held.push(b.batch);
        b.held_rows += u64::from(unsafe { (*b.batch).nrows });
        let denom = (held + b.trimmed).max(1) as f64;
        if held > ((b.budget as f64) * (held as f64) / denom) as usize {
            let do_write = if b.spill_tried {
                true
            } else {
                b.spill_tried = true;
                !unsafe { colb_spill_start(b)? }
            };
            if do_write {
                unsafe { colb_write_run(b, false)? };
            }
        }
        b.batch = unsafe { sift_cbatch_create(b.heldcxt, b.r.schema) };
        return Ok(());
    }
    if b.w.is_null() {
        b.wcxt = unsafe { mcxt_create(b.cxt, c"sift_col build segment", false)? };
        let gen_id = unsafe { next_gen(b)? };
        let minor = crate::r3_f1_bm_ffi::root::am::sift_col_format_minor
            .load(core::sync::atomic::Ordering::Relaxed);
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe {
            sift_rs_colw_begin(
                b.wt,
                gen_id,
                b.r.schema,
                b.r.policy.cast(),
                minor,
                b.wcxt,
                b.budget,
                &mut b.w,
                &mut eb,
            )
        };
        check_host_st(st, &eb)?;
        if !b.fill.is_null() {
            check_host_st(
                unsafe { sift_rs_colw_set_fill(b.w, b.fill.cast(), &mut eb) },
                &eb,
            )?;
        }
        unsafe { sift_colw_set_index_rows(b.w, b.total_rows) };
        check_host_st(
            unsafe { sift_rs_colw_set_preagg(b.w, b.r.pagg, &mut eb) },
            &eb,
        )?;
    }
    let mut eb = SiftErrBuf::zeroed();
    check_host_st(unsafe { sift_rs_colw_add(b.w, b.batch, &mut eb) }, &eb)?;
    if unsafe { sift_colw_full(b.w) } {
        unsafe { end_segment(b)? };
    }
    unsafe { sift_cbatch_reset(b.batch, 0) };
    Ok(())
}

unsafe fn flush_page(b: &mut ColBuild) -> Result<(), SiftError> {
    if b.nrows == 0 {
        return Ok(());
    }
    let env = b.writer_env();
    let b_ptr: *mut c_void = ptr::from_mut(b).cast();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_rs_colb_flush_page(
            b.rows,
            b.nrows,
            SIFT_SB_SHIFT,
            ptr::addr_of_mut!(b.open).cast(),
            &env,
            &raw mut b.batch,
            colb_flush_batch_cb,
            b_ptr,
            b.pagecxt,
            &mut eb,
        )
    };
    check_host_st(st, &eb)?;
    b.nrows = 0;
    Ok(())
}

pub(super) unsafe fn colb_report_rows(b: &mut ColBuild) {
    let delta = (b.indexed - b.reported) as i64;
    unsafe { pg_progress_incr(F1_PROGRESS_TUPLES_DONE, delta) };
    b.reported = b.indexed;
}

pub(super) unsafe fn build_cb_impl(
    state: *mut c_void,
    tid: *const CItemPointerData,
    values: *const usize,
    isnull: *const bool,
) -> Result<(), SiftError> {
    let b = unsafe { &mut *state.cast::<ColBuild>() };
    let mut rti = SiftF1APgReq::sub(0).i(1, 6).i(2, 5).p(0, b.index);
    unsafe { call1_infallible(0, &mut rti) };
    let t = unsafe { &*tid };
    let blk = ((u32::from(t.bi_hi)) << 16) | u32::from(t.bi_lo);
    if blk != b.page {
        unsafe { flush_page(b)? };
        b.page = blk;
        b.pages_seen += 1;
    }
    if b.nrows == b.maxrows {
        b.maxrows *= 2;
        b.rows = unsafe { repalloc(b.rows.cast(), b.maxrows as usize * size_of::<SiftColRowC>())? }
            .cast();
    }
    let mut row: SiftColRowC = unsafe { core::mem::zeroed() };
    unsafe {
        pg_make_row(b.r.cr, tid, values, isnull, &mut row, b.tmpcxt)?;
        sift_rs_colb_copy_row(b.r.schema, &row, b.rows.add(b.nrows as usize), b.pagecxt);
        b.nrows += 1;
        mcxt_reset(b.tmpcxt);
    }
    b.indexed += 1.0;
    if b.indexed - b.reported >= 1024.0 {
        unsafe { colb_report_rows(b) };
    }
    Ok(())
}

unsafe fn heap_tuples_est(heap: *mut c_void, pages: u32) -> Result<f64, SiftError> {
    let take = pages.min(64);
    let mut rows = 0u64;
    for i in 0..take {
        let blk = (u64::from(i) * u64::from(pages) / u64::from(take)) as u32;
        let mut r = SiftF1APgReq::sub(1).i(1, 3).p(0, heap).u(0, blk);
        unsafe { call1(2, &mut r)? };
        rows += r.u64s[0];
    }
    Ok(if take > 0 {
        rows as f64 * f64::from(pages) / f64::from(take)
    } else {
        0.0
    })
}

#[allow(clippy::too_many_arguments)]
unsafe fn colb_alloc(
    index: *mut c_void,
    wt: *mut c_void,
    budget_in: usize,
    segs_in: *mut SiftSegEntry,
    segcap_in: c_int,
    shared: bool,
    nslots: c_int,
    scope: c_int,
    nscope: c_int,
) -> Result<Box<ColBuild>, SiftError> {
    let cxt = unsafe { mcxt_create(cur_mcxt(), c"sift_col build", false)? };
    let parts = nslots * (1 + nscope);
    let mut r = unsafe { col_rel_info(index, cxt)? };
    let mut scope_leaf = -1;
    if scope >= 0 {
        let nc = unsafe { sift_scope_cut(r.cr, scope, r.cut) };
        unsafe { *r.ncut_ptr = nc };
        r.ncut = nc;
        r.key_cut = nc > 0;
        let scols = unsafe {
            r.scope_cols
                .add(scope as usize * crate::flip2_f1::pagg_types::SIFT_COL_MAX_COLS)
        };
        unsafe { sift_cpagg_spec_keep(r.pagg, r.schema, scols) };
        scope_leaf = unsafe { *r.scope_leaf.add(scope as usize) };
    }
    let pagecxt = unsafe { mcxt_create(cxt, c"sift_col build page", false)? };
    let tmpcxt = unsafe { mcxt_create(cxt, c"sift_col build tuple", false)? };
    let env = unsafe { build_env_info() };
    let mut budget = if r.key_cut {
        budget_in
    } else {
        unsafe { sift_rs_colb_budget(parts) }
    };
    let mut run_cap =
        budget_in.max((env.maintenance_work_mem as usize) * 1024 * 11 / 16 / parts as usize);
    #[cfg(feature = "testing")]
    {
        let skb = crate::r3_f1_bm_ffi::build::sift_test_col_segment_kb.load(Ordering::Relaxed);
        if skb > 0 {
            budget = skb as usize * 1024;
            run_cap = budget;
        }
    }
    let mut maxruns = 0;
    let mut heldcxt = ptr::null_mut();
    let mut lvl = ptr::null_mut();
    let old = unsafe { mcxt_switch(cxt) };
    let alloc_res = (|| -> Result<(*mut SiftColRowC, *mut SiftSegEntry, c_int), SiftError> {
        if r.key_cut {
            maxruns = ((SIFT_COL_BUILD_RUNS as c_int) / parts).max(3);
            #[cfg(feature = "testing")]
            {
                let br =
                    crate::r3_f1_bm_ffi::build::sift_test_col_build_runs.load(Ordering::Relaxed);
                if br > 0 {
                    maxruns = (br / (1 + nscope)).max(3);
                }
            }
            heldcxt = unsafe { mcxt_create(cxt, c"sift_col build rows", false)? };
            lvl = unsafe { palloc_cur(maxruns as usize, true)? };
        }
        let rows = unsafe { palloc_cur(512 * size_of::<SiftColRowC>(), false)? }.cast();
        let (segs, segcap) = if !segs_in.is_null() {
            (segs_in, segcap_in)
        } else {
            (
                unsafe { palloc_cur(16 * size_of::<SiftSegEntry>(), false)? }.cast(),
                16,
            )
        };
        Ok((rows, segs, segcap))
    })();
    unsafe { mcxt_switch(old) };
    let (rows, segs, segcap) = match alloc_res {
        Ok(v) => v,
        Err(e) => {
            unsafe { mcxt_delete(cxt) };
            return Err(e);
        }
    };
    let batch =
        unsafe { sift_cbatch_create(if !heldcxt.is_null() { heldcxt } else { cxt }, r.schema) };
    let im = unsafe { rel_meta_info(index)? };
    let heap = unsafe { table_open(im.indrelid, ACCESS_SHARE_LOCK)? };
    let hm = unsafe { rel_meta_info(heap) };
    let est = hm.and_then(|m| {
        if m.is_heap_am {
            let pages = unsafe { pg_rel_nblocks(heap)? };
            let tuples = unsafe { heap_tuples_est(heap, pages)? };
            Ok((pages, tuples))
        } else {
            let mut re = SiftF1APgReq::sub(1).i(1, 2).p(0, heap);
            unsafe { call1(2, &mut re)? };
            Ok((re.u32s[0], re.f64s[0]))
        }
    });
    let _ = unsafe { table_close(heap, NO_LOCK) };
    let (pages, tuples) = match est {
        Ok(v) => v,
        Err(e) => {
            unsafe { mcxt_delete(cxt) };
            return Err(e);
        }
    };
    let total_rows = if tuples >= u64::MAX as f64 {
        u64::MAX
    } else {
        tuples.max(0.0) as u64
    };
    Ok(Box::new(ColBuild {
        index,
        r,
        cxt,
        pagecxt,
        tmpcxt,
        heldcxt,
        wcxt: ptr::null_mut(),
        wt,
        w: ptr::null_mut(),
        fill: ptr::null_mut(),
        sfill: ptr::null_mut(),
        batch,
        held: Vec::new(),
        held_rows: 0,
        trimmed: 0,
        rows,
        nrows: 0,
        maxrows: 512,
        page: INVALID_BLOCK_NUMBER,
        pages_seen: 0,
        indexed: 0.0,
        reported: 0.0,
        segs,
        nsegs: 0,
        segcap,
        segs_fixed: !segs_in.is_null(),
        shared,
        metagen: false,
        budget,
        run_cap,
        maxruns,
        lvl,
        total_rows,
        entries: total_rows,
        share: total_rows / nslots as u64,
        heap_pages: pages,
        nslots,
        aim: 0,
        unit_base: 0,
        spill_aim: 0,
        spill_run_rows: 0,
        spill_tried: false,
        spill_final: false,
        open: ptr::null_mut(),
        spill: None,
        ksample: ptr::null_mut(),
        nksample: 0,
        btree: 0,
        scope_leaf,
        nscope: 0,
        scopes: Vec::new(),
        srow: ptr::null_mut(),
        skey: ptr::null_mut(),
        scap: 0,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn colb_begin(
    index: *mut c_void,
    wt: *mut c_void,
    budget: usize,
    segs: *mut SiftSegEntry,
    segcap: c_int,
    shared: bool,
    nslots: c_int,
    scopes: bool,
) -> Result<Box<ColBuild>, SiftError> {
    let nscope = if scopes {
        unsafe { col_rel_info(index, ptr::null_mut())?.nscope }
    } else {
        0
    };
    let eff_budget = if nscope > 0 {
        budget / (1 + nscope as usize)
    } else {
        budget
    };
    let mut b = unsafe {
        colb_alloc(
            index, wt, eff_budget, segs, segcap, shared, nslots, -1, nscope,
        )?
    };
    let mut rf = SiftF1APgReq::sub(0)
        .i(1, 0)
        .i(2, 2)
        .p(0, index)
        .p(1, b.cxt.cast())
        .u64v(0, b.share);
    unsafe { call1(2, &mut rf)? };
    b.fill = rf.p[3];
    if nscope > 0 {
        b.nscope = b.r.nscope;
        b.metagen = true;
        let mut eb = SiftErrBuf::zeroed();
        let st =
            unsafe { sift_rs_scope_fill_begin(b.index, b.cxt, b.share, &mut b.sfill, &mut eb) };
        check_host_st(st, &eb)?;
        b.fill = unsafe { sift_scope_fill_hook(b.sfill, b.fill.cast(), b.r.nconn).cast() };
        for s in 0..b.nscope {
            let mut sb = unsafe {
                colb_alloc(
                    b.index,
                    b.wt,
                    b.budget,
                    ptr::null_mut(),
                    0,
                    false,
                    1,
                    s,
                    b.nscope,
                )?
            };
            sb.fill = b.fill;
            sb.share = b.total_rows * SCOPE_ROWS_FACTOR;
            sb.entries = sb.share;
            b.scopes.push(sb);
        }
    }
    Ok(b)
}

pub(super) unsafe fn colb_scan(
    b: &mut ColBuild,
    heap: *mut c_void,
    info: *mut c_void,
) -> Result<f64, SiftError> {
    let old = unsafe { mcxt_switch(b.cxt) };
    let res = (|| -> Result<f64, SiftError> {
        if b.btree != 0 {
            let mut rii = SiftF1APgReq::sub(2).i(1, 3).p(0, info);
            unsafe { call1_infallible(2, &mut rii) };
            let is_conc = rii.b[0];
            let mut rsn = SiftF1APgReq::sub(1).i(1, 5).b(0, true).b(1, is_conc);
            unsafe { call1(2, &mut rsn)? };
            let snap = rsn.p[1];
            let mut rbh = SiftF1APgReq::sub(2).i(1, 3).p(0, info).b(3, true);
            unsafe { call1_infallible(2, &mut rbh) };
            let bt = b.btree;
            let tup_res = unsafe { colb_btree_scan(b, heap, info, snap, bt, None) };
            let mut run = SiftF1APgReq::sub(1).i(1, 5).p(0, snap).b(0, false);
            unsafe { call1_infallible(2, &mut run) };
            tup_res
        } else {
            if b.r.key_cut || b.nscope > 0 {
                unsafe { colb_spill_sample(b, heap, info)? };
            }
            let mut rs = SiftF1APgReq::sub(1)
                .i(1, 0)
                .p(0, heap)
                .p(1, b.index)
                .p(2, info)
                .p(3, ptr::from_mut(b).cast())
                .b(0, false)
                .b(1, true)
                .b(2, true);
            unsafe { call1(2, &mut rs)? };
            Ok(rs.f64s[0])
        }
    })();
    unsafe { mcxt_switch(old) };
    let tuples = res?;
    unsafe { colb_report_rows(b) };
    Ok(tuples)
}

pub(super) unsafe fn colb_scan_sb(
    b: &mut ColBuild,
    heap: *mut c_void,
    info: *mut c_void,
    snapshot: *mut c_void,
    sb: u32,
    nblocks: u32,
) -> Result<f64, SiftError> {
    let old = unsafe { mcxt_switch(b.cxt) };
    let st = sb << SIFT_SB_SHIFT;
    let cnt = SIFT_SB_PAGES.min(nblocks - st);
    let res = (|| -> Result<f64, SiftError> {
        let mut rsc = SiftF1APgReq::sub(1)
            .i(1, 1)
            .p(0, heap)
            .p(1, snapshot)
            .u(0, st)
            .u(1, cnt);
        unsafe { call1(2, &mut rsc)? };
        let mut rs = SiftF1APgReq::sub(1)
            .i(1, 0)
            .i(2, 0)
            .p(0, heap)
            .p(1, b.index)
            .p(2, info)
            .p(3, ptr::from_mut(b).cast())
            .p(4, rsc.p[2])
            .u(0, 0)
            .u(1, INVALID_BLOCK_NUMBER)
            .b(0, true);
        unsafe { call1(2, &mut rs)? };
        Ok(rs.f64s[0])
    })();
    unsafe { mcxt_switch(old) };
    let tuples = res?;
    unsafe {
        pg_progress_incr(PROGRESS_SCAN_BLOCKS_DONE, i64::from(cnt));
        colb_report_rows(b);
    }
    Ok(tuples)
}

unsafe fn finish_runs(b: &mut ColBuild) -> Result<(), SiftError> {
    if !b.open.is_null() {
        unsafe { colb_open_finish(b)? };
    }
    if b.spill.is_some() {
        unsafe { colb_spill_finish(b)? };
    }
    if !b.held.is_empty() {
        unsafe { colb_write_run(b, true)? };
    }
    unsafe { end_segment(b) }
}

pub(super) unsafe fn colb_end(b: &mut ColBuild) -> Result<c_int, SiftError> {
    unsafe {
        flush_page(b)?;
        colb_flush_batch(b)?;
        finish_runs(b)?;
        for sb in &mut b.scopes {
            finish_runs(sb)?;
        }
        let mut rfe = SiftF1APgReq::sub(0).i(1, 1).i(2, 3).p(0, b.fill);
        call1(2, &mut rfe)?;
        for s in 0..b.scopes.len() {
            let mut eb = SiftErrBuf::zeroed();
            let rows = segs_sum(b.segs, b.nsegs, false);
            let entries = segs_sum(b.scopes[s].segs, b.scopes[s].nsegs, false);
            let before = segs_sum(b.segs, b.nsegs, true);
            let added = segs_sum(b.scopes[s].segs, b.scopes[s].nsegs, true);
            let st = sift_rs_scope_report(
                b.index, b.r.cr, s as c_int, rows, entries, before, added, &mut eb,
            );
            check_host_st(st, &eb)?;
        }
        for s in 0..b.scopes.len() {
            let sn = b.scopes[s].nsegs;
            let ssegs = b.scopes[s].segs;
            colb_segs_room(b, sn)?;
            ptr::copy_nonoverlapping(ssegs, b.segs.add(b.nsegs as usize), sn as usize);
            for i in 0..sn as usize {
                let e = &mut *b.segs.add(b.nsegs as usize + i);
                e.flags |= SIFT_SEG_SCOPE;
                e.pad = s as u32;
            }
            b.nsegs += sn;
        }
        colb_report_rows(b);
    }
    Ok(b.nsegs)
}

pub(super) unsafe fn colb_free(mut b: Box<ColBuild>) {
    for sb in b.scopes.drain(..) {
        unsafe { mcxt_delete(sb.cxt) };
    }
    unsafe { mcxt_delete(b.cxt) };
}

pub(super) unsafe fn serial_build(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    plan: *const BtPlan,
) -> Result<*mut c_void, SiftError> {
    let cr = unsafe { col_rel_info(index, ptr::null_mut())? };
    let key_cut = cr.key_cut || cr.nscope > 0;
    if key_cut {
        let mut eb = SiftErrBuf::zeroed();
        check_host_st(
            unsafe { sift_rs_colb_init_meta(index, false, &mut eb) },
            &eb,
        )?;
    }
    let mut rii = SiftF1APgReq::sub(2).i(1, 3).p(0, info);
    unsafe { call1_infallible(2, &mut rii) };
    let is_conc = rii.b[0];
    let wt = unsafe {
        pg_wt_begin(
            index,
            if key_cut {
                SIFT_WRITE_SHARED
            } else {
                SIFT_WRITE_BULK
            },
        )?
    };
    let mut b = unsafe {
        colb_begin(
            index,
            wt,
            sift_rs_colb_budget(1),
            ptr::null_mut(),
            0,
            false,
            1,
            !is_conc,
        )?
    };
    b.btree = if plan.is_null() {
        0
    } else {
        unsafe { (*plan).btree }
    };
    let mut rsz = SiftF1APgReq::sub(0).i(1, 7);
    unsafe { f1a2_try(0, &mut rsz)? };
    let acc = unsafe { palloc_cur(rsz.u64s[4] as usize, true)? };
    let mut rsl = SiftF1APgReq::sub(0).i(1, 6).i(2, 3).p(0, acc.cast());
    unsafe { f1a2_try(0, &mut rsl)? };
    let mut mt = SiftMemTrackerC::default();
    unsafe { pg_mem_init_sub(&mut mt, c"col_build", b.cxt, pg_mem_budget(1))? };

    let env = unsafe { build_env_info() };
    let run_res = (|| -> Result<(f64, c_int), SiftError> {
        unsafe {
            colb_scan_watch(acc.cast());
            pg_build_heap_total(heap)?;
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_SCAN);
            pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_SCAN)?;
            let heap_tuples = if env.journal_empty {
                0.0
            } else {
                colb_scan(&mut b, heap, info)?
            };
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_WRITE);
            pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_WRITE)?;
            let nsegs = colb_end(&mut b)?;
            pg_mem_assert_within(&mut mt)?;
            Ok((heap_tuples, nsegs))
        }
    })();
    unsafe { colb_scan_watch(ptr::null_mut()) };
    let (heap_tuples, nsegs) = run_res?;
    unsafe { colb_scan_report(index, acc.cast())? };
    let index_tuples = b.indexed;
    if !key_cut {
        let hash = unsafe { (*b.r.schema).hash };
        let mut rm = SiftF1APgReq::sub(0).i(1, 1).i(2, 2).p(0, wt).u(0, hash);
        unsafe { call1(2, &mut rm)? };
    }
    unsafe { pg_wt_finish(wt)? };
    let stamped = !is_conc && unsafe { sift_col_track_on(index) };
    let mut eb = SiftErrBuf::zeroed();
    check_host_st(
        unsafe { sift_rs_colb_publish(index, b.segs, nsegs, stamped, &mut eb) },
        &eb,
    )?;
    unsafe { colb_free(b) };
    let mut rres = SiftF1APgReq::sub(2)
        .i(1, 4)
        .f64v(0, heap_tuples)
        .f64v(1, index_tuples);
    unsafe { call1(2, &mut rres)? };
    Ok(rres.p[0])
}

pub(crate) use super::pg_build_entry::sift_cpg_bld_op;
