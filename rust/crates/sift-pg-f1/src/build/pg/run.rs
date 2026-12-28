use crate::abi::bm::SiftMemTrackerC;
use crate::abi::pg_req::ParallelWorker;
use crate::bm25::SiftSegEntry;
use crate::build::choices::sift_rs_scope_report;
use crate::build::orch::sift_rs_colb_copy_row;
use crate::build::pg::btree::{BtPlan, colb_btree_scan};
use crate::build::pg::choices_par::sift_colb_peak_note;
use crate::build::pg::ops::{
    ColBuild, F1_PROGRESS_SUBPHASE, F1_PROGRESS_TUPLES_DONE, INVALID_BLOCK_NUMBER,
    PROGRESS_SCAN_BLOCKS_DONE, SCOPE_ROWS_FACTOR, SIFT_COL_BUILD_RUNS, SIFT_COL_PHASE_SCAN,
    SIFT_COL_PHASE_WRITE, SIFT_SB_PAGES, SIFT_SB_SHIFT, SIFT_SEG_SCOPE,
    SIFT_TEST_PHASE_COL_BUILD_SCAN, SIFT_TEST_PHASE_COL_BUILD_WRITE, SIFT_WRITE_BULK,
    SIFT_WRITE_SHARED, build_env_info, col_rel_info, colb_flush_batch_cb, colb_scan_report,
    colb_scan_watch, pg_build_heap_total, pg_make_row, pg_mem_assert_within, pg_mem_budget,
    pg_mem_init_sub, pg_progress_incr, pg_progress_update, pg_rel_nblocks, pg_test_phase_wait,
    pg_wt_begin, pg_wt_finish,
};
use crate::build::pg::spill::{
    colb_make_room, colb_open_finish, colb_segs_room, colb_spill_batch, colb_spill_finish,
    colb_spill_sample, colb_spill_start, colb_writer_begin, end_segment, next_gen, segs_sum,
};
use crate::build::ranges::{sift_rs_colb_init_meta, sift_rs_colb_publish};
use crate::build::run::sift_rs_colb_budget;
use crate::build::spill_orch::{SiftRsColbFlushPageArgs, sift_rs_colb_flush_page};
use crate::common::check_host_st;
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowC, sift_cbatch_create, sift_cbatch_reset, sift_cbatch_trim};
use crate::core::order_bound::sift_colk_unit_rows;
use crate::leaf::pg;
use crate::order::{SiftRsColkWriteArgs, sift_rs_colk_write};
use crate::pagg::build::sift_cpagg_spec_keep;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, NO_LOCK, cur_mcxt, mcxt_allocated, mcxt_create, mcxt_delete, mcxt_reset,
    mcxt_switch, palloc_cur, rel_meta_info, repalloc, table_close, table_open,
};
use crate::root::rowkey::sift_col_track_on;
use crate::scope::fill::{
    sift_rs_scope_fill_begin, sift_rs_scope_fill_members, sift_scope_cut, sift_scope_fill_fk_leaf,
    sift_scope_fill_hook,
};
use crate::scope::fill_expand::{SiftRsScopeFillExpandArgs, sift_rs_scope_fill_expand};
use crate::seg_write::begin::{SiftRsColwBeginArgs, sift_rs_colw_begin};
use crate::seg_write::types::{sift_colw_full, sift_colw_set_index_rows};
use crate::seg_write::{sift_rs_colw_add, sift_rs_colw_set_fill, sift_rs_colw_set_preagg};
use crate::store::eng::sift_colk_run_rows;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg_leaf;
pub(crate) fn colb_write_run(b: &mut ColBuild, last: bool) -> Result<(), SiftError> {
    let arr: Vec<*mut SiftColBatchC> = core::mem::take(&mut b.held);
    let n = arr.len() as i32;
    b.aim = if b.spill_aim > 0 {
        b.spill_aim
    } else {
        unsafe { sift_colk_run_rows(b.index, arr.as_ptr().cast(), n) }
    };
    b.w = colb_writer_begin(b, b.budget)?;
    let old = unsafe { mcxt_switch(b.wcxt) };
    let mut written = 0i32;
    let mut eb = SiftErrBuf::default();
    let ubase = if b.spill_final { b.unit_base } else { 0 };
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            sift_rs_colk_write(SiftRsColkWriteArgs {
                w: b.w,
                in_batches: arr.as_ptr(),
                nin: n,
                schema: b.r.schema,
                leaf: b.r.cut,
                nleaf: b.r.ncut,
                unit_rows: sift_colk_unit_rows(b.aim),
                cx: b.wcxt,
                unit_base: ubase,
                out: &mut written,
            })
        })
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
        colb_make_room(b)?;
    }
    Ok(())
}
unsafe fn colb_scope_feed(b: &mut ColBuild, src: *const SiftColBatchC) -> Result<(), SiftError> {
    unsafe {
        for s in 0..b.scopes.len() {
            let fk_leaf = sift_scope_fill_fk_leaf(b.sfill, s as i32) as usize;
            let mut members = ptr::null();
            let mut eb = SiftErrBuf::default();
            let st1 = sift_rs_scope_fill_members(b.sfill, s as i32, src, &mut members, &mut eb);
            check_host_st(st1, &eb)?;
            let (nulls, nrows) = ((*(*src).col.add(fk_leaf)).nulls, (*src).nrows);
            let mut n = 0u32;
            let st2 = crate::guard::run_ffi(&mut eb, || {
                sift_rs_scope_fill_expand(SiftRsScopeFillExpandArgs {
                    f: b.sfill,
                    scope: s as i32,
                    fk: members,
                    nulls,
                    nrows,
                    row_out: &mut b.srow,
                    key_out: &mut b.skey,
                    cap_io: &mut b.scap,
                    out_n: &mut n,
                })
            });
            check_host_st(st2, &eb)?;
            let sb = &mut *b.scopes[s];
            (*sb.batch).keyed = true;
            (*sb.batch).unsorted = true;
            let scols =
                sb.r.scope_cols
                    .add(s * crate::pagg::types::SIFT_COL_MAX_COLS);
            for i in 0..n as usize {
                pg::cbatch_add_scoped(
                    sb.batch.cast(),
                    src.cast_mut().cast(),
                    *b.srow.add(i),
                    sb.scope_leaf,
                    *b.skey.add(i),
                    scols.cast_mut().cast(),
                )?;
            }
            colb_flush_batch(sb)?;
        }
        Ok(())
    }
}
pub(crate) fn colb_flush_batch(b: &mut ColBuild) -> Result<(), SiftError> {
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
                !colb_spill_start(b)?
            };
            if do_write {
                colb_write_run(b, false)?;
            }
        }
        b.batch = unsafe { sift_cbatch_create(b.heldcxt, b.r.schema) };
        return Ok(());
    }
    if b.w.is_null() {
        b.wcxt = unsafe { mcxt_create(b.cxt, c"sift_col build segment", false)? };
        let gen_id = unsafe { next_gen(b)? };
        let minor =
            crate::root::am::sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
        unsafe {
            sift_rs_colw_begin(SiftRsColwBeginArgs {
                wt: b.wt,
                seg_gen: gen_id,
                schema: b.r.schema,
                pol: b.r.policy.cast(),
                format: minor,
                parent: b.wcxt,
                budget: b.budget,
                out: &mut b.w,
            })
        }?;
        if !b.fill.is_null() {
            unsafe { sift_rs_colw_set_fill(b.w, b.fill.cast()) }?;
        }
        unsafe { sift_colw_set_index_rows(b.w, b.total_rows) };
        unsafe { sift_rs_colw_set_preagg(b.w, b.r.pagg) }?;
    }
    unsafe { sift_rs_colw_add(b.w, b.batch) }?;
    if unsafe { sift_colw_full(b.w) } {
        end_segment(b)?;
    }
    unsafe { sift_cbatch_reset(b.batch, 0) };
    Ok(())
}
fn flush_page(b: &mut ColBuild) -> Result<(), SiftError> {
    if b.nrows == 0 {
        return Ok(());
    }
    let env = b.writer_env();
    let b_ptr: *mut c_void = ptr::from_mut(b).cast();
    unsafe {
        sift_rs_colb_flush_page(SiftRsColbFlushPageArgs {
            rows: b.rows,
            nrows: b.nrows,
            sb_shift: SIFT_SB_SHIFT,
            open_io: ptr::addr_of_mut!(b.open).cast(),
            open_env: &env,
            batch_io: &raw mut b.batch,
            flush_batch_cb: colb_flush_batch_cb,
            flush_ctx: b_ptr,
            pagecxt: b.pagecxt,
        })
    }?;
    b.nrows = 0;
    Ok(())
}
pub(crate) fn colb_report_rows(b: &mut ColBuild) {
    let delta = (b.indexed - b.reported) as i64;
    pg_progress_incr(F1_PROGRESS_TUPLES_DONE, delta);
    b.reported = b.indexed;
}
pub(super) unsafe fn build_cb_impl(
    state: *mut ColBuild,
    tid: *const CItemPointerData,
    values: *const usize,
    isnull: *const bool,
) -> Result<(), SiftError> {
    let b = unsafe { &mut *state.cast::<ColBuild>() };
    let _ = unsafe { pg::invalidate(b.index.cast()) };
    let t = unsafe { &*tid };
    let blk = ((u32::from(t.bi_hi)) << 16) | u32::from(t.bi_lo);
    if blk != b.page {
        flush_page(b)?;
        b.page = blk;
        b.pages_seen += 1;
    }
    if b.nrows == b.maxrows {
        b.maxrows *= 2;
        b.rows = unsafe { repalloc(b.rows.cast(), b.maxrows as usize * size_of::<SiftColRowC>())? }
            .cast();
    }
    let mut row = SiftColRowC::default();
    unsafe {
        pg_make_row(b.r.cr, tid, values, isnull, &mut row, b.tmpcxt)?;
        sift_rs_colb_copy_row(b.r.schema, &row, b.rows.add(b.nrows as usize), b.pagecxt);
        b.nrows += 1;
        mcxt_reset(b.tmpcxt);
    }
    b.indexed += 1.0;
    if b.indexed - b.reported >= 1024.0 {
        colb_report_rows(b);
    }
    Ok(())
}
unsafe fn heap_tuples_est(heap: *mut HostRel, pages: u32) -> Result<f64, SiftError> {
    let take = pages.min(64);
    let mut rows = 0u64;
    for i in 0..take {
        let blk = (u64::from(i) * u64::from(pages) / u64::from(take)) as u32;
        let r = unsafe { pg::scan_read_buffer(heap, blk) }?;
        rows += r;
    }
    Ok(if take > 0 {
        rows as f64 * f64::from(pages) / f64::from(take)
    } else {
        0.0
    })
}
struct ColbAllocArgs {
    index: *mut HostRel,
    wt: *mut c_void,
    budget_in: usize,
    segs_in: *mut SiftSegEntry,
    segcap_in: c_int,
    shared: bool,
    nslots: c_int,
    scope: c_int,
    nscope: c_int,
}
unsafe fn colb_alloc(
    ColbAllocArgs {
        index,
        wt,
        budget_in,
        segs_in,
        segcap_in,
        shared,
        nslots,
        scope,
        nscope,
    }: ColbAllocArgs,
) -> Result<Box<ColBuild>, SiftError> {
    unsafe {
        let cxt = mcxt_create(cur_mcxt(), c"sift_col build", false)?;
        let parts = nslots * (1 + nscope);
        let mut r = col_rel_info(index, cxt)?;
        let mut scope_leaf = -1;
        if scope >= 0 {
            let nc = sift_scope_cut(r.cr, scope, r.cut);
            *r.ncut_ptr = nc;
            r.ncut = nc;
            r.key_cut = nc > 0;
            let scols = r
                .scope_cols
                .add(scope as usize * crate::pagg::types::SIFT_COL_MAX_COLS);
            sift_cpagg_spec_keep(r.pagg, r.schema, scols);
            scope_leaf = *r.scope_leaf.add(scope as usize);
        }
        let pagecxt = mcxt_create(cxt, c"sift_col build page", false)?;
        let tmpcxt = mcxt_create(cxt, c"sift_col build tuple", false)?;
        let env = build_env_info();
        let budget = if r.key_cut {
            budget_in
        } else {
            sift_rs_colb_budget(parts)
        };
        let run_cap =
            budget_in.max((env.maintenance_work_mem as usize) * 1024 * 11 / 16 / parts as usize);
        #[cfg(feature = "testing")]
        let (budget, run_cap) = {
            let skb = crate::build::SIFT_TEST_COL_SEGMENT_KB.load(Ordering::Relaxed);
            if skb > 0 {
                let bytes = skb as usize * 1024;
                (bytes, bytes)
            } else {
                (budget, run_cap)
            }
        };
        let (mut maxruns, mut heldcxt, mut lvl) = (0, ptr::null_mut(), ptr::null_mut());
        let old = mcxt_switch(cxt);
        let alloc_res = (|| -> Result<(*mut SiftColRowC, *mut SiftSegEntry, c_int), SiftError> {
            if r.key_cut {
                maxruns = ((SIFT_COL_BUILD_RUNS as i32) / parts).max(3);
                #[cfg(feature = "testing")]
                {
                    let br = crate::build::SIFT_TEST_COL_BUILD_RUNS.load(Ordering::Relaxed);
                    if br > 0 {
                        maxruns = (br / (1 + nscope)).max(3);
                    }
                }
                heldcxt = mcxt_create(cxt, c"sift_col build rows", false)?;
                lvl = palloc_cur(maxruns as usize, true)?;
            }
            let rows = (palloc_cur(512 * size_of::<SiftColRowC>(), false)?).cast();
            let (segs, segcap) = if !segs_in.is_null() {
                (segs_in, segcap_in)
            } else {
                (
                    (palloc_cur(16 * size_of::<SiftSegEntry>(), false)?).cast(),
                    16,
                )
            };
            Ok((rows, segs, segcap))
        })();
        mcxt_switch(old);
        let (rows, segs, segcap) = match alloc_res {
            Ok(v) => v,
            Err(e) => {
                mcxt_delete(cxt);
                return Err(e);
            }
        };
        let batch = sift_cbatch_create(if !heldcxt.is_null() { heldcxt } else { cxt }, r.schema);
        let im = rel_meta_info(index)?;
        let heap = table_open(im.indrelid, ACCESS_SHARE_LOCK)?;
        let hm = rel_meta_info(heap);
        let est = hm.and_then(|m| {
            if m.is_heap_am {
                let pages = pg_rel_nblocks(heap)?;
                let tuples = heap_tuples_est(heap, pages)?;
                Ok((pages, tuples))
            } else {
                let re = pg::scan_table_relation_estimate_size(heap)?;
                Ok((re.0, re.1))
            }
        });
        let _ = table_close(heap, NO_LOCK);
        let (pages, tuples) = match est {
            Ok(v) => v,
            Err(e) => {
                mcxt_delete(cxt);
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
}
pub(crate) struct ColbBeginArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) wt: *mut c_void,
    pub(crate) budget: usize,
    pub(crate) segs: *mut SiftSegEntry,
    pub(crate) segcap: c_int,
    pub(crate) shared: bool,
    pub(crate) nslots: c_int,
    pub(crate) scopes: bool,
}
pub(crate) unsafe fn colb_begin(
    ColbBeginArgs {
        index,
        wt,
        budget,
        segs,
        segcap,
        shared,
        nslots,
        scopes,
    }: ColbBeginArgs,
) -> Result<Box<ColBuild>, SiftError> {
    unsafe {
        let nscope = if scopes {
            col_rel_info(index, ptr::null_mut())?.nscope
        } else {
            0
        };
        let eff_budget = if nscope > 0 {
            budget / (1 + nscope as usize)
        } else {
            budget
        };
        let mut b = colb_alloc(ColbAllocArgs {
            index,
            wt,
            budget_in: eff_budget,
            segs_in: segs,
            segcap_in: segcap,
            shared,
            nslots,
            scope: -1,
            nscope,
        })?;
        let rf = pg::conn_fill_begin(index.cast(), b.cxt.cast(), b.share)?;
        b.fill = rf.cast();
        if nscope > 0 {
            b.nscope = b.r.nscope;
            b.metagen = true;
            let mut eb = SiftErrBuf::default();
            let st = crate::guard::run_ffi(&mut eb, || {
                sift_rs_scope_fill_begin(b.index, b.cxt, b.share, &mut b.sfill)
            });
            check_host_st(st, &eb)?;
            b.fill = sift_scope_fill_hook(b.sfill, b.fill, b.r.nconn).cast();
            for s in 0..b.nscope {
                let mut sb = colb_alloc(ColbAllocArgs {
                    index: b.index,
                    wt: b.wt,
                    budget_in: b.budget,
                    segs_in: ptr::null_mut(),
                    segcap_in: 0,
                    shared: false,
                    nslots: 1,
                    scope: s,
                    nscope: b.nscope,
                })?;
                sb.fill = b.fill;
                sb.share = b.total_rows * SCOPE_ROWS_FACTOR;
                sb.entries = sb.share;
                b.scopes.push(sb);
            }
        }
        Ok(b)
    }
}
pub(crate) unsafe fn colb_scan(
    b: &mut ColBuild,
    heap: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
) -> Result<f64, SiftError> {
    let old = unsafe { mcxt_switch(b.cxt) };
    let res = (|| -> Result<f64, SiftError> {
        if b.btree != 0 {
            let rii = unsafe { pg::ii_broken_hot_chain(info, false, false) };
            let is_conc = rii.0;
            let rsn = unsafe { pg::scan_register_snapshot(is_conc) }?;
            let snap = rsn;
            let _ = unsafe { pg::ii_broken_hot_chain(info, false, true) };
            let bt = b.btree;
            let tup_res = unsafe { colb_btree_scan(b, heap, info, snap.cast(), bt, None) };
            let _ = unsafe { pg::scan_unregister_snapshot(snap.cast()) };
            tup_res
        } else {
            if b.r.key_cut || b.nscope > 0 {
                unsafe { colb_spill_sample(b, heap, info)? };
            }
            let rs =
                unsafe { pg::build_scan(heap, b.index.cast(), info, ptr::from_mut(b).cast()) }?;
            Ok(rs)
        }
    })();
    unsafe { mcxt_switch(old) };
    let tuples = res?;
    colb_report_rows(b);
    Ok(tuples)
}
pub(crate) unsafe fn colb_scan_sb(
    b: &mut ColBuild,
    heap: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    snapshot: *mut sift_abi::HostSnap,
    sb: u32,
    nblocks: u32,
) -> Result<f64, SiftError> {
    let old = unsafe { mcxt_switch(b.cxt) };
    let st = sb << SIFT_SB_SHIFT;
    let cnt = SIFT_SB_PAGES.min(nblocks - st);
    let res = (|| -> Result<f64, SiftError> {
        let rsc = unsafe { pg::table_beginscan_strat(heap, snapshot, st, cnt) }?;
        let rs = unsafe {
            pg::build_range(
                heap,
                b.index.cast(),
                info,
                ptr::from_mut(b).cast(),
                rsc,
                0,
                INVALID_BLOCK_NUMBER,
            )
        }?;
        Ok(rs)
    })();
    unsafe { mcxt_switch(old) };
    let tuples = res?;
    pg_progress_incr(PROGRESS_SCAN_BLOCKS_DONE, i64::from(cnt));
    colb_report_rows(b);
    Ok(tuples)
}
fn finish_runs(b: &mut ColBuild) -> Result<(), SiftError> {
    if !b.open.is_null() {
        colb_open_finish(b)?;
    }
    if b.spill.is_some() {
        colb_spill_finish(b)?;
    }
    if !b.held.is_empty() {
        colb_write_run(b, true)?;
    }
    end_segment(b)
}
pub(crate) fn colb_end(b: &mut ColBuild) -> Result<c_int, SiftError> {
    unsafe {
        flush_page(b)?;
        colb_flush_batch(b)?;
        finish_runs(b)?;
        for sb in &mut b.scopes {
            finish_runs(sb)?;
        }
        pg::conn_fill_end(b.fill.cast())?;
        for s in 0..b.scopes.len() {
            let rows = segs_sum(opt_slice(b.segs, b.nsegs as usize), false);
            let entries = segs_sum(
                opt_slice(b.scopes[s].segs, b.scopes[s].nsegs as usize),
                false,
            );
            let before = segs_sum(opt_slice(b.segs, b.nsegs as usize), true);
            let added = segs_sum(
                opt_slice(b.scopes[s].segs, b.scopes[s].nsegs as usize),
                true,
            );
            sift_rs_scope_report(b.index, b.r.cr, s as i32, rows, entries, before, added)?;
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
pub(crate) fn colb_free(mut b: Box<ColBuild>) {
    for sb in b.scopes.drain(..) {
        unsafe { mcxt_delete(sb.cxt) };
    }
    unsafe { mcxt_delete(b.cxt) };
}
pub(crate) unsafe fn serial_build(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    plan: *const BtPlan,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let cr = col_rel_info(index, ptr::null_mut())?;
        let key_cut = cr.key_cut || cr.nscope > 0;
        if key_cut {
            sift_rs_colb_init_meta(index, false)?;
        }
        let rii = pg::ii_broken_hot_chain(info, false, false);
        let is_conc = rii.0;
        let wt = pg_wt_begin(
            index,
            if key_cut {
                SIFT_WRITE_SHARED
            } else {
                SIFT_WRITE_BULK
            },
        )?;
        let mut b = colb_begin(ColbBeginArgs {
            index,
            wt,
            budget: sift_rs_colb_budget(1),
            segs: ptr::null_mut(),
            segcap: 0,
            shared: false,
            nslots: 1,
            scopes: !is_conc,
        })?;
        b.btree = if plan.is_null() { 0 } else { (*plan).btree };
        let rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()?;
        let acc = palloc_cur(rsz.u64s_4 as usize, true)?;
        let _rsl = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 3, p0: acc).try_run()?;
        let mut mt = SiftMemTrackerC::default();
        pg_mem_init_sub(&mut mt, c"col_build", b.cxt, pg_mem_budget(1))?;
        let env = build_env_info();
        let run_res = (|| -> Result<(f64, c_int), SiftError> {
            {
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
                let nsegs = colb_end(&mut b)?;
                pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_WRITE)?;
                pg_mem_assert_within(&mut mt)?;
                Ok((heap_tuples, nsegs))
            }
        })();
        colb_scan_watch(ptr::null_mut());
        let (heap_tuples, nsegs) = run_res?;
        colb_scan_report(index, acc.cast())?;
        let index_tuples = b.indexed;
        if !key_cut {
            let hash = (*b.r.schema).hash;
            pg::store_init_meta_ex(wt.cast(), hash)?;
        }
        pg_wt_finish(wt.cast())?;
        let stamped = !is_conc && sift_col_track_on(index);
        sift_rs_colb_publish(index, b.segs, nsegs, stamped)?;
        colb_free(b);
        let rres = pg::build_alloc(heap_tuples, index_tuples)?;
        Ok(rres.cast())
    }
}
