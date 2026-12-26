//! Replaced-index rebuild (`colb_old_open`/`close`/`build`) and `sift_cpg_bt_op`
//! dispatcher (`src/host_pg/f1_leaf_a1.c` op 3).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_f1_bm_ffi::abi::SiftMemTrackerC;
use crate::r3_f1_bm_ffi::build::choose::sift_rs_bld_new_layout_refusal;
use crate::r3_f1_bm_ffi::build::open_orch::sift_rs_colb_spill_leaf_of;
use crate::r3_f1_bm_ffi::build::orch::sift_rs_colb_old_check_segs;
use crate::r3_f1_bm_ffi::build::pg_btree_ops::{
    BtPlan, BtPricing, colb_btree_best, colb_btree_build_par, colb_btree_candidates, colb_seq_us,
};
use crate::r3_f1_bm_ffi::build::pg_build_ops::{
    SIFT_WRITE_SHARED, build_env_info, col_rel_info, pg_mem_assert_within, pg_mem_budget,
    pg_mem_init_sub, pg_rel_nblocks, pg_wt_begin, pg_wt_finish,
};
use crate::r3_f1_bm_ffi::build::pg_build_spill::colb_spill_fits;
use crate::r3_f1_bm_ffi::build::pg_choices_par::col_final_name_impl;
use crate::r3_f1_bm_ffi::build::ranges::{sift_rs_colb_init_meta, sift_rs_colb_publish};
use crate::r3_f1_bm_ffi::build::spill_orch::sift_rs_colb_old_build_bufs;
use crate::r3_f1_bm_ffi::build::{COLB_BTREE, COLB_OLD};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::pg_req_a::SiftF1APgReq;
use crate::r3_f1_bm_ffi::root::a3_ops::{
    call3, call3_infallible, cstr_of, cur_mcxt, dir_read_snap, f1_limit_get, mcxt_create,
    mcxt_delete, mcxt_switch, palloc_cur, pg_notice, pstrdup, rel_meta_info, xid_op,
};
use crate::r3_f1_bm_ffi::seg_write::types::sift_colw_entry_leaves;
use crate::r3_f1_ct_ffi::core_f1_eng::sift_colk_run_rows;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};

use crate::abi::consts::{SIFT_FMT_KNOWN, SIFT_FORMAT_MAJOR};
use crate::r3_f1_bm_ffi::abi::SIFT_ESET_ROWS;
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

