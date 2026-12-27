use crate::abi::pg_req::{RootMemory, RootPredicate};
use crate::leaf::pg;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_pg_base::pg_leaf;

use sift_abi::{HostMemCtx, HostRel, PgIndexInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::bm::SiftMemTrackerC;

use crate::amscan::pg::status_from_res;
use crate::bm25::SiftSegEntry;
use crate::build::choose::sift_rs_bld_new_layout_refusal;
use crate::build::open_orch::sift_rs_colb_spill_leaf_of;
use crate::build::orch::sift_rs_colb_old_check_segs;
use crate::build::pg::btree::BtPlan;
use crate::build::pg::btree::BtPricing;
use crate::build::pg::btree::colb_btree_best;
use crate::build::pg::btree::colb_btree_build_par;
use crate::build::pg::btree::colb_btree_candidates;
use crate::build::pg::btree::colb_seq_us;
use crate::build::pg::choices_par::col_final_name_impl;
use crate::build::pg::ops::SIFT_WRITE_SHARED;
use crate::build::pg::ops::build_env_info;
use crate::build::pg::ops::col_rel_info;
use crate::build::pg::ops::pg_mem_assert_within;
use crate::build::pg::ops::pg_mem_budget;
use crate::build::pg::ops::pg_mem_init_sub;
use crate::build::pg::ops::pg_rel_nblocks;
use crate::build::pg::ops::pg_wt_begin;
use crate::build::pg::ops::pg_wt_finish;
use crate::build::pg::spill::colb_spill_fits;
use crate::build::ranges::{sift_rs_colb_init_meta, sift_rs_colb_publish};
use crate::build::spill_orch::sift_rs_colb_old_build_bufs;
use crate::build::{COLB_BTREE, COLB_OLD};

use crate::core::SiftColBatchC;
use crate::host::sift_index_quarantined;
use crate::root::pg_callbacks::{
    cstr_of, cur_mcxt, dir_read_snap, f1_limit_get, mcxt_create, mcxt_delete, mcxt_switch,
    pg_notice, pstrdup, rel_meta_info, xid_op,
};
use crate::seg_write::types::sift_colw_entry_leaves;
use crate::store::eng::sift_colk_run_rows;
use crate::table::col::api::SiftColSchema;

use crate::abi::bm::SIFT_ESET_ROWS;
use crate::abi::consts::{SIFT_FMT_KNOWN, SIFT_FORMAT_MAJOR};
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
    view: *mut c_void,
    in_segs: Vec<SiftSegEntry>,
    buffers: Vec<SiftSegEntry>,
    why: *const c_char,
    rows: u64,
    blocks: u32,
}

