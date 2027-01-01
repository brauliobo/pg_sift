use crate::abi::bm::{SIFT_ESET_ROWS, SiftMemTrackerC};
use crate::abi::consts::{SIFT_FMT_KNOWN, SIFT_FORMAT_MAJOR};
use crate::bm25::SiftSegEntry;
use crate::build::choose::sift_rs_bld_new_layout_refusal;
use crate::build::open_orch::sift_rs_colb_spill_leaf_of;
use crate::build::orch::check_old_segments;
use crate::build::pg::btree::{BtPlan, BtPricing, colb_btree_best, colb_btree_candidates, colb_seq_us};
use crate::build::pg::choices_par::col_final_name_impl;
use crate::build::pg::ops::{
    SIFT_WRITE_SHARED, build_env_info, col_rel_info, pg_mem_assert_within, pg_mem_budget, pg_mem_init_sub,
    pg_rel_nblocks, pg_wt_begin, pg_wt_finish,
};
use crate::build::pg::spill::colb_spill_fits;
use crate::build::ranges::sift_rs_colb_publish;
use crate::build::sift_r3_bld_init_meta;
use crate::build::spill_orch::rebuild_buffers;
use crate::build::{COLB_BTREE, COLB_OLD};
use crate::host::sift_index_quarantined;
use crate::leaf::pg;
use crate::root::pg_callbacks::{
    cstr_of, cur_mcxt, dir_read_snap, f1_limit_get, mcxt_create, pg_notice, rel_meta_info, xid_op,
};
use crate::seg_write::types::sift_colw_entry_leaves;
use core::ffi::{c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, HostRel, PgIndexInfo};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
const SIFT_COL_BTREE_WORKERS: i32 = 15;
struct ClsVer {
    self_tid: u64,
    next_tid: u64,
    file: u32,
    space: u32,
}
pub(crate) unsafe fn btree_old_pgclass_cb(ctx: *mut c_void, file: u32, space: u32, self_tid: u64, next_tid: u64) {
    let vers = unsafe { &mut *ctx.cast::<Vec<ClsVer>>() };
    vers.push(ClsVer { self_tid, next_tid, file, space });
}
pub(super) struct ColOld {
    view: *mut sift_abi::HostRel,
    in_segs: Vec<SiftSegEntry>,
    buffers: Vec<SiftSegEntry>,
    pub(super) why: Option<&'static str>,
    pub(super) rows: u64,
    pub(super) blocks: u32,
}
unsafe fn replaced_locator(index: &HostRel) -> Result<Option<(u32, u32, u32)>, SiftError> {
    unsafe {
        let mut vers: Vec<ClsVer> = Vec::new();
        let r = (pg::reindex_is_processing_index(index.as_ptr().cast(), true, ptr::from_mut(&mut vers).cast()))?;
        let (my_spc, my_db) = (r.1, r.2);
        let im = rel_meta_info(index)?;
        let mut cur_idx = match vers.iter().position(|v| v.self_tid == v.next_tid) {
            Some(i) if vers[i].file == im.relnum => i,
            _ => {
                return Err(SiftError::invariant(format!(
                    "sift: no current pg_class row names the file of index {}",
                    im.oid
                )));
            }
        };
        let prev_idx = loop {
            let cur_self = vers[cur_idx].self_tid;
            let found = vers.iter().position(|v| v.next_tid == cur_self && v.self_tid != cur_self);
            match found {
                Some(pi) if vers[pi].file == vers[cur_idx].file => cur_idx = pi,
                other => break other,
            }
        };
        Ok(prev_idx.map(|pi| {
            let spc = if vers[pi].space != 0 { vers[pi].space } else { my_spc };
            (spc, my_db, vers[pi].file)
        }))
    }
}
pub(super) unsafe fn open_old_index(
    heap: &HostRel,
    index: &HostRel,
    info: &PgIndexInfo,
) -> Result<Option<ColOld>, SiftError> {
    #[cfg(feature = "testing")]
    {
        crate::build::SIFT_TEST_COL_FROM_INDEX_USED.store(0, Ordering::Relaxed);
        if crate::build::SIFT_TEST_COL_FROM_INDEX_OFF.load(Ordering::Relaxed) {
            return Ok(None);
        }
    }
    let rii = unsafe { pg::ii_broken_hot_chain(info.as_ptr(), false, false) };
    if rii.0 {
        return Ok(None);
    }
    let rre = unsafe { pg::reindex_is_processing_index(index.as_ptr().cast(), false, core::ptr::null_mut()) }?;
    if !rre.0 {
        return Ok(None);
    }
    let im = rel_meta_info(index)?;
    let rh = unsafe { pg::get_heapam_table_am_routine(heap.as_ptr()) };
    if !im.indisvalid || !im.is_ready || !rh.2 {
        return Ok(None);
    }
    let Some((spc, db, relnum)) = (unsafe { replaced_locator(index)? }) else {
        return Ok(None);
    };
    let rvw = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let loc = sift_abi::ffi::CRelFileLocator { spc_oid: spc, db_oid: db, rel_number: relnum };
            sift_pg_col::am::index_api::sift_col_rel_file_view(index, &loc)
        })
    }?;
    let view = rvw;
    let mut o = ColOld { view: view.cast(), in_segs: Vec::new(), buffers: Vec::new(), why: None, rows: 0, blocks: 0 };
    let cr = col_rel_info(
        index,
        Some(unsafe {
            use sift_pg_base::pg::McxtOps as _;
            sift_pg_base::pg::McxtRef::from_raw(cur_mcxt())
        }),
    )?;
    let minor = crate::root::am::sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
    o.why = sift_rs_bld_new_layout_refusal(minor, cr.nscope, cr.nconn);
    if o.why.is_none() {
        let rpk = unsafe { pg::meta_peek_format(view) }?;
        if unsafe { sift_index_quarantined(view.cast()) } {
            o.why = Some("the index is out of service");
        } else if rpk.0 != SIFT_FMT_KNOWN as i32 || rpk.1 != u32::from(SIFT_FORMAT_MAJOR) {
            o.why = Some("the replaced index is not Format 1");
        } else {
            let (snap, segs, nsegs, _, _, _, _, _, _) = unsafe { dir_read_snap(&*view.cast(), 1, false, false)? };
            let cx = unsafe { mcxt_create(cur_mcxt().as_ref(), c"sift_col from-index check", true)? };
            let chk_res = (|| -> Result<(), SiftError> {
                let seg_cx = unsafe {
                    crate::root::pg_callbacks::mcxt_create_mem(
                        sift_pg_base::pg::context(cx),
                        c"sift_col from-index check segment",
                    )?
                };
                // SAFETY: the context is new and only this owner has it; `cx` is deleted after it.
                let mut seg_cx = unsafe { sift_pg_base::pg::PgMemCtx::from_owned(seg_cx) }
                    .ok_or_else(|| SiftError::invariant("missing segment context"))?;
                let next_xid = xid_op(3)?;
                let checked = unsafe {
                    check_old_segments(&*o.view, &cr, &mut seg_cx, opt_slice(segs, nsegs.max(0) as usize), next_xid)?
                };
                o.in_segs = checked.inputs;
                o.buffers = checked.buffers;
                o.rows = checked.rows;
                o.why = checked.refusal;
                Ok(())
            })();
            unsafe {
                let _ = crate::pg::mcxt::host_mcxt_delete(cx);
                if !snap.is_null() {
                    crate::execution_kernels::sift_dir_free(snap.cast());
                }
            }
            chk_res?;
        }
    }
    o.blocks = pg_rel_nblocks(unsafe { &*view.cast() })?;
    Ok(Some(o))
}
impl Drop for ColOld {
    fn drop(&mut self) {
        let _ = unsafe {
            sift_pg_base::pg::pg_try_call(|| sift_pg_col::am::index_api::sift_col_rel_file_view_close(&*self.view))
        };
    }
}
pub(super) unsafe fn colb_old_build(heap: &HostRel, index: &HostRel, o: &mut ColOld) -> Result<*mut c_void, SiftError> {
    unsafe {
        let cx = mcxt_create(cur_mcxt().as_ref(), c"sift_col from-index", false)?;
        let res = (|| -> Result<*mut c_void, SiftError> {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let mut mt = SiftMemTrackerC::default();
            let cx_r = {
                use sift_pg_base::pg::McxtOps as _;
                sift_pg_base::pg::McxtRef::from_raw(cx)
            };
            pg_mem_init_sub(&mut mt, c"col_from_index", cx_r, pg_mem_budget(1))?;
            let cr = col_rel_info(index, Some(cx_r))?;
            #[cfg(feature = "testing")]
            if crate::build::SIFT_TEST_COL_FROM_INDEX_MUTANT.load(Ordering::Relaxed) == 1 {
                o.buffers.clear();
            }
            let n_base = o.in_segs.len();
            let mut in_arr = Vec::with_capacity((n_base + o.buffers.len()).max(1));
            in_arr.extend_from_slice(&o.in_segs);
            sift_r3_bld_init_meta(index, false)?;
            let pending = if o.buffers.is_empty() {
                None
            } else {
                let wt = sift_pg_base::pg::borrow::PgRef::from_raw(pg_wt_begin(index, SIFT_WRITE_SHARED)?.cast())
                    .ok_or_else(|| SiftError::invariant("missing write target for index rebuild"))?;
                let extents = rebuild_buffers(index, &*o.view, wt, cx_r, &cr, &o.buffers, &mut in_arr)?;
                Some((wt, extents))
            };
            let rmf = sift_pg_base::pg::pg_try_call(|| {
                let mut nout = 0;
                let made = crate::maint::maintenance_exports::sift_col_merge_from(
                    index,
                    &*o.view,
                    &in_arr,
                    n_base as i32,
                    &mut nout,
                );
                (made, nout)
            })?;
            let (out_segs, nout) = (rmf.0.cast::<SiftSegEntry>(), rmf.1);
            if let Some((wt, mut extents)) = pending {
                let rel = if extents.is_empty() { ptr::null_mut() } else { extents.as_mut_ptr().cast() };
                pg::wt_release(wt.as_ptr(), rel, extents.len() as i32)?;
                pg_wt_finish(wt.as_ptr())?;
            }
            let rows = in_arr.iter().map(|e| e.ndocs as f64).sum::<f64>();
            sift_rs_colb_publish(index, sift_pg_base::guard::opt_slice_mut(out_segs, nout.max(0) as usize), false)?;
            let rh = pg::get_heapam_table_am_routine(heap.as_ptr());
            let heap_tuples = if rh.3 >= 0.0 { rh.3 } else { rows };
            pg_mem_assert_within(&mut mt)?;
            drop(_mcxt);
            let rres = pg::build_alloc(heap_tuples, rows)?;
            #[cfg(feature = "testing")]
            crate::build::SIFT_TEST_COL_FROM_INDEX_USED.store(1, Ordering::Relaxed);
            Ok(rres.cast())
        })();
        let _ = crate::pg::mcxt::host_mcxt_delete(cx);
        res
    }
}
pub(crate) struct RebuildInit {
    pub(crate) pcx: *mut HostMemCtx,
    pub(crate) caller: *mut HostMemCtx,
    pub(crate) guard: Option<sift_pg_base::pg::PgMcxtGuard>,
    pub(crate) participants: i32,
    pub(crate) hblks: u32,
    pub(crate) rows: u64,
    pub(crate) sp_leaves: i32,
    pub(crate) early: bool,
    pub(crate) key_cut: bool,
}
pub(crate) unsafe fn begin_rebuild(
    heap: &HostRel,
    index: &HostRel,
    info: &PgIndexInfo,
    force_heap: bool,
) -> Result<RebuildInit, SiftError> {
    let caller = cur_mcxt();
    let pcx = unsafe { mcxt_create(caller.as_ref(), c"sift_col build choose", true)? };
    let rii = unsafe { pg::ii_broken_hot_chain(info.as_ptr(), false, false) };
    let rsp = unsafe { pg::scan_scope_specs(index.as_ptr()) }?;
    let par = rii.2 > 0 && rsp.is_null();
    let env = build_env_info();
    let early = force_heap || env.journal_empty;
    let cr = col_rel_info(index, None)?;
    let (mut hblks, mut rows, mut sp_leaves) = (0, 0, 0);
    let mut guard = None;
    if !early {
        let rest = unsafe { pg::scan_table_relation_estimate_size(heap.as_ptr()) }?;
        rows = rest.1.max(0.0) as u64;
        hblks = pg_rel_nblocks(heap)?;
        let lim = f1_limit_get(c"eset_rows", SIFT_ESET_ROWS as i64) as u64;
        let mut ords = 0;
        sp_leaves = if rows > lim { unsafe { sift_colw_entry_leaves(&*cr.pagg, cr.ncols, &mut ords) } } else { 0 };
        guard = Some(unsafe { sift_pg_base::pg::PgMcxtGuard::switch(pcx) });
    }
    Ok(RebuildInit {
        pcx,
        caller,
        guard,
        participants: if par { 1 + rii.2.min(SIFT_COL_BTREE_WORKERS) } else { 1 },
        hblks,
        rows,
        sp_leaves,
        early,
        key_cut: cr.key_cut,
    })
}
impl ColOld {
    pub(super) fn sequential_cost(&self, index: &HostRel) -> Result<f64, SiftError> {
        if let Some(why_s) = self.why {
            let im = rel_meta_info(index)?;
            let inm = unsafe { sift_pg_base::guard::cstr_or_empty(im.name) };
            let cm = cstr_of(&format!("sift_col index \"{inm}\" is built from the heap: {why_s}"));
            let _ = unsafe { pg::build_log(false, cm.as_ptr().cast()) };
            return Ok(0.0);
        }
        unsafe { colb_seq_us(&*self.view) }
    }
}
#[derive(Default)]
pub(crate) struct ReusePlanResult {
    pub(crate) btree: Option<Box<BtPlan>>,
    pub(crate) btrees: String,
    pub(crate) files_priced: bool,
    pub(crate) no_room: bool,
    pub(crate) room_mb: f64,
}
pub(super) unsafe fn compute_reuse_plan(
    heap: &HostRel,
    index: &HostRel,
    info: &PgIndexInfo,
    init: &RebuildInit,
    old_us: f64,
    heap_floor_us: f64,
) -> Result<ReusePlanResult, SiftError> {
    let mut out = ReusePlanResult::default();
    let (rows, hblks, participants, caller) = (init.rows, init.hblks, init.participants, init.caller);
    let budget = unsafe { super::run::sift_rs_colb_budget(1) };
    let cr = col_rel_info(index, None)?;
    if unsafe { sift_rs_colb_spill_leaf_of(&*cr.schema, cr.cut(), u64::from(hblks), rows, budget) } >= 0 {
        let mut nm = String::new();
        let mut price = BtPricing { old_us, heap_floor_us, ..BtPricing::default() };
        let cands = unsafe { colb_btree_candidates(index, heap, info)? };
        if let Some(bt) = unsafe {
            colb_btree_best(
                heap,
                index,
                info,
                &cands,
                rows,
                participants,
                sift_pg_base::pg::context(caller),
                &mut nm,
                &mut price,
            )?
        } {
            out.btrees = nm;
            out.files_priced = price.files_priced;
            if price.files_priced {
                let mut al = 0.0;
                out.no_room = !colb_spill_fits(bt.spool_mb * 1_048_576.0, &mut al);
                out.room_mb = al / 1_048_576.0;
            }
            out.btree = Some(bt);
        }
    }
    Ok(out)
}
pub(super) fn say_build_source(
    index: &HostRel,
    det: &str,
    bt_name: &str,
    src: c_int,
    no_room: bool,
    heap_mb: f64,
    room_mb: f64,
) -> Result<(), SiftError> {
    let nm = col_final_name_impl(index)?;
    let nm = nm.to_str().unwrap_or("");
    let hint = "SET sift.col_build_source = heap reads the heap, as releases before 5.1 did.";
    if src == COLB_OLD {
        pg_notice(
            &format!("sift_col index \"{nm}\": rows taken from the index it replaces, no heap read and no row files"),
            Some(det),
            Some(hint),
        )
    } else if src == COLB_BTREE && no_room {
        pg_notice(
            &format!(
                "sift_col index \"{nm}\": no room for the key ranges' files, heap read through the btree \"{bt_name}\""
            ),
            Some(&format!(
                "The key ranges need about {heap_mb:.0} MB of temporary files, {room_mb:.0} MB are allowed. {det}"
            )),
            Some(hint),
        )
    } else if src == COLB_BTREE {
        pg_notice(
            &format!("sift_col index \"{nm}\": heap read through the btree \"{bt_name}\" in key order, no row files"),
            Some(det),
            Some(hint),
        )
    } else {
        pg_notice(
            &format!("sift_col index \"{nm}\": the heap is read, which costs less than the other sources of rows"),
            Some(det),
            Some(hint),
        )
    }
}
pub(super) fn finish_choose_mem(init: &mut RebuildInit) -> Result<(), SiftError> {
    let mut mt = SiftMemTrackerC::default();
    drop(init.guard.take());
    unsafe {
        let cx_r = {
            use sift_pg_base::pg::McxtOps as _;
            sift_pg_base::pg::McxtRef::from_raw(init.pcx)
        };
        pg_mem_init_sub(&mut mt, c"col_build_choose", cx_r, pg_mem_budget(1))?;
        pg_mem_assert_within(&mut mt)
    }
}
impl Drop for RebuildInit {
    fn drop(&mut self) {
        drop(self.guard.take());
        let _ = unsafe { crate::pg::mcxt::host_mcxt_delete(self.pcx) };
    }
}