unsafe fn replaced_locator(index: *mut c_void) -> Result<Option<(u32, u32, u32)>, SiftError> {
    let mut vers: Vec<ClsVer> = Vec::new();
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 5)
        .i(2, 0)
        .p(0, index)
        .p(1, ptr::from_mut(&mut vers).cast())
        .b(1, true);
    unsafe { call1(3, &mut r)? };
    let (my_spc, my_db) = (r.u32s[0], r.u32s[1]);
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
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
) -> Result<Option<Box<ColOld>>, SiftError> {
    #[cfg(feature = "testing")]
    {
        crate::r3_f1_bm_ffi::build::sift_test_col_from_index_used.store(0, Ordering::Relaxed);
        if crate::r3_f1_bm_ffi::build::sift_test_col_from_index_off.load(Ordering::Relaxed) {
            return Ok(None);
        }
    }
    let mut rii = SiftF1APgReq::sub(2).i(1, 3).p(0, info);
    unsafe { call1_infallible(2, &mut rii) };
    if rii.b[0] {
        return Ok(None);
    }
    let mut rre = SiftF1APgReq::sub(1).i(1, 5).i(2, 0).p(0, index).b(1, false);
    unsafe { call1(3, &mut rre)? };
    if !rre.b[0] {
        return Ok(None);
    }
    let im = unsafe { rel_meta_info(index)? };
    let mut rh = SiftF1APgReq::sub(2).i(1, 5).p(0, heap);
    unsafe { call1_infallible(2, &mut rh) };
    if !im.indisvalid || !im.is_ready || !rh.b[1] {
        return Ok(None);
    }
    let Some((spc, db, relnum)) = (unsafe { replaced_locator(index)? }) else {
        return Ok(None);
    };
    let mut rvw = SiftF1APgReq::sub(1)
        .i(1, 5)
        .i(2, 1)
        .p(0, index)
        .u(0, spc)
        .u(1, db)
        .u(2, relnum);
    unsafe { call1(3, &mut rvw)? };
    let view = rvw.p[1];
    let mut o = Box::new(ColOld {
        view,
        in_segs: Vec::new(),
        buffers: Vec::new(),
        why: ptr::null(),
        rows: 0,
        blocks: 0,
    });
    let cr = unsafe { col_rel_info(index, cur_mcxt())? };
    let minor = crate::r3_f1_bm_ffi::root::am::sift_col_format_minor
        .load(core::sync::atomic::Ordering::Relaxed);
    o.why = unsafe { sift_rs_bld_new_layout_refusal(minor, cr.nscope, cr.nconn) };
    if o.why.is_null() {
        let mut rpk = SiftF1APgReq::sub(1).i(1, 5).i(2, 3).p(0, view);
        unsafe { call1(3, &mut rpk)? };
        if unsafe { sift_index_quarantined(view) } {
            o.why = c"the index is out of service".as_ptr();
        } else if rpk.i32s[3] != SIFT_FMT_KNOWN as i32
            || rpk.u32s[0] != u32::from(SIFT_FORMAT_MAJOR)
        {
            o.why = c"the replaced index is not Format 1".as_ptr();
        } else {
            let (snap, segs, nsegs, _, _, _, _, _, _) =
                unsafe { dir_read_snap(view, 1, false, false)? };
            let cx = unsafe { mcxt_create(cur_mcxt(), c"sift_col from-index check", true)? };
            let mut rscx = SiftF1APgReq::sub(0)
                .p(0, cx.cast())
                .p(
                    1,
                    c"sift_col from-index check segment"
                        .as_ptr()
                        .cast_mut()
                        .cast(),
                )
                .b(1, true);
            let chk_res = (|| -> Result<(), SiftError> {
                unsafe { call3(10, &mut rscx)? };
                let seg_cx: *mut HostMemCtx = rscx.p[2].cast();
                let cap = nsegs.max(1) as usize;
                let mut in_buf: Vec<SiftSegEntry> = vec![unsafe { core::mem::zeroed() }; cap];
                let mut bf_buf: Vec<SiftSegEntry> = vec![unsafe { core::mem::zeroed() }; cap];
                let mut nin = 0;
                let mut nbuf = 0;
                let mut why: *const c_char = ptr::null();
                let next_xid = unsafe { xid_op(3)? };
                let env = unsafe { build_env_info() };
                let same_leaves_cb: unsafe extern "C" fn(
                    *const SiftColSchema,
                    *const SiftColSchema,
                    *mut c_void,
                ) -> bool = unsafe {
                    // Use direct C leaf wrapper via `f1_leaf_a3.c`? No, pass a tiny Rust extern "C" fn!
                    rs_old_same_leaves
                };
                let _ = env;
                let mut eb = SiftErrBuf::zeroed();
                let st = unsafe {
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
                        &mut eb,
                    )
                };
                check_host_st(st, &eb)?;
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
                    crate::r3_aex_ffi::sift_dir_free(snap);
                }
            }
            chk_res?;
        }
    }
    o.blocks = unsafe { pg_rel_nblocks(view)? };
    Ok(Some(o))
}

unsafe extern "C" fn rs_old_same_leaves(
    a: *const SiftColSchema,
    b: *const SiftColSchema,
    vp: *mut c_void,
) -> bool {
    let mut r = SiftF1APgReq::sub(5)
        .p(0, a.cast_mut().cast())
        .p(1, b.cast_mut().cast())
        .p(2, vp);
    // SAFETY: calls `sift_cschema_same_leaves(a, b, RelationGetDescr(vp))`.
    unsafe { call3_infallible(0, &mut r) };
    r.b[0]
}

