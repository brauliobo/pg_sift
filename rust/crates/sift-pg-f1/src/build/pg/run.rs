use crate::abi::F1SchemaView;
use crate::abi::bm::SiftColFillC;
use crate::abi::bm::SiftMemTrackerC;
use crate::abi::pg_req::ParallelWorker;
use crate::bm25::SiftSegEntry;
use crate::build::pg::ops::{ScanRange, index_build_scan};
use crate::seg_write::begin::SegWriter;
use sift_pg_base::pg::build_scan::BuildRows;
use sift_pg_base::pg::{LockMode, OpenRel, TableRel};
use sift_pg_sys::pg::ItemPointerData;

use crate::build::orch::sift_rs_colb_copy_row;
use crate::build::pg::btree::{BtPlan, colb_btree_scan};
use crate::build::pg::choices_par::sift_colb_peak_note;
use crate::build::pg::ops::{
    ColBuild, F1_PROGRESS_SUBPHASE, F1_PROGRESS_TUPLES_DONE, INVALID_BLOCK_NUMBER, PROGRESS_SCAN_BLOCKS_DONE,
    SCOPE_ROWS_FACTOR, SIFT_COL_BUILD_RUNS, SIFT_COL_PHASE_SCAN, SIFT_COL_PHASE_WRITE, SIFT_SB_PAGES, SIFT_SB_SHIFT,
    SIFT_SEG_SCOPE, SIFT_TEST_PHASE_COL_BUILD_SCAN, SIFT_TEST_PHASE_COL_BUILD_WRITE, SIFT_WRITE_BULK,
    SIFT_WRITE_SHARED, build_env_info, col_rel_info, colb_scan_report, colb_scan_watch, pg_build_heap_total,
    pg_make_row, pg_mem_assert_within, pg_mem_budget, pg_mem_init_sub, pg_progress_incr, pg_progress_update,
    pg_rel_nblocks, pg_test_phase_wait, pg_wt_begin, pg_wt_finish,
};
use crate::build::pg::spill::{
    colb_make_room, colb_open_finish, colb_segs_room, colb_spill_batch, colb_spill_finish, colb_spill_sample,
    colb_spill_start, colb_writer_begin, end_segment, next_gen, segs_sum,
};
use crate::build::ranges::sift_rs_colb_publish;
use crate::build::run::sift_rs_colb_budget;
use crate::build::sift_r3_bld_init_meta;
use crate::build::spill_orch::sift_rs_colb_flush_page;
use crate::common::check_host_st;
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowC, sift_cbatch_create, sift_cbatch_reset, sift_cbatch_trim};
use crate::core::order_bound::sift_colk_unit_rows;
use crate::dml::c_prims::child_ctx;
use crate::leaf::pg;
use crate::order::sift_rs_colk_write;
use crate::pagg::build::sift_cpagg_spec_keep;
use crate::root::pg_callbacks::{cur_mcxt, mcxt_create, palloc_cur, rel_meta_info};
use crate::root::rowkey::sift_col_track_on;
use crate::scope::fill::ScopeFillState;
use crate::scope::fill::{
    sift_rs_scope_fill_begin, sift_rs_scope_fill_members, sift_scope_cut, sift_scope_fill_fk_leaf, sift_scope_fill_hook,
};
use crate::scope::fill_expand::{SiftRsScopeFillExpandArgs, sift_rs_scope_fill_expand};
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
use sift_pg_base::pg_leaf;
pub(crate) fn colb_write_run(b: &mut ColBuild, last: bool) -> Result<(), SiftError> {
    let arr: Vec<*mut SiftColBatchC> = core::mem::take(&mut b.held);
    let n = arr.len() as i32;
    b.aim =
        if b.spill_aim > 0 { b.spill_aim } else { unsafe { sift_colk_run_rows(&*b.index, b.held_rows, arr.len()) } };
    let mut w = colb_writer_begin(b, b.budget)?;
    let wcxt = w.context().as_ptr();
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(wcxt) };
    let mut written = 0i32;
    let mut eb = SiftErrBuf::default();
    let ubase = if b.spill_final { b.unit_base } else { 0 };
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            sift_rs_colk_write(
                ptr::from_mut(&mut *w),
                arr.as_ptr(),
                n,
                b.r.schema,
                b.r.cut,
                b.r.ncut,
                sift_colk_unit_rows(b.aim),
                sift_pg_base::pg::context(wcxt),
                ubase,
                &mut written,
            )
        })
    };
    drop(_old_mcxt);
    b.w = Some(w);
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
        if let Some(cx) = b.heldcxt.as_mut() {
            cx.reset()?;
        }
    }
    if !last {
        colb_make_room(b)?;
    }
    Ok(())
}
unsafe fn colb_scope_feed(b: &mut ColBuild, src: &SiftColBatchC) -> Result<(), SiftError> {
    unsafe {
        for s in 0..b.scopes.len() {
            let fk_leaf = sift_scope_fill_fk_leaf(ScopeFillState::borrow(&*b.sfill), s as i32) as usize;
            let mut members = ptr::null();
            let mut eb = SiftErrBuf::default();
            let st1 = sift_rs_scope_fill_members(
                ScopeFillState::borrow_mut(&mut *b.sfill),
                s as i32,
                &*src,
                &mut members,
                &mut eb,
            );
            check_host_st(st1, &eb)?;
            let nrows = src.nrows;
            let nulls = (*src.col.add(fk_leaf)).nulls.words(nrows);
            let mut n = 0u32;
            let st2 = crate::guard::run_ffi(&mut eb, || {
                sift_rs_scope_fill_expand(SiftRsScopeFillExpandArgs {
                    st: ScopeFillState::borrow_mut(&mut *b.sfill),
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
            let scols = sb.r.scope_cols.add(s * crate::pagg::types::SIFT_COL_MAX_COLS);
            for i in 0..n as usize {
                pg::cbatch_add_scoped(
                    sb.batch.cast(),
                    ptr::from_ref(src).cast_mut().cast(),
                    *b.srow.add(i),
                    sb.scope_leaf,
                    *b.skey.add(i),
                    scols.cast(),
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
    unsafe { colb_scope_feed(b, &*cur_batch)? };
    if b.spill.is_some() {
        unsafe {
            colb_spill_batch(b, &*cur_batch)?;
            sift_cbatch_reset(b.batch, 0);
        }
        return Ok(());
    }
    if b.r.key_cut {
        let bef = unsafe { crate::pg::mcxt::mcxt_allocated(b.held_ptr(), true) as i64 } as usize;
        unsafe { sift_cbatch_trim(b.batch.as_mut())? };
        let held = unsafe { crate::pg::mcxt::mcxt_allocated(b.held_ptr(), true) as i64 } as usize;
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
        b.batch = unsafe { sift_cbatch_create(b.held_ptr(), b.r.schema) };
        return Ok(());
    }
    if b.w.is_none() {
        let gen_id = unsafe { next_gen(b)? };
        let minor = crate::root::am::sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
        let mut w = unsafe {
            SegWriter::begin(
                b.wt,
                gen_id,
                &*b.r.schema,
                b.r.policy.cast(),
                minor,
                sift_pg_base::pg::context(b.cxt),
                b.budget,
            )
        }?;
        if !b.fill.is_null() {
            unsafe { sift_rs_colw_set_fill(&mut w, b.fill.cast::<SiftColFillC>().as_mut()) }?;
        }
        sift_colw_set_index_rows(&mut w, b.total_rows);
        sift_rs_colw_set_preagg(&mut w, unsafe { &*b.r.pagg })?;
        b.w = Some(w);
    }
    let mut full = false;
    if let Some(w) = b.w.as_mut() {
        unsafe { sift_rs_colw_add(w, &*b.batch) }?;
        full = sift_colw_full(w);
    }
    if full {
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
    let b_ptr = ptr::from_mut(b);
    unsafe {
        sift_rs_colb_flush_page(
            sift_pg_base::guard::opt_slice_mut(b.rows, (b.nrows).max(0) as usize),
            b.nrows,
            SIFT_SB_SHIFT,
            ptr::addr_of_mut!(b.open).cast(),
            &env,
            &raw mut b.batch,
            || colb_flush_batch(&mut *b_ptr),
        )
    }?;
    b.pagecxt.reset()?;
    sift_pg_base::pg::check_interrupts()?;
    b.nrows = 0;
    Ok(())
}
pub(crate) fn colb_report_rows(b: &mut ColBuild) {
    let delta = (b.indexed - b.reported) as i64;
    pg_progress_incr(F1_PROGRESS_TUPLES_DONE, delta);
    b.reported = b.indexed;
}
impl BuildRows for ColBuild {
    fn row(&mut self, tid: &ItemPointerData, values: &[usize], nulls: &[bool]) -> Result<(), SiftError> {
        // SAFETY: a `CItemPointerData` is an `ItemPointerData`.
        let tid = unsafe { &*ptr::from_ref(tid).cast::<CItemPointerData>() };
        let b = self;
        let _ = unsafe { pg::invalidate(b.index.cast()) };
        let t = tid;
        let blk = ((u32::from(t.bi_hi)) << 16) | u32::from(t.bi_lo);
        if blk != b.page {
            flush_page(b)?;
            b.page = blk;
            b.pages_seen += 1;
        }
        if b.nrows == b.maxrows {
            let new_max = b
                .maxrows
                .checked_mul(2)
                .ok_or_else(|| SiftError::oom("column build row buffer capacity overflow", "Reduce rows per page."))?;
            let bytes = sift_pg_base::pg::mem::checked_array_bytes::<SiftColRowC>(new_max.max(1) as usize)?;
            b.rows = unsafe { crate::pg::repalloc_checked(b.rows.cast(), bytes)? }.cast();
            b.maxrows = new_max;
        }
        let mut row = SiftColRowC::default();
        unsafe {
            pg_make_row(b.r.cr, tid, values, nulls, &mut row, sift_pg_base::pg::context(b.tmpcxt))?;
            let dst = &mut *b.rows.add(b.nrows as usize);
            sift_rs_colb_copy_row(&*b.r.schema, &row, dst, sift_pg_base::pg::context(b.pagecxt.mcxt().as_ptr()));
            b.nrows += 1;
            let _ = crate::pg::mcxt::host_mcxt_reset(b.tmpcxt);
        }
        b.indexed += 1.0;
        if b.indexed - b.reported >= 1024.0 {
            colb_report_rows(b);
        }
        Ok(())
    }
}
unsafe fn heap_tuples_est(heap: &HostRel, pages: u32) -> Result<f64, SiftError> {
    let take = pages.min(64);
    let mut rows = 0u64;
    for i in 0..take {
        let blk = (u64::from(i) * u64::from(pages) / u64::from(take)) as u32;
        let r = unsafe { pg::scan_read_buffer(heap.as_ptr(), blk) }?;
        rows += r;
    }
    Ok(if take > 0 { rows as f64 * f64::from(pages) / f64::from(take) } else { 0.0 })
}
#[allow(clippy::too_many_arguments)]
unsafe fn colb_alloc(
    index: &HostRel,
    wt: *mut c_void,
    budget_in: usize,
    segs_in: *mut SiftSegEntry,
    segcap_in: c_int,
    shared: bool,
    nslots: c_int,
    scope: c_int,
    nscope: c_int,
) -> Result<Box<ColBuild>, SiftError> {
    unsafe {
        let cxt = mcxt_create(cur_mcxt().as_ref(), c"sift_col build", false)?;
        let parts = nslots * (1 + nscope);
        let mut r = col_rel_info(
            index,
            Some({
                use sift_pg_base::pg::McxtOps as _;
                sift_pg_base::pg::McxtRef::from_raw(cxt)
            }),
        )?;
        let mut scope_leaf = -1;
        if scope >= 0 {
            let nc = sift_scope_cut(r.cr, scope, r.cut);
            *r.ncut_ptr = nc;
            r.ncut = nc;
            r.key_cut = nc > 0;
            let scols = r.scope_cols.add(scope as usize * crate::pagg::types::SIFT_COL_MAX_COLS);
            sift_cpagg_spec_keep(
                &mut *r.pagg,
                r.schema.as_ref().map(F1SchemaView::from_ref),
                sift_pg_base::guard::opt_slice(scols, (&*r.schema).ncols()),
            );
            scope_leaf = *r.scope_leaf.add(scope as usize);
        }
        let pagecxt = mcxt_create(cxt.as_ref(), c"sift_col build page", false)?;
        // SAFETY: a new child of `cxt`, which the build deletes after its last use.
        let pagecxt = child_ctx(pagecxt)?;
        let tmpcxt = mcxt_create(cxt.as_ref(), c"sift_col build tuple", false)?;
        let env = build_env_info();
        let budget = if r.key_cut { budget_in } else { sift_rs_colb_budget(parts) };
        let run_cap = budget_in.max((env.maintenance_work_mem as usize) * 1024 * 11 / 16 / parts as usize);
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
        let (mut maxruns, mut heldcxt, mut lvl) = (0, None, ptr::null_mut());
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cxt);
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
                let rows_cxt = mcxt_create(cxt.as_ref(), c"sift_col build rows", false)?;
                // SAFETY: as for the page context.
                heldcxt = Some(child_ctx(rows_cxt)?);
                lvl = palloc_cur(maxruns as usize, true)?;
            }
            let rows = (palloc_cur(512 * size_of::<SiftColRowC>(), false)?).cast();
            let (segs, segcap) = if !segs_in.is_null() {
                (segs_in, segcap_in)
            } else {
                ((palloc_cur(16 * size_of::<SiftSegEntry>(), false)?).cast(), 16)
            };
            Ok((rows, segs, segcap))
        })();
        drop(_old_mcxt);
        let (rows, segs, segcap) = match alloc_res {
            Ok(v) => v,
            Err(e) => {
                let _ = crate::pg::mcxt::host_mcxt_delete(cxt);
                return Err(e);
            }
        };
        let batch = sift_cbatch_create(heldcxt.as_ref().map_or(cxt, |cx| cx.mcxt().as_ptr()), r.schema);
        let im = rel_meta_info(index)?;
        let heap = OpenRel::<TableRel>::open(im.indrelid, LockMode::ACCESS_SHARE)?.locked_to_commit();
        let hm = rel_meta_info(&heap);
        let est = hm.and_then(|m| {
            if m.is_heap_am {
                let pages = pg_rel_nblocks(&heap)?;
                let tuples = heap_tuples_est(&heap, pages)?;
                Ok((pages, tuples))
            } else {
                let re = pg::scan_table_relation_estimate_size(heap.as_ptr())?;
                Ok((re.0, re.1))
            }
        });
        drop(heap);
        let (pages, tuples) = match est {
            Ok(v) => v,
            Err(e) => {
                let _ = crate::pg::mcxt::host_mcxt_delete(cxt);
                return Err(e);
            }
        };
        let total_rows = if tuples >= u64::MAX as f64 { u64::MAX } else { tuples.max(0.0) as u64 };
        Ok(Box::new(ColBuild {
            index: index.as_ptr(),
            r,
            cxt,
            pagecxt,
            tmpcxt,
            heldcxt,
            wt,
            w: None,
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn colb_begin(
    index: &HostRel,
    wt: *mut c_void,
    budget: usize,
    segs: *mut SiftSegEntry,
    segcap: c_int,
    shared: bool,
    nslots: c_int,
    scopes: bool,
) -> Result<Box<ColBuild>, SiftError> {
    unsafe {
        let nscope = if scopes { col_rel_info(index, None)?.nscope } else { 0 };
        let eff_budget = if nscope > 0 { budget / (1 + nscope as usize) } else { budget };
        let mut b = colb_alloc(index, wt, eff_budget, segs, segcap, shared, nslots, -1, nscope)?;
        let rf = crate::conn::pg::fill::conn_fill_begin_rs(index, sift_pg_base::pg::context(b.cxt.cast()), b.share)?
            .map_or(ptr::null_mut(), ptr::from_mut);
        b.fill = rf.cast();
        if nscope > 0 {
            b.nscope = b.r.nscope;
            b.metagen = true;
            b.sfill = sift_rs_scope_fill_begin(
                {
                    let _h: *const sift_abi::HostRel = b.index;
                    _h.as_ref()
                },
                sift_pg_base::pg::context(b.cxt),
                b.share,
            )?;
            b.fill = sift_scope_fill_hook(&mut *b.sfill, b.fill, b.r.nconn).cast();
            for s in 0..b.nscope {
                let mut sb = colb_alloc(index, b.wt, b.budget, ptr::null_mut(), 0, false, 1, s, b.nscope)?;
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
    heap: &HostRel,
    info: &sift_abi::PgIndexInfo,
) -> Result<f64, SiftError> {
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(b.cxt) };
    let res = (|| -> Result<f64, SiftError> {
        if b.btree != 0 {
            let rii = unsafe { pg::ii_broken_hot_chain(info.as_ptr(), false, false) };
            let is_conc = rii.0;
            let rsn = pg::scan_register_snapshot(is_conc)?;
            let snap = rsn;
            let _ = unsafe { pg::ii_broken_hot_chain(info.as_ptr(), false, true) };
            let bt = b.btree;
            let tup_res = unsafe {
                colb_btree_scan(b, heap, info, sift_pg_base::pg::held(snap.cast::<sift_abi::HostSnap>()), bt, None)
            };
            let _ = unsafe { pg::scan_unregister_snapshot(snap.cast()) };
            tup_res
        } else {
            if b.r.key_cut || b.nscope > 0 {
                unsafe { colb_spill_sample(b, heap, info)? };
            }
            let index = unsafe { &*b.index };
            index_build_scan(heap, index, info, b, ScanRange::Whole)
        }
    })();
    drop(_old_mcxt);
    let tuples = res?;
    colb_report_rows(b);
    Ok(tuples)
}
pub(crate) unsafe fn colb_scan_sb(
    b: &mut ColBuild,
    heap: &HostRel,
    info: &sift_abi::PgIndexInfo,
    snapshot: &sift_abi::HostSnap,
    sb: u32,
    nblocks: u32,
) -> Result<f64, SiftError> {
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(b.cxt) };
    let st = sb << SIFT_SB_SHIFT;
    let cnt = SIFT_SB_PAGES.min(nblocks - st);
    let res = (|| -> Result<f64, SiftError> {
        let rsc = unsafe { pg::table_beginscan_strat(heap.as_ptr(), snapshot.as_ptr(), st, cnt) }?;
        let index = unsafe { &*b.index };
        index_build_scan(heap, index, info, b, ScanRange::Shared(rsc.cast()))
    })();
    drop(_old_mcxt);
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
        sift_pg_base::pg::pg_try_call(|| {
            crate::conn::pg::fill::sift_conn_fill_end(b.fill.cast::<crate::abi::bm::SiftColFillC>().as_mut())
        })?;
        for s in 0..b.scopes.len() {
            let rows = segs_sum(b.segments(), false);
            let entries = segs_sum(b.scopes[s].segments(), false);
            let before = segs_sum(b.segments(), true);
            let added = segs_sum(b.scopes[s].segments(), true);
            super::spill::sift_r3_ch_scope_report(&*b.index, s as i32, rows, entries, before, added)?;
        }
        for s in 0..b.scopes.len() {
            let sn = b.scopes[s].nsegs;
            let ssegs = b.scopes[s].segs;
            colb_segs_room(b, sn)?;
            sift_pg_base::guard::copy_opt(ssegs, b.segs.add(b.nsegs as usize), sn.max(0) as usize);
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
    // A writer deletes its own context, so it goes before the context around it.
    b.w = None;
    for mut sb in b.scopes.drain(..) {
        sb.w = None;
        let _ = unsafe { crate::pg::mcxt::host_mcxt_delete(sb.cxt) };
    }
    let _ = unsafe { crate::pg::mcxt::host_mcxt_delete(b.cxt) };
}
pub(crate) unsafe fn serial_build(
    heap: &HostRel,
    index: &HostRel,
    info: &sift_abi::PgIndexInfo,
    plan: Option<&BtPlan>,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let cr = col_rel_info(index, None)?;
        let key_cut = cr.key_cut || cr.nscope > 0;
        if key_cut {
            sift_r3_bld_init_meta(index, false)?;
        }
        let rii = pg::ii_broken_hot_chain(info.as_ptr(), false, false);
        let is_conc = rii.0;
        let wt = pg_wt_begin(index, if key_cut { SIFT_WRITE_SHARED } else { SIFT_WRITE_BULK })?;
        let mut b = colb_begin(index, wt, sift_rs_colb_budget(1), ptr::null_mut(), 0, false, 1, !is_conc)?;
        b.btree = plan.map_or(0, |bt| bt.btree);
        let rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()?;
        let acc = palloc_cur(rsz.u64s_4 as usize, true)?;
        let _rsl = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 3, p0: acc).try_run()?;
        let mut mt = SiftMemTrackerC::default();
        pg_mem_init_sub(
            &mut mt,
            c"col_build",
            {
                use sift_pg_base::pg::McxtOps as _;
                sift_pg_base::pg::McxtRef::from_raw(b.cxt)
            },
            pg_mem_budget(1),
        )?;
        let env = build_env_info();
        let run_res = (|| -> Result<(f64, c_int), SiftError> {
            colb_scan_watch(acc.cast());
            pg_build_heap_total(heap.as_ptr())?;
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_SCAN);
            pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_SCAN)?;
            let heap_tuples = if env.journal_empty { 0.0 } else { colb_scan(&mut b, heap, info)? };
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_WRITE);
            let nsegs = colb_end(&mut b)?;
            pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_WRITE)?;
            pg_mem_assert_within(&mut mt)?;
            Ok((heap_tuples, nsegs))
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
        let stamped = !is_conc && sift_col_track_on(index.as_ptr());
        sift_rs_colb_publish(index, sift_pg_base::guard::opt_slice_mut(b.segs, nsegs.max(0) as usize), stamped)?;
        colb_free(b);
        let rres = pg::build_alloc(heap_tuples, index_tuples)?;
        Ok(rres.cast())
    }
}