unsafe fn replaced_locator(index: *mut HostRel) -> Result<Option<(u32, u32, u32)>, SiftError> {
    let mut vers: Vec<ClsVer> = Vec::new();
    let r = unsafe {
        pg::reindex_is_processing_index(index.cast(), true, ptr::from_mut(&mut vers).cast())
    }?;
    let (my_spc, my_db) = (r.1, r.2);
    let im = unsafe { rel_meta_info(index)? };
    let mut cur_idx = match vers.iter().position(|v| v.self_tid == v.next_tid) {
        Some(i) if vers[i].file == im.relnum => i,
        _ => {
            return Err(SiftError::Invariant {
                msg: format!(
                    "sift: no current pg_class row names the file of index {}",
                    im.oid
                ),
            });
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

unsafe fn colb_old_open(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
) -> Result<Option<Box<ColOld>>, SiftError> {
    #[cfg(feature = "testing")]
    {
        crate::build::sift_test_col_from_index_used.store(0, Ordering::Relaxed);
        if crate::build::sift_test_col_from_index_off.load(Ordering::Relaxed) {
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
        view,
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
            let mut rscx = pg_leaf!(RootMemory; i32s_0: 0, p0: cx, p1: c"sift_col from-index check segment" .as_ptr() .cast_mut() , b1: true);
            let chk_res = (|| -> Result<(), SiftError> {
                unsafe { rscx.try_call()? };
                let seg_cx: *mut HostMemCtx = rscx.p2.cast();
                let cap = nsegs.max(1) as usize;
                let mut in_buf: Vec<SiftSegEntry> = vec![unsafe { core::mem::zeroed() }; cap];
                let mut bf_buf: Vec<SiftSegEntry> = vec![unsafe { core::mem::zeroed() }; cap];
                let mut nin = 0;
                let mut nbuf = 0;
                let mut why = ptr::null();
                let next_xid = xid_op(3)?;
                let env = unsafe { build_env_info() };
                let same_leaves_cb: unsafe extern "C" fn(
                    *const SiftColSchema,
                    *const SiftColSchema,
                    *mut c_void,
                ) -> bool = {
                    // Use direct C leaf wrapper via `f1_pg_root_hooks.c`? No, pass a tiny Rust extern "C" fn!
                    rs_old_same_leaves
                };
                let _ = env;
                unsafe {
                    sift_rs_colb_old_check_segs(
                        view,
                        cr.schema,
                        seg_cx,
                        segs,
                        nsegs,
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
                    crate::execution_kernels::sift_dir_free(snap);
                }
            }
            chk_res?;
        }
    }
    o.blocks = unsafe { pg_rel_nblocks(view.cast())? };
    Ok(Some(o))
}

unsafe extern "C" fn rs_old_same_leaves(
    a: *const SiftColSchema,
    b: *const SiftColSchema,
    vp: *mut c_void,
) -> bool {
    let mut r = pg_leaf!(RootPredicate; i32s_0: 5, p0: a.cast_mut(), p1: b.cast_mut(), p2: vp);
    // SAFETY: calls `sift_cschema_same_leaves(a, b, RelationGetDescr(vp))`.
    unsafe {
        let _ = r.try_call();
    };
    r.b0
}

unsafe extern "C" fn rs_old_xstamp_ok(in_segs: *const SiftSegEntry, n: c_int) -> bool {
    // SAFETY: calls pure Rust `sift_xstamp_inputs` (`TransactionIdIsNormal`: xid >= 3).
    let xs = unsafe { crate::store::eng::sift_xstamp_inputs(in_segs.cast(), n) };
    xs.next >= 3
}

unsafe extern "C" fn rs_ob_fill_begin(
    idx: *mut c_void,
    cx: *mut HostMemCtx,
    br: u64,
    out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r: *mut c_void = Default::default();
    let res = {
        unsafe { pg::conn_fill_begin(idx, cx.cast(), br) }.map(|value| {
            r = value;
        })
    };
    if res.is_ok() {
        unsafe { *out = r };
    }
    status_from_res(res, eb)
}

unsafe extern "C" fn rs_colk_run_rows(
    index: *mut HostRel,
    in_b: *const *mut SiftColBatchC,
    n: c_int,
) -> u32 {
    unsafe { sift_colk_run_rows(index, in_b.cast(), n) }
}

unsafe extern "C" fn rs_ob_fill_end(fl: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    status_from_res(unsafe { pg::conn_fill_end(fl) }, eb)
}

unsafe extern "C" fn rs_ob_set_xstamp(e: *mut SiftSegEntry, xw: *const c_void) {
    unsafe {
        let s = crate::store::eng::sift_xstamp_make(xw.cast_mut().cast());
        crate::maint::merge::exec::seg_set_xstamp(&mut *e, s);
    }
}

unsafe fn colb_old_close(o: *mut ColOld) {
    if !o.is_null() {
        let b = unsafe { Box::from_raw(o) };

        {
            {
                let _ = unsafe { pg::col_rel_file_view_close(b.view) };
            }
        };
    }
}

unsafe fn colb_old_build(
    heap: *mut HostRel,
    index: *mut HostRel,
    o: &mut ColOld,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cx = mcxt_create(cur_mcxt(), c"sift_col from-index", false)?;
        let caller = mcxt_switch(cx);
        let res = (|| -> Result<*mut c_void, SiftError> {
            let mut mt = SiftMemTrackerC::default();
            pg_mem_init_sub(&mut mt, c"col_from_index", cx, pg_mem_budget(1))?;
            let cr = col_rel_info(index, cx)?;
            #[cfg(feature = "testing")]
            if crate::build::sift_test_col_from_index_mutant.load(Ordering::Relaxed) == 1 {
                o.buffers.clear();
            }
            let n_base = o.in_segs.len();
            let n_bufs = o.buffers.len();
            let mut in_arr: Vec<SiftSegEntry> = vec![core::mem::zeroed(); (n_base + n_bufs).max(1)];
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
                    o.view,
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
                o.view,
                in_arr.as_mut_ptr().cast(),
                nin,
                n_base as i32,
            )?;
            let (out_segs, nout) = (rmf.0.cast::<SiftSegEntry>(), rmf.1);
            if !wt.is_null() {
                pg::wt_release(wt, rel.cast(), nrel)?;
                pg_wt_finish(wt)?;
            }
            let mut rows = 0.0f64;
            for i in 0..nin as usize {
                rows += in_arr[i].ndocs as f64;
            }
            sift_rs_colb_publish(index, out_segs, nout, false)?;
            let rh = pg::get_heapam_table_am_routine(heap);
            let heap_tuples = if rh.3 >= 0.0 { rh.3 } else { rows };
            pg_mem_assert_within(&mut mt)?;
            mcxt_switch(caller);
            let rres = pg::build_alloc(heap_tuples, rows)?;
            #[cfg(feature = "testing")]
            crate::build::sift_test_col_from_index_used.store(1, Ordering::Relaxed);
            Ok(rres)
        })();

        mcxt_switch(caller);
        mcxt_delete(cx);

        res
    }
}

crate::col::build_request!(BeginRebuild {
    flag0: bool, flag1: bool, flag2: bool, number0: i64,
    number1: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut PgIndexInfo,
    arg3: *mut c_void, arg4: *mut c_void, value0: u64, value1: u64
} |c| {
    let (heap, index, info) = (c.arg0, c.arg1, c.arg2);
    let caller = unsafe { cur_mcxt() };
    let pcx = unsafe { mcxt_create(caller, c"sift_col build choose", true)? };
    let rii = unsafe { pg::ii_broken_hot_chain(info, false, false) };
    let rsp = unsafe { pg::scan_scope_specs(index.cast()) }?;
    let par = rii.2 > 0 && rsp.is_null();
    let env = unsafe { build_env_info() };
    let early = c.flag0 || env.journal_empty;
    let cr = unsafe { col_rel_info(index.cast(), ptr::null_mut())? };
    c.arg3 = pcx.cast();
    c.arg4 = caller.cast();
    c.number0 = i64::from(if par {
        1 + rii.2.min(SIFT_COL_BTREE_WORKERS)
    } else {
        1
    });
    c.flag1 = early;
    c.flag2 = cr.key_cut;
    if !early {
        let rest = unsafe { pg::scan_table_relation_estimate_size(heap.cast()) }?;
        let rows = rest.1.max(0.0) as u64;
        c.value0 = u64::from(unsafe { pg_rel_nblocks(heap.cast())? });
        c.value1 = rows;
        let lim = unsafe { f1_limit_get(c"eset_rows".as_ptr(), SIFT_ESET_ROWS as i64) } as u64;
        let mut ords = 0;
        c.number1 = i64::from(if rows > lim {
            unsafe { sift_colw_entry_leaves(cr.pagg, cr.ncols, &mut ords) }
        } else {
            0
        });
        unsafe { mcxt_switch(pcx) };
    }
});

crate::col::build_request!(OldIndex {
    metric0: f64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut PgIndexInfo,
    arg3: *mut c_void, arg4: *mut c_void, value0: u64, value1: u64
} |c| {
    let (heap, index, info) = (c.arg0, c.arg1, c.arg2);
    if let Some(old) = unsafe { colb_old_open(heap.cast(), index.cast(), info)? } {
        c.value0 = old.rows;
        c.value1 = u64::from(old.blocks);
        c.arg4 = old.why.cast_mut().cast();
        if old.why.is_null() {
            c.metric0 = unsafe { colb_seq_us(old.view.cast())? };
        } else {
            let im = unsafe { rel_meta_info(index.cast())? };
            let inm = unsafe { CStr::from_ptr(im.name) }.to_str().unwrap_or("");
            let why = unsafe { CStr::from_ptr(old.why) }.to_str().unwrap_or("");
            let cm = cstr_of(&format!(
                "sift_col index \"{inm}\" is built from the heap: {why}"
            ));

            {
                {
                    let _ = unsafe { pg::build_log(false, cm.as_ptr().cast_mut().cast()) };
                }
            };
        }
        c.arg3 = Box::into_raw(old).cast();
    } else {
        c.arg3 = ptr::null_mut();
    }
});

crate::col::build_request!(ReusePlan {
    flag0: bool, flag1: bool, metric0: f64, metric1: f64,
    number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut PgIndexInfo,
    arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void, value0: u64,
    value1: u64, value2: u64, value3: u64
} |c| {
    let (heap, index, info) = (c.arg0, c.arg1, c.arg2);
    c.arg4 = ptr::null_mut();
    c.arg5 = ptr::null_mut();
    c.flag0 = false;
    c.flag1 = false;
    let cr = unsafe { col_rel_info(index.cast(), ptr::null_mut())? };
    if unsafe {
        sift_rs_colb_spill_leaf_of(
            cr.schema,
            cr.cut,
            cr.ncut,
            c.value0,
            c.value1,
            c.value2 as usize,
        )
    } >= 0
    {
        let mut nm = String::new();
        let mut price = BtPricing {
            old_us: c.metric0,
            heap_floor_us: c.metric1,
            ..BtPricing::default()
        };
        let cands = unsafe { colb_btree_candidates(index.cast(), heap.cast(), info)? };
        if let Some(bt) = unsafe {
            colb_btree_best(
                heap.cast(),
                index.cast(),
                info,
                &cands,
                c.value1,
                c.number0 as c_int,
                c.arg3.cast(),
                &mut nm,
                &mut price,
            )?
        } {
            let cnm = cstr_of(&nm);
            c.arg5 = unsafe { pstrdup(cnm.as_ptr())? }.cast();
            c.flag0 = price.files_priced;
            if price.files_priced {
                let mut al = 0.0;
                c.flag1 = ! colb_spill_fits(bt.spool_mb * 1_048_576.0, &mut al) ;
                c.value3 = (al / 1_048_576.0).to_bits();
            }
            c.arg4 = Box::into_raw(bt).cast();
        }
    }
});

crate::col::build_request!(ReuseName {
    flag0: bool, metric0: f64, metric1: f64, arg0: *mut c_void,
    arg1: *mut c_void, value0: u64, value1: u64, value2: u64,
    value3: u64, value4: u64
} |c| {
    let bt = unsafe { &*c.arg0.cast::<BtPlan>() };
    c.arg1 = bt.name.cast_mut().cast();
    c.value0 = bt.reads.to_bits();
    c.value1 = bt.random_reads.to_bits();
    c.value2 = bt.cost.random_us.to_bits();
    c.value3 = bt.btree_us.to_bits();
    c.value4 = bt.break_even_us.to_bits();
    c.flag0 = bt.cost.measured;
    c.metric0 = bt.spool_us;
    c.metric1 = bt.spool_mb;
});

crate::col::build_request!(FinalName {
    flag0: bool, metric0: f64, metric1: f64, number0: i64,
    arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void
} |c| {
    let nm = unsafe { CStr::from_ptr(col_final_name_impl(c.arg0.cast())?) }
        .to_str()
        .unwrap_or("");
    let det = if c.arg1.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(c.arg1.cast()) }
            .to_str()
            .unwrap_or("")
    };
    let bt_name = if c.arg2.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(c.arg2.cast()) }
            .to_str()
            .unwrap_or("")
    };
    let src = c.number0 as c_int;
    let hint = "SET sift.col_build_source = heap reads the heap, as releases before 5.1 did.";
    if src == COLB_OLD {

            pg_notice(
                &format!(
                    "sift_col index \"{nm}\": rows taken from the index it replaces, no heap read and no row files"
                ),
                Some(det),
                Some(hint),
            )?;

    } else if src == COLB_BTREE && c.flag0 {

            pg_notice(
                &format!(
                    "sift_col index \"{nm}\": no room for the key ranges' files, heap read through the btree \"{bt_name}\""
                ),
                Some(&format!(
                    "The key ranges need about {:.0} MB of temporary files, {:.0} MB are allowed. {det}",
                    c.metric0, c.metric1
                )),
                Some(hint),
            )?;

    } else if src == COLB_BTREE {

            pg_notice(
                &format!(
                    "sift_col index \"{nm}\": heap read through the btree \"{bt_name}\" in key order, no row files"
                ),
                Some(det),
                Some(hint),
            )?;

    } else {

            pg_notice(
                &format!(
                    "sift_col index \"{nm}\": the heap is read, which costs less than the other sources of rows"
                ),
                Some(det),
                Some(hint),
            )?;

    }
});

