use crate::abi::bm::{SIFT_ESET_ROWS, SiftMemTrackerC};
use crate::abi::consts::{SIFT_FMT_KNOWN, SIFT_FORMAT_MAJOR};
use crate::amscan::pg::status_from_res;
use crate::bm25::SiftSegEntry;
use crate::build::choose::sift_rs_bld_new_layout_refusal;
use crate::build::open_orch::sift_rs_colb_spill_leaf_of;
use crate::build::orch::sift_rs_colb_old_check_segs;
use crate::build::pg::btree::{
    BtPlan, BtPricing, colb_btree_best, colb_btree_build_par, colb_btree_candidates, colb_seq_us,
};
use crate::build::pg::choices_par::col_final_name_impl;
use crate::build::pg::ops::{
    SIFT_WRITE_SHARED, build_env_info, col_rel_info, pg_mem_assert_within, pg_mem_budget,
    pg_mem_init_sub, pg_rel_nblocks, pg_wt_begin, pg_wt_finish,
};
use crate::build::pg::spill::colb_spill_fits;
use crate::build::ranges::{sift_rs_colb_init_meta, sift_rs_colb_publish};
use crate::build::spill_orch::sift_rs_colb_old_build_bufs;
use crate::build::{COLB_BTREE, COLB_OLD};
use crate::core::SiftColBatchC;
use crate::host::sift_index_quarantined;
use crate::leaf::pg;
use crate::root::pg_callbacks::{
    cstr_of, cur_mcxt, dir_read_snap, f1_limit_get, mcxt_create, mcxt_delete, pg_notice, pstrdup,
    rel_meta_info, xid_op,
};
use crate::seg_write::types::sift_colw_entry_leaves;
use crate::store::eng::sift_colk_run_rows;
use crate::table::col::api::SiftColSchema;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, HostRel, PgIndexInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
const SIFT_COL_BTREE_WORKERS: i32 = 15;
struct ClsVer {
    self_tid: u64,
    next_tid: u64,
    file: u32,
    space: u32,
}
pub(crate) unsafe fn btree_old_pgclass_cb(
    ctx: *mut c_void,
    file: u32,
    space: u32,
    self_tid: u64,
    next_tid: u64,
) {
    let vers = unsafe { &mut *ctx.cast::<Vec<ClsVer>>() };
    vers.push(ClsVer {
        self_tid,
        next_tid,
        file,
        space,
    });
}
struct ColOld {
    view: *mut sift_abi::HostRel,
    in_segs: Vec<SiftSegEntry>,
    buffers: Vec<SiftSegEntry>,
    why: *const c_char,
    rows: u64,
    blocks: u32,
}
unsafe fn replaced_locator(index: *mut HostRel) -> Result<Option<(u32, u32, u32)>, SiftError> {
    unsafe {
        let mut vers: Vec<ClsVer> = Vec::new();
        let r =
            (pg::reindex_is_processing_index(index.cast(), true, ptr::from_mut(&mut vers).cast()))?;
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
            let found = vers
                .iter()
                .position(|v| v.next_tid == cur_self && v.self_tid != cur_self);
            match found {
                Some(pi) if vers[pi].file == vers[cur_idx].file => cur_idx = pi,
                other => break other,
            }
        };
        Ok(prev_idx.map(|pi| {
            let spc = if vers[pi].space != 0 {
                vers[pi].space
            } else {
                my_spc
            };
            (spc, my_db, vers[pi].file)
        }))
    }
}
unsafe fn colb_old_open(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
) -> Result<Option<Box<ColOld>>, SiftError> {
    #[cfg(feature = "testing")]
    {
        crate::build::SIFT_TEST_COL_FROM_INDEX_USED.store(0, Ordering::Relaxed);
        if crate::build::SIFT_TEST_COL_FROM_INDEX_OFF.load(Ordering::Relaxed) {
            return Ok(None);
        }
    }
    let rii = unsafe { pg::ii_broken_hot_chain(info, false, false) };
    if rii.0 {
        return Ok(None);
    }
    let rre =
        unsafe { pg::reindex_is_processing_index(index.cast(), false, core::ptr::null_mut()) }?;
    if !rre.0 {
        return Ok(None);
    }
    let im = unsafe { rel_meta_info(index)? };
    let rh = unsafe { pg::get_heapam_table_am_routine(heap) };
    if !im.indisvalid || !im.is_ready || !rh.2 {
        return Ok(None);
    }
    let Some((spc, db, relnum)) = (unsafe { replaced_locator(index)? }) else {
        return Ok(None);
    };
    let rvw = unsafe { pg::col_rel_file_view(index.cast(), spc, db, relnum) }?;
    let view = rvw;
    let mut o = Box::new(ColOld {
        view: view.cast(),
        in_segs: Vec::new(),
        buffers: Vec::new(),
        why: ptr::null(),
        rows: 0,
        blocks: 0,
    });
    let cr = unsafe { col_rel_info(index, cur_mcxt())? };
    let minor = crate::root::am::sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
    o.why = sift_rs_bld_new_layout_refusal(minor, cr.nscope, cr.nconn);
    if o.why.is_null() {
        let rpk = unsafe { pg::meta_peek_format(view) }?;
        if unsafe { sift_index_quarantined(view.cast()) } {
            o.why = c"the index is out of service".as_ptr();
        } else if rpk.0 != SIFT_FMT_KNOWN as i32 || rpk.1 != u32::from(SIFT_FORMAT_MAJOR) {
            o.why = c"the replaced index is not Format 1".as_ptr();
        } else {
            let (snap, segs, nsegs, _, _, _, _, _, _) =
                unsafe { dir_read_snap(view.cast(), 1, false, false)? };
            let cx = unsafe { mcxt_create(cur_mcxt(), c"sift_col from-index check", true)? };
            let chk_res = (|| -> Result<(), SiftError> {
                let seg_cx = unsafe {
                    crate::root::pg_callbacks::mcxt_create_mem(
                        cx,
                        c"sift_col from-index check segment",
                    )?
                };
                let cap = nsegs.max(1) as usize;
                let mut in_buf: Vec<SiftSegEntry> = vec![SiftSegEntry::default(); cap];
                let mut bf_buf: Vec<SiftSegEntry> = vec![SiftSegEntry::default(); cap];
                let mut nin = 0;
                let mut nbuf = 0;
                let mut why = ptr::null();
                let next_xid = xid_op(3)?;
                let env = unsafe { build_env_info() };
                let same_leaves_cb: unsafe fn(
                    *const SiftColSchema,
                    *const SiftColSchema,
                    *mut c_void,
                ) -> bool = rs_old_same_leaves;
                let _ = env;
                unsafe {
                    sift_rs_colb_old_check_segs(
                        view.cast(),
                        cr.schema,
                        seg_cx,
                        opt_slice(segs, nsegs.max(0) as usize),
                        cr.track,
                        cr.key_cut,
                        cr.cut,
                        cr.ncut,
                        next_xid,
                        same_leaves_cb,
                        rs_old_xstamp_ok,
                        in_buf.as_mut_ptr(),
                        &mut nin,
                        bf_buf.as_mut_ptr(),
                        &mut nbuf,
                        &mut o.rows,
                        &mut why,
                    )
                }?;
                in_buf.truncate(nin.max(0) as usize);
                bf_buf.truncate(nbuf.max(0) as usize);
                o.in_segs = in_buf;
                o.buffers = bf_buf;
                o.why = why;
                Ok(())
            })();
            unsafe {
                mcxt_delete(cx);
                if !snap.is_null() {
                    crate::execution_kernels::sift_dir_free(snap.cast());
                }
            }
            chk_res?;
        }
    }
    o.blocks = unsafe { pg_rel_nblocks(view.cast())? };
    Ok(Some(o))
}
unsafe fn rs_old_same_leaves(
    a: *const SiftColSchema,
    b: *const SiftColSchema,
    vp: *mut c_void,
) -> bool {
    unsafe {
        crate::pg::pg_try_call(|| {
            let desc = sift_pg_base::sys::pg_relation_desc(vp.cast());
            sift_pg_table::col_am::rel::sift_cschema_same_leaves(a.cast(), b.cast(), desc.cast())
        })
        .unwrap_or(false)
    }
}
unsafe fn rs_old_xstamp_ok(in_segs: *const SiftSegEntry, n: c_int) -> bool {
    let xs = unsafe { crate::store::eng::sift_xstamp_inputs(in_segs.cast(), n) };
    xs.next >= 3
}
unsafe fn rs_ob_fill_begin(
    idx: *mut c_void,
    cx: *mut HostMemCtx,
    br: u64,
    out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r: *mut c_void = Default::default();
    let res = {
        unsafe { pg::conn_fill_begin(idx.cast(), cx.cast(), br) }.map(|value| {
            r = value.cast();
        })
    };
    if res.is_ok() {
        unsafe { *out = r };
    }
    status_from_res(res, eb)
}
unsafe fn rs_colk_run_rows(index: *mut HostRel, in_b: *const *mut SiftColBatchC, n: c_int) -> u32 {
    unsafe { sift_colk_run_rows(index, in_b.cast(), n) }
}
unsafe fn rs_ob_fill_end(fl: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    status_from_res(unsafe { pg::conn_fill_end(fl.cast()) }, eb)
}
unsafe fn rs_ob_set_xstamp(e: *mut SiftSegEntry, xw: *const c_void) {
    unsafe {
        let s = crate::store::eng::sift_xstamp_make(
            xw.cast::<crate::store::eng::CSiftXWait>().cast_mut(),
        );
        crate::maint::merge::exec::seg_set_xstamp(&mut *e, s);
    }
}
unsafe fn colb_old_close(o: *mut ColOld) {
    if let Some(b) = unsafe { sift_pg_base::guard::take_raw_box(o) } {
        let _ = unsafe { pg::col_rel_file_view_close(b.view.cast()) };
    }
}
unsafe fn colb_old_build(
    heap: *mut HostRel,
    index: *mut HostRel,
    o: &mut ColOld,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let cx = mcxt_create(cur_mcxt(), c"sift_col from-index", false)?;
        let res = (|| -> Result<*mut c_void, SiftError> {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let mut mt = SiftMemTrackerC::default();
            pg_mem_init_sub(&mut mt, c"col_from_index", cx, pg_mem_budget(1))?;
            let cr = col_rel_info(index, cx)?;
            #[cfg(feature = "testing")]
            if crate::build::SIFT_TEST_COL_FROM_INDEX_MUTANT.load(Ordering::Relaxed) == 1 {
                o.buffers.clear();
            }
            let n_base = o.in_segs.len();
            let n_bufs = o.buffers.len();
            let mut in_arr: Vec<SiftSegEntry> =
                vec![SiftSegEntry::default(); (n_base + n_bufs).max(1)];
            for i in 0..n_base {
                in_arr[i] = o.in_segs[i];
            }
            let mut nin = n_base as c_int;
            let mut wt: *mut c_void = ptr::null_mut();
            let mut rel = ptr::null_mut();
            let mut nrel = 0;
            sift_rs_colb_init_meta(index, false)?;
            if n_bufs > 0 {
                wt = pg_wt_begin(index, SIFT_WRITE_SHARED)?;
                sift_rs_colb_old_build_bufs(
                    index,
                    o.view.cast(),
                    wt,
                    cx,
                    cr.schema,
                    cr.policy,
                    cr.pagg,
                    cr.cut,
                    cr.ncut,
                    cr.key_cut,
                    cr.track,
                    o.buffers.as_ptr(),
                    n_bufs as c_int,
                    in_arr.as_mut_ptr(),
                    &mut nin,
                    rs_ob_fill_begin,
                    rs_ob_fill_end,
                    rs_colk_run_rows,
                    rs_ob_set_xstamp,
                    &mut rel,
                    &mut nrel,
                )?;
            }
            let rmf = pg::col_merge_from(
                index.cast(),
                o.view.cast(),
                in_arr.as_mut_ptr().cast(),
                nin,
                n_base as i32,
            )?;
            let (out_segs, nout) = (rmf.0.cast::<SiftSegEntry>(), rmf.1);
            if !wt.is_null() {
                pg::wt_release(wt.cast(), rel.cast(), nrel)?;
                pg_wt_finish(wt.cast())?;
            }
            let mut rows = 0.0f64;
            for i in 0..nin as usize {
                rows += in_arr[i].ndocs as f64;
            }
            sift_rs_colb_publish(index, out_segs, nout, false)?;
            let rh = pg::get_heapam_table_am_routine(heap);
            let heap_tuples = if rh.3 >= 0.0 { rh.3 } else { rows };
            pg_mem_assert_within(&mut mt)?;
            drop(_mcxt);
            let rres = pg::build_alloc(heap_tuples, rows)?;
            #[cfg(feature = "testing")]
            crate::build::SIFT_TEST_COL_FROM_INDEX_USED.store(1, Ordering::Relaxed);
            Ok(rres.cast())
        })();
        mcxt_delete(cx);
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
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
    force_heap: bool,
) -> Result<RebuildInit, SiftError> {
    let caller = unsafe { cur_mcxt() };
    let pcx = unsafe { mcxt_create(caller, c"sift_col build choose", true)? };
    let rii = unsafe { pg::ii_broken_hot_chain(info, false, false) };
    let rsp = unsafe { pg::scan_scope_specs(index) }?;
    let par = rii.2 > 0 && rsp.is_null();
    let env = unsafe { build_env_info() };
    let early = force_heap || env.journal_empty;
    let cr = unsafe { col_rel_info(index, ptr::null_mut())? };
    let (mut hblks, mut rows, mut sp_leaves) = (0, 0, 0);
    let mut guard = None;
    if !early {
        let rest = unsafe { pg::scan_table_relation_estimate_size(heap) }?;
        rows = rest.1.max(0.0) as u64;
        hblks = unsafe { pg_rel_nblocks(heap)? };
        let lim = unsafe { f1_limit_get(c"eset_rows".as_ptr(), SIFT_ESET_ROWS as i64) } as u64;
        let mut ords = 0;
        sp_leaves = if rows > lim {
            unsafe { sift_colw_entry_leaves(cr.pagg, cr.ncols, &mut ords) }
        } else {
            0
        };
        guard = Some(unsafe { sift_pg_base::pg::PgMcxtGuard::switch(pcx) });
    }
    Ok(RebuildInit {
        pcx,
        caller,
        guard,
        participants: if par {
            1 + rii.2.min(SIFT_COL_BTREE_WORKERS)
        } else {
            1
        },
        hblks,
        rows,
        sp_leaves,
        early,
        key_cut: cr.key_cut,
    })
}
pub(crate) unsafe fn open_old_index(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
) -> Result<Option<(*mut c_void, u64, u32, *const c_char, f64)>, SiftError> {
    let Some(old) = (unsafe { colb_old_open(heap, index, info)? }) else {
        return Ok(None);
    };
    let (rows, blocks, why) = (old.rows, old.blocks, old.why);
    let seq_us = if why.is_null() {
        unsafe { colb_seq_us(old.view.cast())? }
    } else {
        let im = unsafe { rel_meta_info(index)? };
        let inm = unsafe { sift_pg_base::guard::cstr_or_empty(im.name) };
        let why_s = unsafe { sift_pg_base::guard::cstr_or_empty(why) };
        let cm = cstr_of(&format!(
            "sift_col index \"{inm}\" is built from the heap: {why_s}"
        ));
        let _ = unsafe { pg::build_log(false, cm.as_ptr().cast()) };
        0.0
    };
    Ok(Some((Box::into_raw(old).cast(), rows, blocks, why, seq_us)))
}
pub(crate) struct ReusePlanResult {
    pub(crate) btree: *mut BtPlan,
    pub(crate) btrees: *const c_char,
    pub(crate) files_priced: bool,
    pub(crate) no_room: bool,
    pub(crate) room_mb: f64,
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn compute_reuse_plan(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
    caller: *mut HostMemCtx,
    hblks: u32,
    rows: u64,
    budget: usize,
    participants: c_int,
    old_us: f64,
    heap_floor_us: f64,
) -> Result<ReusePlanResult, SiftError> {
    let mut out = ReusePlanResult {
        btree: ptr::null_mut(),
        btrees: ptr::null(),
        files_priced: false,
        no_room: false,
        room_mb: 0.0,
    };
    let cr = unsafe { col_rel_info(index, ptr::null_mut())? };
    if unsafe {
        sift_rs_colb_spill_leaf_of(cr.schema, cr.cut, cr.ncut, u64::from(hblks), rows, budget)
    } >= 0
    {
        let mut nm = String::new();
        let mut price = BtPricing {
            old_us,
            heap_floor_us,
            ..BtPricing::default()
        };
        let cands = unsafe { colb_btree_candidates(index, heap, info)? };
        if let Some(bt) = unsafe {
            colb_btree_best(
                heap,
                index,
                info,
                &cands,
                rows,
                participants,
                caller,
                &mut nm,
                &mut price,
            )?
        } {
            let cnm = cstr_of(&nm);
            out.btrees = unsafe { pstrdup(cnm.as_ptr())? }.cast_const();
            out.files_priced = price.files_priced;
            if price.files_priced {
                let mut al = 0.0;
                out.no_room = !colb_spill_fits(bt.spool_mb * 1_048_576.0, &mut al);
                out.room_mb = al / 1_048_576.0;
            }
            out.btree = Box::into_raw(bt);
        }
    }
    Ok(out)
}
pub(crate) unsafe fn say_build_source(
    index: *mut HostRel,
    det_ptr: *const c_char,
    bt_name_ptr: *const c_char,
    src: c_int,
    no_room: bool,
    heap_mb: f64,
    room_mb: f64,
) -> Result<(), SiftError> {
    let nm = unsafe { sift_pg_base::guard::cstr_or_empty(col_final_name_impl(index)?) };
    let det = if det_ptr.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(det_ptr) }.to_str().unwrap_or("")
    };
    let bt_name = if bt_name_ptr.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(bt_name_ptr) }
            .to_str()
            .unwrap_or("")
    };
    let hint = "SET sift.col_build_source = heap reads the heap, as releases before 5.1 did.";
    if src == COLB_OLD {
        pg_notice(
            &format!(
                "sift_col index \"{nm}\": rows taken from the index it replaces, no heap read and no row files"
            ),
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
            &format!(
                "sift_col index \"{nm}\": heap read through the btree \"{bt_name}\" in key order, no row files"
            ),
            Some(det),
            Some(hint),
        )
    } else {
        pg_notice(
            &format!(
                "sift_col index \"{nm}\": the heap is read, which costs less than the other sources of rows"
            ),
            Some(det),
            Some(hint),
        )
    }
}
pub(crate) unsafe fn finish_choose_mem(
    guard: Option<sift_pg_base::pg::PgMcxtGuard>,
    plan_cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    let mut mt = SiftMemTrackerC::default();
    drop(guard);
    unsafe {
        pg_mem_init_sub(&mut mt, c"col_build_choose", plan_cx, pg_mem_budget(1))?;
        pg_mem_assert_within(&mut mt)
    }
}
pub(crate) unsafe fn close_chosen_plan(
    old: *mut c_void,
    cx: *mut HostMemCtx,
    bt_owned: *mut c_void,
) {
    if !old.is_null() {
        unsafe { colb_old_close(old.cast()) };
    }
    unsafe { sift_pg_base::guard::drop_raw_box(bt_owned.cast::<BtPlan>()) };
    unsafe { mcxt_delete(cx) };
}
pub(crate) unsafe fn build_from_old(
    heap: *mut HostRel,
    index: *mut HostRel,
    old: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe { colb_old_build(heap, index, &mut *old.cast::<ColOld>()) }
}
pub(crate) unsafe fn build_from_btree(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
    bt: *mut c_void,
    workers: c_int,
) -> Result<*mut c_void, SiftError> {
    unsafe { colb_btree_build_par(heap, index, info, &*bt.cast::<BtPlan>(), workers) }
}
