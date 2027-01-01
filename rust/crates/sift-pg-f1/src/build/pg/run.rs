use crate::abi::F1SchemaView;
use crate::abi::bm::SiftMemTrackerC;
use crate::abi::pg_req::ParallelWorker;
use crate::build::pg::ops::{ScanRange, index_build_scan};
use sift_pg_base::pg::build_scan::BuildRows;
use sift_pg_base::pg::{LockMode, OpenRel, TableRel};
use sift_pg_sys::pg::ItemPointerData;

use crate::build::open_orch::open_take_inner;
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
    colb_spill_start, colb_writer_begin, end_segment, segs_sum,
};
use crate::build::ranges::sift_rs_colb_publish;
use crate::build::run::sift_rs_colb_budget;
use crate::build::sift_r3_bld_init_meta;
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowC, sift_cbatch_create, sift_cbatch_reset, sift_cbatch_trim};
use crate::core::order_bound::sift_colk_unit_rows;
use crate::leaf::pg;
use crate::order::sift_rs_colk_write;
use crate::pagg::build::sift_cpagg_spec_keep;
use crate::root::pg_callbacks::{mcxt_create, palloc_cur, rel_meta_info};
use crate::root::rowkey::sift_col_track_on;
use crate::scope::fill::ScopeFillState;
use crate::scope::fill::{
    sift_rs_scope_fill_begin, sift_rs_scope_fill_members, sift_scope_cut, sift_scope_fill_fk_leaf, sift_scope_fill_hook,
};
use crate::scope::fill_expand::for_each_scope_entry;
use crate::seg_write::sift_rs_colw_add;
use crate::seg_write::types::sift_colw_full;
use crate::store::eng::sift_colk_run_rows;
use core::ffi::c_int;
use core::mem::ManuallyDrop;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::HostRel;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::pg_leaf;
pub(crate) fn colb_write_run(b: &mut ColBuild<'_>, last: bool) -> Result<(), SiftError> {
    let arr: Vec<ptr::NonNull<SiftColBatchC>> = core::mem::take(&mut b.held);
    b.aim = if b.spill_aim > 0 { b.spill_aim } else { sift_colk_run_rows(b.index, b.held_rows, arr.len()) };
    let mut w = colb_writer_begin(b, b.budget)?;
    let wcxt = w.context().as_ptr();
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(wcxt) };
    let ubase = if b.spill_final { b.unit_base } else { 0 };
    let written = unsafe {
        sift_rs_colk_write(
            &mut w,
            arr.iter().map(|b| b.as_ref()),
            b.r.schema(),
            b.r.cut(),
            sift_colk_unit_rows(b.aim),
            &*wcxt,
            ubase,
        )
    };
    drop(_old_mcxt);
    b.w = Some(w);
    let written = written?;
    if b.spill_final {
        b.unit_base += written as u32;
    }
    unsafe {
        sift_colb_peak_note();
        end_segment(b)?;
        b.lvl[b.segs.len() - 1] = 0;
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
unsafe fn colb_scope_feed(b: &mut ColBuild<'_>, src: &SiftColBatchC) -> Result<(), SiftError> {
    unsafe {
        let Some(mut scope) = b.sfill else { return Ok(()) };
        for s in 0..b.scopes.len() {
            let fk_leaf = sift_scope_fill_fk_leaf(ScopeFillState::borrow(scope.as_ref()), s as i32) as usize;
            let members =
                sift_rs_scope_fill_members(ScopeFillState::borrow_mut(scope.as_mut()), s as i32, src)?.as_ptr();
            let nrows = src.nrows;
            let nulls = (*src.col.add(fk_leaf)).nulls.words(nrows);
            let sb = &mut *b.scopes[s];
            (*sb.batch.as_ptr()).keyed = true;
            (*sb.batch.as_ptr()).unsorted = true;
            let scols = sb.r.scope_cols.as_ref()[s].as_ptr();
            for_each_scope_entry(
                ScopeFillState::borrow_mut(scope.as_mut()),
                s,
                sift_pg_base::guard::opt_slice(members, nrows as usize),
                nulls,
                |row, key| {
                    pg::cbatch_add_scoped(
                        sb.batch.as_ptr().cast(),
                        ptr::from_ref(src).cast(),
                        row,
                        sb.scope_leaf,
                        key,
                        scols.cast(),
                    )?;
                    Ok(())
                },
            )?;
            colb_flush_batch(sb)?;
        }
        Ok(())
    }
}
pub(crate) fn colb_flush_batch(b: &mut ColBuild<'_>) -> Result<(), SiftError> {
    if unsafe { (*b.batch.as_ptr()).nrows } == 0 {
        return Ok(());
    }
    unsafe { sift_colb_peak_note() };
    let cur_batch = b.batch.as_ptr();
    unsafe { colb_scope_feed(b, &*cur_batch)? };
    if b.spill.is_some() {
        unsafe {
            colb_spill_batch(b, &*cur_batch)?;
            sift_cbatch_reset(b.batch.as_ptr(), 0);
        }
        return Ok(());
    }
    if b.r.key_cut {
        let bef = unsafe { crate::pg::mcxt::mcxt_allocated(b.held_context()?.as_ptr(), true) as i64 } as usize;
        unsafe { sift_cbatch_trim(Some(b.batch.as_mut()))? };
        let held = unsafe { crate::pg::mcxt::mcxt_allocated(b.held_context()?.as_ptr(), true) as i64 } as usize;
        b.trimmed += bef.saturating_sub(held);
        b.held.push(b.batch);
        b.held_rows += u64::from(unsafe { (*b.batch.as_ptr()).nrows });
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
        b.replace_batch()?;
        return Ok(());
    }
    if b.w.is_none() {
        let w = super::spill::begin_segment(b, b.budget)?;
        b.w = Some(w);
    }
    let mut full = false;
    if let Some(w) = b.w.as_mut() {
        unsafe { sift_rs_colw_add(w, &*b.batch.as_ptr()) }?;
        full = sift_colw_full(w);
    }
    if full {
        end_segment(b)?;
    }
    unsafe { sift_cbatch_reset(b.batch.as_ptr(), 0) };
    Ok(())
}
fn flush_page(b: &mut ColBuild<'_>) -> Result<(), SiftError> {
    if b.rows.is_empty() {
        return Ok(());
    }
    let mut rows = core::mem::take(&mut b.rows);
    sift_host::sort::sort_by_key(&mut rows, |r| (r.tid.bi_hi, r.tid.bi_lo, r.tid.ip_posid));
    for row in rows.drain(..) {
        unsafe {
            if let Some(mut open) = b.open.take() {
                open_take_inner(b, &mut open, &row)?;
                b.open = Some(open);
                continue;
            }
            let sb = ((u32::from(row.tid.bi_hi) << 16) | u32::from(row.tid.bi_lo)) >> SIFT_SB_SHIFT;
            if (*b.batch.as_ptr()).nrows > 0 && (*b.batch.as_ptr()).sb != sb {
                colb_flush_batch(b)?
            }
            if (*b.batch.as_ptr()).nrows == 0 && (*b.batch.as_ptr()).sb != sb {
                sift_cbatch_reset(b.batch.as_ptr(), sb)
            }
            sift_pg_base::host_result!(crate::core::batch_copy::sift_rs_cbatch_add_ver(b.batch.as_ptr(), &row, 0, 0))?;
        }
    }
    b.rows = rows;
    b.pagecxt.reset()?;
    sift_pg_base::pg::check_interrupts()?;
    Ok(())
}
pub(crate) fn colb_report_rows(b: &mut ColBuild<'_>) -> Result<(), SiftError> {
    let delta = (b.indexed - b.reported) as i64;
    pg_progress_incr(F1_PROGRESS_TUPLES_DONE, delta)?;
    b.reported = b.indexed;
    Ok(())
}
impl BuildRows for ColBuild<'_> {
    fn row(&mut self, tid: &ItemPointerData, values: &[usize], nulls: &[bool]) -> Result<(), SiftError> {
        // SAFETY: a `CItemPointerData` is an `ItemPointerData`.
        let tid = unsafe { &*ptr::from_ref(tid).cast::<CItemPointerData>() };
        let b = self;
        unsafe { pg::invalidate(b.index.as_ptr().cast()) }?;
        let t = tid;
        let blk = ((u32::from(t.bi_hi)) << 16) | u32::from(t.bi_lo);
        if blk != b.page {
            flush_page(b)?;
            b.page = blk;
            b.pages_seen += 1;
        }
        let mut row = SiftColRowC::default();
        unsafe {
            pg_make_row(b.r.cr.as_ref(), tid, values, nulls, &mut row, b.tmpcxt.mcxt())?;
            let mut dst = SiftColRowC::default();
            sift_rs_colb_copy_row(b.r.schema(), &row, &mut dst, b.pagecxt.mcxt());
            b.rows.push(dst);
            b.tmpcxt.reset()?;
        }
        b.indexed += 1.0;
        if b.indexed - b.reported >= 1024.0 {
            colb_report_rows(b)?;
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
unsafe fn colb_alloc<'i>(
    index: &'i HostRel,
    wt: &'i sift_abi::HostWriteTarget,
    budget_in: usize,
    segcap_in: c_int,
    shared: bool,
    nslots: c_int,
    scope: c_int,
    nscope: c_int,
) -> Result<Box<ColBuild<'i>>, SiftError> {
    unsafe {
        let owner = mcxt_create(crate::pg::mcxt_current().as_ref(), c"sift_col build", false)?;
        let cxt = owner.mcxt().as_ptr();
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
            let nc = sift_scope_cut(r.cr.as_ref(), scope, &mut *r.cut.as_ptr().cast::<[i32; 2]>());
            *r.ncut_ptr.as_mut() = nc;
            r.ncut = nc;
            r.key_cut = nc > 0;
            let scols = &r.scope_cols.as_ref()[scope as usize];
            sift_cpagg_spec_keep(
                r.pagg.as_mut(),
                Some(F1SchemaView::from_ref(r.schema.as_ref())),
                &scols[..r.schema.as_ref().ncols()],
            );
            scope_leaf = r.scope_leaf.as_ref()[scope as usize];
        }
        let pagecxt = ManuallyDrop::new(mcxt_create(cxt.as_ref(), c"sift_col build page", false)?);
        let tmpcxt = ManuallyDrop::new(mcxt_create(cxt.as_ref(), c"sift_col build tuple", false)?);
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
        let (mut maxruns, mut heldcxt) = (0, None);
        if r.key_cut {
            maxruns = ((SIFT_COL_BUILD_RUNS as i32) / parts).max(3);
            #[cfg(feature = "testing")]
            {
                let br = crate::build::SIFT_TEST_COL_BUILD_RUNS.load(Ordering::Relaxed);
                if br > 0 {
                    maxruns = (br / (1 + nscope)).max(3);
                }
            }
            heldcxt = Some(ManuallyDrop::new(mcxt_create(cxt.as_ref(), c"sift_col build rows", false)?));
        }
        let batch = sift_cbatch_create(heldcxt.as_ref().map_or(cxt, |cx| cx.mcxt().as_ptr()), r.schema.as_ptr());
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
        let (pages, tuples) = est?;
        let total_rows = if tuples >= u64::MAX as f64 { u64::MAX } else { tuples.max(0.0) as u64 };
        Ok(Box::new(ColBuild {
            index,
            r,
            cxt: owner,
            pagecxt,
            tmpcxt,
            heldcxt,
            wt,
            w: None,
            fill: None,
            sfill: None,
            batch: ptr::NonNull::new(batch).ok_or_else(|| SiftError::invariant("missing initial build batch"))?,
            held: Vec::new(),
            held_rows: 0,
            trimmed: 0,
            rows: Vec::with_capacity(512),
            page: INVALID_BLOCK_NUMBER,
            pages_seen: 0,
            indexed: 0.0,
            reported: 0.0,
            segs: Vec::new(),
            segcap: if shared { segcap_in as usize } else { super::ops::SIFT_DIR_WIDE_MAX_I32 as usize },
            shared,
            metagen: false,
            budget,
            run_cap,
            maxruns,
            lvl: vec![0; maxruns as usize],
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
            open: None,
            spill: None,
            ksample: Vec::new(),
            btree: 0,
            scope_leaf,
            nscope: 0,
            scopes: Vec::new(),
        }))
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn colb_begin<'i>(
    index: &'i HostRel,
    wt: &'i sift_abi::HostWriteTarget,
    budget: usize,
    segcap: c_int,
    shared: bool,
    nslots: c_int,
    scopes: bool,
) -> Result<Box<ColBuild<'i>>, SiftError> {
    unsafe {
        let nscope = if scopes { col_rel_info(index, None)?.nscope } else { 0 };
        let eff_budget = if nscope > 0 { budget / (1 + nscope as usize) } else { budget };
        let mut b = colb_alloc(index, wt, eff_budget, segcap, shared, nslots, -1, nscope)?;
        b.fill = crate::conn::pg::fill::conn_fill_begin_rs(index, b.cxt.mcxt(), b.share)?
            .map(|conn| ptr::NonNull::from(conn).cast());
        if nscope > 0 {
            b.nscope = b.r.nscope;
            b.metagen = true;
            let scope = sift_rs_scope_fill_begin(Some(index), b.cxt.mcxt(), b.share)?
                .ok_or_else(|| SiftError::invariant("missing scope state"))?;
            let hook = sift_scope_fill_hook(scope, b.fill.as_mut().map(|p| p.as_mut()), b.r.nconn);
            b.fill = Some(ptr::NonNull::from(hook));
            b.sfill = Some(ptr::NonNull::from(scope));
            for s in 0..b.nscope {
                let mut sb = colb_alloc(index, b.wt, b.budget, 0, false, 1, s, b.nscope)?;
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
    b: &mut ColBuild<'_>,
    heap: &HostRel,
    info: &sift_abi::PgIndexInfo,
) -> Result<f64, SiftError> {
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(b.cxt.mcxt().as_ptr()) };
    let res = (|| -> Result<f64, SiftError> {
        if b.btree != 0 {
            let rii = unsafe { pg::ii_broken_hot_chain(info.as_ptr(), false, false) };
            let is_conc = rii.0;
            use sift_pg_base::pg::RegisteredSnap;
            let snap = if is_conc { RegisteredSnap::transaction()? } else { RegisteredSnap::latest()? };
            unsafe { pg::ii_broken_hot_chain(info.as_ptr(), false, true) };
            unsafe { colb_btree_scan(b, heap, info, &snap, b.btree, None) }
        } else {
            if b.r.key_cut || b.nscope > 0 {
                unsafe { colb_spill_sample(b, heap, info)? };
            }
            let index = b.index;
            index_build_scan(heap, index, info, b, ScanRange::Whole)
        }
    })();
    drop(_old_mcxt);
    let tuples = res?;
    colb_report_rows(b)?;
    Ok(tuples)
}
pub(crate) unsafe fn colb_scan_sb(
    b: &mut ColBuild<'_>,
    heap: &HostRel,
    info: &sift_abi::PgIndexInfo,
    snapshot: &sift_abi::HostSnap,
    sb: u32,
    nblocks: u32,
) -> Result<f64, SiftError> {
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(b.cxt.mcxt().as_ptr()) };
    let st = sb << SIFT_SB_SHIFT;
    let cnt = SIFT_SB_PAGES.min(nblocks - st);
    let res = (|| -> Result<f64, SiftError> {
        let rsc = unsafe { pg::table_beginscan_strat(heap.as_ptr(), snapshot.as_ptr(), st, cnt) }?;
        let index = b.index;
        index_build_scan(heap, index, info, b, ScanRange::Shared(rsc.cast()))
    })();
    drop(_old_mcxt);
    let tuples = res?;
    pg_progress_incr(PROGRESS_SCAN_BLOCKS_DONE, i64::from(cnt))?;
    colb_report_rows(b)?;
    Ok(tuples)
}
fn finish_runs(b: &mut ColBuild<'_>) -> Result<(), SiftError> {
    if b.open.is_some() {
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
pub(crate) fn colb_end(b: &mut ColBuild<'_>) -> Result<c_int, SiftError> {
    unsafe {
        flush_page(b)?;
        colb_flush_batch(b)?;
        finish_runs(b)?;
        for sb in &mut b.scopes {
            finish_runs(sb)?;
        }
        sift_pg_base::pg::pg_try_call(|| crate::conn::pg::fill::sift_conn_fill_end(b.fill.map(|mut f| f.as_mut())))?;
        for s in 0..b.scopes.len() {
            let rows = segs_sum(&b.segs, false);
            let entries = segs_sum(&b.scopes[s].segs, false);
            let before = segs_sum(&b.segs, true);
            let added = segs_sum(&b.scopes[s].segs, true);
            super::spill::sift_r3_ch_scope_report(b.index, s as i32, rows, entries, before, added)?;
        }
        for s in 0..b.scopes.len() {
            colb_segs_room(b, b.scopes[s].segs.len())?;
            for e in &mut b.scopes[s].segs {
                e.flags |= SIFT_SEG_SCOPE;
                e.pad = s as u32;
            }
            b.segs.append(&mut b.scopes[s].segs);
        }
        colb_report_rows(b)?;
    }
    Ok(b.segs.len() as i32)
}
pub(crate) unsafe fn serial_build(
    heap: &HostRel,
    index: &HostRel,
    info: &sift_abi::PgIndexInfo,
    plan: Option<&BtPlan>,
) -> Result<crate::build::pg::ops::BuildResult, SiftError> {
    unsafe {
        let cr = col_rel_info(index, None)?;
        let key_cut = cr.key_cut || cr.nscope > 0;
        if key_cut {
            sift_r3_bld_init_meta(index, false)?;
        }
        let rii = pg::ii_broken_hot_chain(info.as_ptr(), false, false);
        let is_conc = rii.0;
        let wt = pg_wt_begin(index, if key_cut { SIFT_WRITE_SHARED } else { SIFT_WRITE_BULK })?;
        let mut b = colb_begin(index, wt, sift_rs_colb_budget(1), 0, false, 1, !is_conc)?;
        b.btree = plan.map_or(0, |bt| bt.btree);
        let rsz = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 7).try_run()?;
        let acc = palloc_cur(rsz.u64s_4 as usize, true)?.as_mut_ptr().cast::<u8>();
        let _rsl = pg_leaf!(ParallelWorker; i32s_0: 0, i32s_1: 6, i32s_2: 3, p0: acc).try_run()?;
        let mut mt = SiftMemTrackerC::default();
        pg_mem_init_sub(
            &mut mt,
            c"col_build",
            {
                use sift_pg_base::pg::McxtOps as _;
                sift_pg_base::pg::McxtRef::from_raw(b.cxt.mcxt().as_ptr())
            },
            pg_mem_budget(1)?,
        )?;
        let env = build_env_info();
        let run_res = (|| -> Result<(f64, c_int), SiftError> {
            colb_scan_watch(acc.cast::<sift_abi::handles::ColScanAcc>().as_ref());
            pg_build_heap_total(heap.as_ptr())?;
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_SCAN)?;
            pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_SCAN)?;
            let heap_tuples = if env.journal_empty { 0.0 } else { colb_scan(&mut b, heap, info)? };
            pg_progress_update(F1_PROGRESS_SUBPHASE, SIFT_COL_PHASE_WRITE)?;
            let nsegs = colb_end(&mut b)?;
            pg_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_WRITE)?;
            pg_mem_assert_within(&mut mt)?;
            Ok((heap_tuples, nsegs))
        })();
        colb_scan_watch(None);
        let (heap_tuples, _) = run_res?;
        colb_scan_report(
            index,
            acc.cast::<sift_abi::handles::ColScanAcc>()
                .as_ref()
                .ok_or_else(|| SiftError::invariant("missing scan stats"))?,
        )?;
        let index_tuples = b.indexed;
        if !key_cut {
            let hash = b.r.schema().hash;
            pg::store_init_meta_ex(wt.as_ptr().cast(), hash)?;
        }
        pg_wt_finish(wt.as_ptr().cast())?;
        let stamped = !is_conc && sift_col_track_on(index.as_ptr());
        sift_rs_colb_publish(index, &mut b.segs, stamped)?;
        drop(b);
        let rres = pg::build_alloc(heap_tuples, index_tuples)?;
        core::ptr::NonNull::new(rres.cast()).ok_or_else(|| SiftError::invariant("missing build result"))
    }
}