crate::col::build_request!(PrepareBuild {
    arg0: *mut c_void, arg1: *mut c_void
} |c| {
    let mut mt = SiftMemTrackerC::default();
    unsafe {
        mcxt_switch(c.arg0.cast());
        pg_mem_init_sub(
            &mut mt,
            c"col_build_choose",
            c.arg1.cast(),
            pg_mem_budget(1),
        )?;
        pg_mem_assert_within(&mut mt)?;
    }
});

crate::col::build_request!(CloseIndexes {
    arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void
} |c| {
    if !c.arg0.is_null() {
        unsafe { colb_old_close(c.arg0.cast()) };
    }
    if !c.arg2.is_null() {
        let _ = unsafe { Box::from_raw(c.arg2.cast::<BtPlan>()) };
    }
    unsafe { mcxt_delete(c.arg1.cast()) };
});

crate::col::build_request!(BuildOld {
    arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void
} |c| {
    let old = unsafe { &mut *c.arg2.cast::<ColOld>() };
    c.arg3 = unsafe { colb_old_build(c.arg0.cast(), c.arg1.cast(), old)? };
});

crate::col::build_request!(BuildBtree {
    number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut PgIndexInfo,
    arg3: *mut c_void, arg4: *mut c_void
} |c| {
    let bt = unsafe { &*c.arg3.cast::<BtPlan>() };
    c.arg4 = unsafe {
        colb_btree_build_par(c.arg0.cast(), c.arg1.cast(), c.arg2, bt, c.number0 as c_int)?
    };
});