unsafe extern "C" fn rs_old_xstamp_ok(in_segs: *const SiftSegEntry, n: c_int) -> bool {
    // SAFETY: calls pure Rust `sift_xstamp_inputs` (`TransactionIdIsNormal`: xid >= 3).
    let xs = unsafe { crate::r3_f1_ct_ffi::core_f1_eng::sift_xstamp_inputs(in_segs.cast(), n) };
    xs.next >= 3
}

unsafe extern "C" fn rs_ob_fill_begin(
    idx: *mut c_void,
    cx: *mut HostMemCtx,
    br: u64,
    out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 0)
        .i(2, 2)
        .p(0, idx)
        .p(1, cx.cast())
        .u64v(0, br);
    let res = unsafe { call1(2, &mut r) };
    if res.is_ok() {
        unsafe { *out = r.p[3] };
    }
    status_from_res(res, eb)
}

unsafe extern "C" fn rs_colk_run_rows(
    index: *mut c_void,
    in_b: *const *mut SiftColBatchC,
    n: c_int,
) -> u32 {
    unsafe { sift_colk_run_rows(index, in_b.cast(), n) }
}

unsafe extern "C" fn rs_ob_fill_end(fl: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(0).i(1, 1).i(2, 3).p(0, fl);
    status_from_res(unsafe { call1(2, &mut r) }, eb)
}

unsafe extern "C" fn rs_ob_set_xstamp(e: *mut SiftSegEntry, xw: *const c_void) {
    const F1_SEG_XSTAMP: u16 = 0x4000;
    const F1_SEG_XPENDING: u16 = 0x0040;
    // SAFETY: `sift_xstamp_make` computes `SiftXStampC` from `SiftXWait`; writes `e` fields identically to `sift_seg_set_xstamp`.
    unsafe {
        let s = crate::r3_f1_ct_ffi::core_f1_eng::sift_xstamp_make(xw.cast_mut().cast());
        let ent = &mut *e;
        if (ent.flags & F1_SEG_XPENDING) != 0 {
            ent.pad = 0;
        }
        if (ent.flags & (F1_SEG_XSTAMP | F1_SEG_XPENDING)) != 0 {
            ent.reserved = 0;
            ent.sum_dl = 0;
        }
        ent.flags &= !(F1_SEG_XSTAMP | F1_SEG_XPENDING);
        if s.next < 3 {
            return;
        }
        ent.reserved = s.next;
        if s.open == 0 {
            ent.flags |= F1_SEG_XSTAMP;
        } else {
            ent.flags |= F1_SEG_XPENDING;
            ent.pad = s.base;
            ent.sum_dl = s.open;
        }
    }
}

unsafe fn colb_old_close(o: *mut ColOld) {
    if !o.is_null() {
        let b = unsafe { Box::from_raw(o) };
        let mut r = SiftF1APgReq::sub(1).i(1, 5).i(2, 2).p(0, b.view);
        unsafe { call1_infallible(3, &mut r) };
    }
}

unsafe fn colb_old_build(
    heap: *mut c_void,
    index: *mut c_void,
    o: &mut ColOld,
) -> Result<*mut c_void, SiftError> {
    let cx = unsafe { mcxt_create(cur_mcxt(), c"sift_col from-index", false)? };
    let caller = unsafe { mcxt_switch(cx) };
    let res = (|| -> Result<*mut c_void, SiftError> {
        let mut mt = SiftMemTrackerC::default();
        unsafe { pg_mem_init_sub(&mut mt, c"col_from_index", cx, pg_mem_budget(1))? };
        let cr = unsafe { col_rel_info(index, cx)? };
        #[cfg(feature = "testing")]
        if crate::r3_f1_bm_ffi::build::sift_test_col_from_index_mutant.load(Ordering::Relaxed) == 1
        {
            o.buffers.clear();
        }
        let n_base = o.in_segs.len();
        let n_bufs = o.buffers.len();
        let mut in_arr: Vec<SiftSegEntry> =
            vec![unsafe { core::mem::zeroed() }; (n_base + n_bufs).max(1)];
        for i in 0..n_base {
            in_arr[i] = o.in_segs[i];
        }
        let mut nin = n_base as c_int;
        let mut wt: *mut c_void = ptr::null_mut();
        let mut rel: *mut crate::flip7_core_root::extent::SiftExtent = ptr::null_mut();
        let mut nrel = 0;
        let mut eb = SiftErrBuf::zeroed();
        check_host_st(
            unsafe { sift_rs_colb_init_meta(index, false, &mut eb) },
            &eb,
        )?;
        if n_bufs > 0 {
            wt = unsafe { pg_wt_begin(index, SIFT_WRITE_SHARED)? };
            let st = unsafe {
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
                    &mut eb,
                )
            };
            check_host_st(st, &eb)?;
        }
        let mut rmf = SiftF1APgReq::sub(0)
            .i(1, 0)
            .i(2, 1)
            .p(0, index)
            .p(1, o.view)
            .p(2, in_arr.as_mut_ptr().cast())
            .i(3, nin)
            .i(4, n_base as i32);
        unsafe { call1(2, &mut rmf)? };
        let (out_segs, nout) = (rmf.p[3].cast::<SiftSegEntry>(), rmf.i32s[5]);
        if !wt.is_null() {
            let mut rwr = SiftF1APgReq::sub(0)
                .i(1, 1)
                .i(2, 1)
                .p(0, wt)
                .p(1, rel.cast())
                .i(3, nrel);
            unsafe {
                call1(2, &mut rwr)?;
                pg_wt_finish(wt)?;
            }
        }
        let mut rows = 0.0f64;
        for i in 0..nin as usize {
            rows += in_arr[i].ndocs as f64;
        }
        check_host_st(
            unsafe { sift_rs_colb_publish(index, out_segs, nout, false, &mut eb) },
            &eb,
        )?;
        let mut rh = SiftF1APgReq::sub(2).i(1, 5).p(0, heap);
        unsafe { call1_infallible(2, &mut rh) };
        let heap_tuples = if rh.f64s[0] >= 0.0 { rh.f64s[0] } else { rows };
        unsafe { pg_mem_assert_within(&mut mt)? };
        unsafe { mcxt_switch(caller) };
        let mut rres = SiftF1APgReq::sub(2)
            .i(1, 4)
            .f64v(0, heap_tuples)
            .f64v(1, rows);
        unsafe { call1(2, &mut rres)? };
        #[cfg(feature = "testing")]
        crate::r3_f1_bm_ffi::build::sift_test_col_from_index_used.store(1, Ordering::Relaxed);
        Ok(rres.p[0])
    })();
    unsafe {
        mcxt_switch(caller);
        mcxt_delete(cx);
    }
    res
}

pub(crate) unsafe extern "C" fn sift_cpg_bt_op(
    op: i32,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let c = unsafe { &mut *c };
        match op {
            0 => {
                let (heap, index, info) = (c.p[0], c.p[1], c.p[2]);
                let caller = unsafe { cur_mcxt() };
                let pcx = unsafe { mcxt_create(caller, c"sift_col build choose", true)? };
                let mut rii = SiftF1APgReq::sub(2).i(1, 3).p(0, info);
                unsafe { call1_infallible(2, &mut rii) };
                let mut rsp = SiftF1APgReq::sub(0).i(1, 0).i(2, 3).p(0, index);
                unsafe { call1(2, &mut rsp)? };
                let par = rii.i32s[2] > 0 && rsp.p[3].is_null();
                let env = unsafe { build_env_info() };
                let early = c.b[0] || env.journal_empty;
                let cr = unsafe { col_rel_info(index, ptr::null_mut())? };
                c.p[3] = pcx.cast();
                c.p[4] = caller.cast();
                c.i[0] = i64::from(if par {
                    1 + rii.i32s[2].min(SIFT_COL_BTREE_WORKERS)
                } else {
                    1
                });
                c.b[1] = early;
                c.b[2] = cr.key_cut;
                if !early {
                    let mut rest = SiftF1APgReq::sub(1).i(1, 2).p(0, heap);
                    unsafe { call1(2, &mut rest)? };
                    let rows = rest.f64s[0].max(0.0) as u64;
                    c.u[0] = u64::from(unsafe { pg_rel_nblocks(heap)? });
                    c.u[1] = rows;
                    let lim = unsafe { f1_limit_get(c"eset_rows".as_ptr(), SIFT_ESET_ROWS as i64) }
                        as u64;
                    let mut ords = 0;
                    c.i[1] = i64::from(if rows > lim {
                        unsafe { sift_colw_entry_leaves(cr.pagg, cr.ncols, &mut ords) }
                    } else {
                        0
                    });
                    unsafe { mcxt_switch(pcx) };
                }
            }
            1 => {
                let (heap, index, info) = (c.p[0], c.p[1], c.p[2]);
                if let Some(old) = unsafe { colb_old_open(heap, index, info)? } {
                    c.u[0] = old.rows;
                    c.u[1] = u64::from(old.blocks);
                    c.p[4] = old.why.cast_mut().cast();
                    if old.why.is_null() {
                        c.d[0] = unsafe { colb_seq_us(old.view)? };
                    } else {
                        let im = unsafe { rel_meta_info(index)? };
                        let inm = unsafe { CStr::from_ptr(im.name) }.to_str().unwrap_or("");
                        let why = unsafe { CStr::from_ptr(old.why) }.to_str().unwrap_or("");
                        let cm = cstr_of(&format!(
                            "sift_col index \"{inm}\" is built from the heap: {why}"
                        ));
                        let mut rl = SiftF1APgReq::sub(1)
                            .i(1, 6)
                            .p(0, cm.as_ptr().cast_mut().cast())
                            .b(0, false);
                        unsafe { call1_infallible(2, &mut rl) };
                    }
                    c.p[3] = Box::into_raw(old).cast();
                } else {
                    c.p[3] = ptr::null_mut();
                }
            }
            2 => {
                let (heap, index, info) = (c.p[0], c.p[1], c.p[2]);
                c.p[4] = ptr::null_mut();
                c.p[5] = ptr::null_mut();
                c.b[0] = false;
                c.b[1] = false;
                let cr = unsafe { col_rel_info(index, ptr::null_mut())? };
                if unsafe {
                    sift_rs_colb_spill_leaf_of(
                        cr.schema,
                        cr.cut,
                        cr.ncut,
                        c.u[0],
                        c.u[1],
                        c.u[2] as usize,
                    )
                } >= 0
                {
                    let mut nm = String::new();
                    let mut price = BtPricing {
                        old_us: c.d[0],
                        heap_floor_us: c.d[1],
                        ..BtPricing::default()
                    };
                    let cands = unsafe { colb_btree_candidates(index, heap, info)? };
                    if let Some(bt) = unsafe {
                        colb_btree_best(
                            heap,
                            index,
                            info,
                            &cands,
                            c.u[1],
                            c.i[0] as c_int,
                            c.p[3].cast(),
                            &mut nm,
                            &mut price,
                        )?
                    } {
                        let cnm = cstr_of(&nm);
                        c.p[5] = unsafe { pstrdup(cnm.as_ptr())? }.cast();
                        c.b[0] = price.files_priced;
                        if price.files_priced {
                            let mut al = 0.0;
                            c.b[1] =
                                !unsafe { colb_spill_fits(bt.spool_mb * 1_048_576.0, &mut al) };
                            c.u[3] = (al / 1_048_576.0).to_bits();
                        }
                        c.p[4] = Box::into_raw(bt).cast();
                    }
                }
            }
            3 => {
                let bt = unsafe { &*c.p[0].cast::<BtPlan>() };
                c.p[1] = bt.name.cast_mut().cast();
                c.u[0] = bt.reads.to_bits();
                c.u[1] = bt.random_reads.to_bits();
                c.u[2] = bt.cost.random_us.to_bits();
                c.u[3] = bt.btree_us.to_bits();
                c.u[4] = bt.break_even_us.to_bits();
                c.b[0] = bt.cost.measured;
                c.d[0] = bt.spool_us;
                c.d[1] = bt.spool_mb;
            }
            4 => {
                let nm = unsafe { CStr::from_ptr(col_final_name_impl(c.p[0])?) }
                    .to_str()
                    .unwrap_or("");
                let det = if c.p[1].is_null() {
                    ""
                } else {
                    unsafe { CStr::from_ptr(c.p[1].cast()) }
                        .to_str()
                        .unwrap_or("")
                };
                let bt_name = if c.p[2].is_null() {
                    ""
                } else {
                    unsafe { CStr::from_ptr(c.p[2].cast()) }
                        .to_str()
                        .unwrap_or("")
                };
                let src = c.i[0] as c_int;
                let hint =
                    "SET sift.col_build_source = heap reads the heap, as releases before 5.1 did.";
                if src == COLB_OLD {
                    unsafe {
                        pg_notice(
                            &format!(
                                "sift_col index \"{nm}\": rows taken from the index it replaces, no heap read and no row files"
                            ),
                            Some(det),
                            Some(hint),
                        )?;
                    }
                } else if src == COLB_BTREE && c.b[0] {
                    unsafe {
                        pg_notice(
                            &format!(
                                "sift_col index \"{nm}\": no room for the key ranges' files, heap read through the btree \"{bt_name}\""
                            ),
                            Some(&format!(
                                "The key ranges need about {:.0} MB of temporary files, {:.0} MB are allowed. {det}",
                                c.d[0], c.d[1]
                            )),
                            Some(hint),
                        )?;
                    }
                } else if src == COLB_BTREE {
                    unsafe {
                        pg_notice(
                            &format!(
                                "sift_col index \"{nm}\": heap read through the btree \"{bt_name}\" in key order, no row files"
                            ),
                            Some(det),
                            Some(hint),
                        )?;
                    }
                } else {
                    unsafe {
                        pg_notice(
                            &format!(
                                "sift_col index \"{nm}\": the heap is read, which costs less than the other sources of rows"
                            ),
                            Some(det),
                            Some(hint),
                        )?;
                    }
                }
            }
            5 => {
                let mut mt = SiftMemTrackerC::default();
                unsafe {
                    mcxt_switch(c.p[0].cast());
                    pg_mem_init_sub(
                        &mut mt,
                        c"col_build_choose",
                        c.p[1].cast(),
                        pg_mem_budget(1),
                    )?;
                    pg_mem_assert_within(&mut mt)?;
                }
            }
            6 => {
                if !c.p[0].is_null() {
                    unsafe { colb_old_close(c.p[0].cast()) };
                }
                if !c.p[2].is_null() {
                    let _ = unsafe { Box::from_raw(c.p[2].cast::<BtPlan>()) };
                }
                unsafe { mcxt_delete(c.p[1].cast()) };
            }
            7 => {
                let old = unsafe { &mut *c.p[2].cast::<ColOld>() };
                c.p[3] = unsafe { colb_old_build(c.p[0], c.p[1], old)? };
            }
            8 => {
                let bt = unsafe { &*c.p[3].cast::<BtPlan>() };
                c.p[4] =
                    unsafe { colb_btree_build_par(c.p[0], c.p[1], c.p[2], bt, c.i[0] as c_int)? };
            }
            _ => {}
        }
        Ok(())
    })();
    status_from_res(res, eb)
}
