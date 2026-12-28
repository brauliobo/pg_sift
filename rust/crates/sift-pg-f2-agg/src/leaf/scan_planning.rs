use crate::leaf::pg::CSiftStoreScanOpts;
use crate::leaf::pg_context::{
    sift_f2as_pg_err_raise, sift_f2as_pg_pin_aux, sift_r3_pg_list_len, sift_r3_pg_list_nth,
};
use crate::leaf::pg_req::{
    SiftF2AsPgReq, cbs_ext, cbs_main, f2_mcxt_switch, f2_op_err, f2_palloc_in, f2_rel_close,
    f2_rel_open, sift_f2as_answered, sift_f2as_lookup, sift_f2as_node_info, sift_f2as_prune,
    sift_f2as_rel_info, sift_f2as_scan_span, sift_f2as_scan_stat, sift_f2as_unit,
};
use crate::scan::fill::CAggScan;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::f2_bridge_stream::sift_f2_tid_range_excludes;
use sift_pg_agg_exec::gpu::scan_api::CSiftScanRowMask;
use sift_pg_agg_plan::plan::qual::adaptive::sift_afilt_dense;
use sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_granule_may_match;
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftF2PartPin, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::meta::key_marks::SiftKeyMarksC;
use sift_pg_f2_storage::storage::meta::key_plan_probe::sift_key_plan_overlaps;
use sift_pg_f2_storage::storage::part::base::read::sift_part_section;
use sift_pg_f2_storage::storage::root::scan::par::{
    sift_f2_scan_morsel_set_cdview, sift_f2_scan_morsel_set_view,
};
use sift_pg_f2_storage::storage::store::scan::sift_f2_store_morsel_set_cdview;
use sift_pg_f2_storage::storage::store::scan_rows::sift_store_pred_likely_selective;
use sift_pg_f2_storage::storage::store::types_scan::CSiftStorePart;
#[inline]
pub(crate) unsafe fn scan_mask_empty_rs(mask: *const u64, nrows: c_int) -> bool {
    let words = ((nrows.max(0) as usize) + 63) / 64;
    for w in 0..words {
        if unsafe { *mask.add(w) } != 0 {
            return false;
        }
    }
    true
}
pub unsafe fn sift_f2as_pg_stat_add(kind: c_int, n: u64) {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::default();
    r.i32s[1] = kind;
    r.u64s[0] = n;
    let _ = unsafe { sift_f2as_scan_stat(&mut r, &mut eb) };
}
pub unsafe fn sift_f2as_pg_stride_sub_count(km: &SiftKeyMarksC, g: u32) -> u32 {
    unsafe {
        let has_sub: bool = km.has_sub;
        let ngran: u32 = km.ngranules;
        if !has_sub || g >= ngran {
            return 0;
        }
        let off: *const u32 = km.sub_off;
        *off.add(g as usize + 1) - *off.add(g as usize)
    }
}
pub unsafe fn sift_f2as_pg_stride_sub_overlaps(
    plan: *const c_void,
    km: &SiftKeyMarksC,
    g: u32,
    i: u32,
    kb: u8,
) -> bool {
    unsafe {
        let off: *const u32 = km.sub_off;
        let base: *const u8 = km.sub_base;
        let stride: u32 = km.sub_stride;
        let key_bytes: u8 = km.key_bytes;
        let lo = base.add((*off.add(g as usize) + i) as usize * stride as usize);
        let hi = lo.add(usize::from(key_bytes));
        sift_key_plan_overlaps(plan.cast(), lo, hi, kb)
    }
}
pub unsafe fn sift_f2as_pg_stride_sub_time(
    km: &SiftKeyMarksC,
    g: u32,
    i: u32,
    tmin: &mut i64,
    tmax: &mut i64,
) -> bool {
    unsafe {
        let has_sub: bool = km.has_sub;
        let sub_time_col: u16 = km.sub_time_col;
        if !has_sub || sub_time_col == 0 {
            return false;
        }
        let off: *const u32 = km.sub_off;
        let base: *const u8 = km.sub_base;
        let stride: u32 = km.sub_stride;
        let key_bytes: u8 = km.key_bytes;
        let p = base
            .add((*off.add(g as usize) + i) as usize * stride as usize)
            .add(usize::from(key_bytes) * 2);
        *tmin = ptr::read_unaligned(p.cast::<i64>());
        *tmax = ptr::read_unaligned(p.add(8).cast::<i64>());
        true
    }
}
pub unsafe fn sift_f2as_pg_stride_read_tstride(
    rel: *mut HostRel,
    part: *const c_void,
    g: u32,
    nrows: c_int,
    n_out: &mut c_int,
    err: &mut SiftErrBuf,
) -> *mut sift_abi::ffi::CSiftTimeStride {
    unsafe {
        let mut r = SiftF2AsPgReq::sub(15).ptrs((rel, part.cast_mut())).u(0, g);
        if f2_op_err(5, &mut r, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let n = r.i32s[1];
        *n_out = n;
        if n != (nrows + 255) / 256 {
            let pgen: u64 = (*part.cast::<sift_pg_col::host::types::CSiftPart>())
                .hdr
                .part_gen;
            let msg = std::ffi::CString::new(format!(
                "The time stride count does not match granule {g}."
            ))
            .unwrap_or_default();
            sift_f2as_pg_err_raise(1, rel, pgen, msg.as_ptr(), ptr::null(), err);
            return ptr::null_mut();
        }
        r.p[2].cast()
    }
}
#[derive(Debug)]
pub struct SiftF2asPgFrontierUnitCallArgs<'a0> {
    pub fn_cb: *const c_void,
    pub s: *mut c_void,
    pub rel: *mut HostRel,
    pub e: *const CSiftPartitionEntry,
    pub d: *const CSiftPartDesc,
    pub px: *const sift_abi::HostPendingIndex,
    pub tv: *const CSiftPartTailView,
    pub mver: u64,
    pub arg: *mut c_void,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_frontier_unit_call(
    SiftF2asPgFrontierUnitCallArgs {
        fn_cb,
        s,
        rel,
        e,
        d,
        px,
        tv,
        mver,
        arg,
        err,
    }: SiftF2asPgFrontierUnitCallArgs<'_>,
) {
    let mut r = SiftF2AsPgReq::default()
        .p(0, fn_cb.cast_mut())
        .p(1, s)
        .p(2, rel)
        .p(3, e.cast_mut())
        .p(4, d.cast_mut())
        .p(5, px.cast_mut())
        .p(6, tv.cast_mut())
        .p(7, arg)
        .u64v(0, mver);
    let _ = unsafe { sift_f2as_unit(&mut r, err) };
}
#[derive(Debug)]
pub struct SiftF2asPgFrontierScanSpanArgs<'a0> {
    pub rel: *mut HostRel,
    pub s: *mut sift_abi::HostF2Scan,
    pub schema: *const c_void,
    pub pin: *mut c_void,
    pub pp: *const c_void,
    pub lo: u32,
    pub hi: u32,
    pub px: *const sift_abi::HostPendingIndex,
    pub snap: *mut sift_abi::HostSnap,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_frontier_scan_span(
    SiftF2asPgFrontierScanSpanArgs {
        rel,
        s,
        schema,
        pin,
        pp,
        lo,
        hi,
        px,
        snap,
        err,
    }: SiftF2asPgFrontierScanSpanArgs<'_>,
) {
    let mut r = SiftF2AsPgReq::default()
        .p(0, rel)
        .p(1, s)
        .p(2, schema.cast_mut())
        .p(3, pin)
        .p(4, pp.cast_mut())
        .p(5, px.cast_mut())
        .p(6, snap)
        .u(0, lo)
        .u(1, hi);
    let _ = unsafe { sift_f2as_scan_span(&mut r, err) };
}
pub unsafe fn sift_f2as_pg_store_pf_sel_info(
    p: *const c_void,
    dense_out: &mut bool,
    selective_out: &mut bool,
) {
    unsafe {
        let s = (*p.cast::<CSiftStorePart>()).s;
        let af = &raw const (*s).lf.af;
        let dense = sift_afilt_dense(af);
        let gseen: u32 = (*af).granules_seen;
        *dense_out = dense;
        *selective_out = sift_store_pred_likely_selective(&*p.cast::<CSiftStorePart>())
            && (gseen == 0 || !dense);
    }
}
pub unsafe fn sift_f2as_pg_store_pf_remote_op(
    p: *mut c_void,
    cur_g: u32,
    close: bool,
    err: &mut SiftErrBuf,
) {
    let store_part = p.cast::<CSiftStorePart>();
    unsafe {
        let rpf: *mut c_void = (*store_part).remote_pf;
        if close {
            let mut r = SiftF2AsPgReq::sub(9).p(0, rpf);
            let _ = f2_op_err(8, &mut r, err);
            (*store_part).remote_pf = ptr::null_mut();
        } else {
            let pin: *const CSiftF2PartPin = (*store_part).pin;
            let (part, gdir) = ((*pin).part, (*pin).gdir);
            let gs = sift_part_section(part, 3); // SEC_GRANULES == 3
            let ngran = (*part).hdr.ngranules;
            let off = if !gs.is_null() && cur_g < ngran {
                let gs_off: u64 = (*gs).off;
                gs_off + u64::from((*gdir.add(cur_g as usize)).data_off)
            } else {
                0
            };
            let mut r = SiftF2AsPgReq::sub(8).p(0, rpf).u64v(0, off);
            let _ = f2_op_err(8, &mut r, err);
        }
    }
}
pub unsafe fn sift_f2as_pg_store_pf_granule_wanted(
    p: *mut c_void,
    g: u32,
    err: &mut SiftErrBuf,
) -> bool {
    let store_part = p.cast::<CSiftStorePart>();
    unsafe {
        let s = (*store_part).s;
        let o: *const CSiftStoreScanOpts = (*s).o;
        let d: *const CSiftPartDesc = (*store_part).d;
        let pin: *mut CSiftF2PartPin = (*store_part).pin;
        let hcd: bool = (*store_part).has_col_delta;
        let pr = (*store_part).r;
        let (gd, filter) = (&*(*pin).gdir.add(g as usize), (*o).row_mask);
        let mask = if !filter.is_null() {
            let fn_p: *mut c_void = (*filter.cast::<CSiftScanRowMask>()).rows as *mut c_void;
            let arg: *mut c_void = (*filter.cast::<CSiftScanRowMask>()).arg.cast_mut();
            let mut mr = SiftF2AsPgReq::default()
                .p(0, fn_p)
                .p(1, arg)
                .u64v(0, (*d).part_gen)
                .u(0, g);
            if sift_f2as_lookup(&mut mr, err) != SiftStatus::Ok {
                return false;
            }
            mr.p[2].cast::<u64>()
        } else {
            ptr::null()
        };
        if !mask.is_null() && scan_mask_empty_rs(mask, c_int::from(gd.nrows)) {
            return false;
        }
        if (*o).tid_range
            && sift_f2_tid_range_excludes((*o).tid_lo, (*o).tid_hi, hcd, gd.tid_min, gd.tid_max)
        {
            return false;
        }
        let bridge = (*o).bridge;
        if !bridge.is_null() {
            let tix = sift_f2as_pg_pin_aux((*o).rel, pin, 2, 0, err);
            if crate::common::err_failed(err) {
                return false;
            }
            let te = &*tix
                .cast::<sift_abi::ffi::CSiftTidIndexEntry>()
                .add(g as usize);
            if !sift_tidbridge_granule_may_match(
                bridge.cast(),
                te.tid_min,
                te.tid_max,
                te.blk_bloom,
            ) {
                return false;
            }
        }
        let decided: *mut u8 = (*pr).decided.cast();
        let exc: *mut u8 = (*pr).exceptions.cast();
        let mut prr = SiftF2AsPgReq::default()
            .p(0, p)
            .u(0, g)
            .p(1, decided)
            .p(2, exc);
        if sift_f2as_prune(&mut prr, err) != SiftStatus::Ok || prr.i32s[1] != 0 {
            return false;
        }
        if mask.is_null() && (*o).bound.is_null() && !(*o).gran_sink.is_null() {
            let npreds = (*o).npreds;
            if npreds > 0 {
                let offer_dec: *mut u8 = (*s).offer_decided.cast();
                ptr::copy_nonoverlapping(decided, offer_dec, npreds as usize);
            }
            let mut ar = SiftF2AsPgReq::default().p(0, p).u(0, g);
            if sift_f2as_answered(&mut ar, err) != SiftStatus::Ok {
                return false;
            }
            let ans = ar.b[0];
            let nchk: u8 = (*pr).pf_nchecked;
            (*pr).pf_checked_g[usize::from(nchk)] = g;
            (*pr).pf_checked_ans[usize::from(nchk)] = ans;
            (*pr).pf_nchecked = nchk + 1;
            return !ans;
        }
        true
    }
}
pub unsafe fn sift_f2as_pg_store_pf_remote_emit(
    p: *mut c_void,
    spans: *const [u32; 2],
    nspans: c_int,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let s = (*p.cast::<CSiftStorePart>()).s;
        let o: *const CSiftStoreScanOpts = (*s).o;
        let pin: *const CSiftF2PartPin = (*p.cast::<CSiftStorePart>()).pin;
        let (part, dir) = ((*pin).part, (*pin).gdir);
        let gs = sift_part_section(part, 3);
        if gs.is_null() {
            return false;
        }
        let mut rpf: *mut c_void = (*p.cast::<CSiftStorePart>()).remote_pf;
        if rpf.is_null() {
            let mut or = SiftF2AsPgReq::sub(6).ptrs(((*o).rel, (*part).remote));
            if f2_op_err(8, &mut or, err) != SiftStatus::Ok || or.p[2].is_null() {
                return false;
            }
            rpf = or.p[2];
            (*p.cast::<CSiftStorePart>()).remote_pf = rpf;
        }
        let gs_off: u64 = (*gs).off;
        let ngran = (*part).hdr.ngranules;
        #[repr(C)]
        #[derive(Copy, Clone, Default)]
        struct RawRange {
            off: u64,
            len: u32,
        }
        let mut raw = [RawRange::default(); 64];
        let mut nraw = 0usize;
        for i in 0..nspans.max(0) as usize {
            if nraw >= raw.len() {
                break;
            }
            let sp = *spans.add(i);
            let mut g = sp[0];
            while g < sp[1] && nraw < raw.len() {
                if g < ngran {
                    let gd = &*dir.add(g as usize);
                    if gd.data_len > 0 {
                        raw[nraw] = RawRange {
                            off: gs_off + u64::from(gd.data_off),
                            len: gd.data_len,
                        };
                        nraw += 1;
                    }
                }
                g += 1;
            }
        }
        if nraw == 0 {
            return false;
        }
        let mut er = SiftF2AsPgReq::sub(7)
            .i(1, nraw as i32)
            .ptrs((rpf, raw.as_mut_ptr()));
        f2_op_err(8, &mut er, err) == SiftStatus::Ok
    }
}
/* ---- Small / Plan / Store-schema leaves ---- */
pub fn sift_f2as_pg_cpu_operator_cost() -> f64 {
    cbs_ext().f64s[3]
}
#[derive(Debug)]
pub struct SiftF2asPgPricePreaggSetupArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub root: *mut c_void,
    pub rel: *mut c_void,
    pub base: u32,
    pub spec: *mut c_void,
    pub scan: *const c_void,
    pub groups: f64,
    pub path: *mut c_void,
    pub rows_out: &'a0 mut f64,
    pub scan_rows_out: &'a1 mut f64,
    pub has_derived_out: &'a2 mut bool,
    pub open_cost_out: &'a3 mut f64,
    pub startup_out: &'a4 mut f64,
    pub emit_out: &'a5 mut f64,
    pub err: &'a6 mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_price_preagg_setup(
    SiftF2asPgPricePreaggSetupArgs {
        root,
        rel,
        base,
        spec,
        scan,
        groups,
        path,
        rows_out,
        scan_rows_out,
        has_derived_out,
        open_cost_out,
        startup_out,
        emit_out,
        err,
    }: SiftF2asPgPricePreaggSetupArgs<'_, '_, '_, '_, '_, '_, '_>,
) {
    let mut r = SiftF2AsPgReq::sub(7)
        .ptrs((root, rel, spec, scan.cast_mut(), path))
        .u(0, base)
        .f64v(0, groups);
    if unsafe { f2_op_err(12, &mut r, err) } == SiftStatus::Ok {
        {
            *rows_out = r.f64s[0];
            *scan_rows_out = r.f64s[1];
            *startup_out = r.f64s[2];
            *emit_out = r.f64s[3];
            *has_derived_out = r.b[0];
            if r.b[0] {
                *open_cost_out = f64::from_bits(r.u64s[0]);
            }
        }
    }
}
pub unsafe fn sift_f2as_pg_two_fanout_arm(
    ctxs: *mut c_void,
    idx: c_int,
    lead_idx: c_int,
    arms: *mut c_void,
    col_idx: *mut c_int,
    view: *const crate::source::small::CSiftF2ExtBatch,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let ctxs = ctxs.cast::<crate::two::core::abi::CTwoPreaggCtx>();
        let ctx_i = ctxs.add(idx as usize);
        let ctx_l = ctxs.add(lead_idx as usize);
        let u = (*ctx_i).u;
        let u_lead = (*ctx_l).u;
        let saved_pcol: *mut c_int = (*u).pcol;
        crate::two::fold::par_batch::two_preagg_batch_flush_rs(&mut *ctx_i, err);
        if crate::common::err_failed(err) {
            return;
        }
        let arm_i = arms
            .cast::<crate::two::core::abi::CSiftTwoSharedArm>()
            .add(idx as usize);
        (*arm_i).has_l0_overlay = true;
        let pull_l: *mut c_void = (*u_lead).pull;
        (*u).pull = pull_l;
        (*u).pcol = col_idx;
        let mut r = SiftF2AsPgReq::sub(10).ptrs((u, view.cast_mut()));
        let _ = f2_op_err(12, &mut r, err);
        (*u).pcol = saved_pcol;
        (*u).pull = ptr::null_mut();
    }
}
pub unsafe fn sift_f2as_pg_dlp_mvcc_ok(
    dlp: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    err: &mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(11).ptrs((dlp, snap));
    unsafe { f2_op_err(12, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_f2as_pg_dlp_unlock(dlp: *mut c_void, err: &mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(12).p(0, dlp);
    let _ = unsafe { f2_op_err(12, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_scan_plan_op(
    op: c_int,
    s_p: *mut c_void,
    ptr_a: *const c_void,
    arg_u: usize,
    fn_p: *const c_void,
    ptr_b: *mut c_void,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let state = s_p.cast::<CAggScan>();
        if op == 1 {
            let mut r = SiftF2AsPgReq::sub(5)
                .p(0, (*state).scan)
                .u64v(0, arg_u as u64)
                .p(1, fn_p.cast_mut())
                .p(2, ptr_b);
            let _ = f2_op_err(9, &mut r, err);
        } else if op == 2 {
            let _ = crate::proj::host_store::sift_r3_rs_f2_store_par_stream(
                s_p,
                arg_u,
                fn_p,
                ptr_b,
                ptr::null_mut(),
                err,
            );
        } else if op == 3 {
            let cx: *mut sift_abi::HostMemCtx = (*state).cx;
            let scan: *mut c_void = (*state).scan;
            let leaves: *mut c_void = (*state).leaves.cast();
            let nleaves: c_int = (*state).nleaves;
            let old = f2_mcxt_switch(cx);
            let px = if !fn_p.is_null() {
                let mut pr = SiftF2AsPgReq::sub(3).ptrs((fn_p.cast_mut(), ptr_b));
                let _ = f2_op_err(5, &mut pr, err);
                pr.p[2]
            } else {
                let mut sr = SiftF2AsPgReq::sub(4)
                    .p(0, ptr_a.cast_mut())
                    .i(1, arg_u as i32);
                let _ = f2_op_err(4, &mut sr, err);
                sr.p[1]
            };
            if !crate::common::err_failed(err) {
                let cbs = cbs_main();
                let mut mr = SiftF2AsPgReq::sub(3)
                    .ptrs((scan, cbs[2], s_p, leaves))
                    .i(1, nleaves)
                    .p(4, px);
                if f2_op_err(9, &mut mr, err) == SiftStatus::Ok && !ptr_a.is_null() {
                    sift_f2_scan_morsel_set_view(scan, ptr_a.cast());
                }
            }
            let _ = f2_mcxt_switch(old);
        } else if op == 4 {
            let mut r = SiftF2AsPgReq::sub(12).ptrs((s_p, fn_p.cast_mut(), ptr_b));
            let _ = f2_op_err(9, &mut r, err);
        } else if op == 5 {
            if arg_u != 0 {
                sift_f2_scan_morsel_set_cdview((*state).scan, fn_p, ptr_b);
            } else {
                sift_f2_store_morsel_set_cdview((*state).store_scan.cast(), fn_p.cast_mut(), ptr_b);
            }
        } else if op == 6 {
            if arg_u == 0 {
                let mut r = SiftF2AsPgReq::sub(4).ptrs(((*state).scan, ptr_b));
                let _ = f2_op_err(9, &mut r, err);
            } else if arg_u == 1 {
                let refs = f2_palloc_in(ptr::null_mut(), 456, false, err);
                if !crate::common::err_failed(err) {
                    let plan = ptr_b.cast::<sift_pg_agg_exec::abi::par::CSiftParPlan>();
                    ptr::write_bytes(plan, 0, 1);
                    (*plan).refs = refs;
                    (*plan).ref_bytes = 456;
                }
            } else {
                let _ = crate::proj::host_store::sift_r3_rs_f2_store_par_plan(
                    (*state).store_scan,
                    ptr_b,
                    err,
                );
            }
        } else {
            let mut r = SiftF2AsPgReq::sub(11).ptrs((s_p, ptr_a.cast_mut()));
            let _ = f2_op_err(9, &mut r, err);
        }
    }
}
pub unsafe fn sift_f2as_pg_inj_pgexpr_inputs(
    spec: *const c_void,
    drv: *const c_void,
    cols_out: *mut u8,
    nin_out: &mut c_int,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut item = Box::<crate::preagg::core::abi::CSiftAggPgItem>::new_uninit();
        item.as_mut_ptr().write_bytes(0, 1);
        let mut r = SiftF2AsPgReq::sub(17).i(1, 3).ptrs((
            spec.cast_mut(),
            drv.cast_mut(),
            item.as_mut_ptr(),
        ));
        if f2_op_err(12, &mut r, err) == SiftStatus::Ok {
            let nin: c_int = (*item.as_ptr()).nin;
            {
                *nin_out = nin;
                let nbytes = (nin.max(0) as usize) * 44; // sizeof(SiftAggCol)
                ptr::copy_nonoverlapping(
                    (&raw const (*item.as_ptr()).col).cast(),
                    cols_out,
                    nbytes,
                );
            }
        }
    }
}
pub unsafe fn sift_f2as_pg_inj_elem_eval_batch(
    eev: *mut c_void,
    v0: *const CSiftVec,
    cnt: u32,
    keep: *mut u64,
    err: &mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(17)
        .i(1, 4)
        .u(0, cnt)
        .ptrs((eev, v0.cast_mut(), keep));
    let _ = unsafe { f2_op_err(12, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_inj_run_derive(
    spec: *const c_void,
    em: *mut c_void,
    k: c_int,
    cnt: u32,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let kind: c_int = (*spec.cast::<sift_pg_agg_exec::abi::spec::CSiftAggSpec>()).derive
            [k as usize]
            .kind as i32;
        let mut r = SiftF2AsPgReq::sub(17)
            .i(1, if kind == 7 { 5 } else { 6 })
            .i(2, k)
            .u(0, cnt)
            .p(0, em);
        let _ = f2_op_err(12, &mut r, err);
    }
}
pub fn sift_f2as_pg_max_scale() -> c_int {
    cbs_ext().i32s[1]
}
pub unsafe fn sift_f2as_pg_col_def_datum_ok(cd: &CColDef, nleaves: c_int) -> bool {
    use sift_abi::col::*;
    unsafe {
        let arrlen_head =
            cd.r#type == SIFT_COLT_VARLENA && cd.lanes == 2 && (cd.flags & 0x0004) == 0;
        let has_shape = cd.lane == 0 && cd.r#type == SIFT_COLT_VARLENA && (cd.flags & 0x0004) != 0;
        let vlanes = if arrlen_head || has_shape || cd.lanes < 2 {
            1
        } else {
            c_int::from(cd.lanes)
        };
        let derived_or_noimg = (cd.flags & (0x0002 | 0x0020 | 0x0008)) != 0;
        if cd.lane != 0
            || cd.kind != SIFT_COLK_SCALAR
            || derived_or_noimg
            || cd.path.is_null()
            || *cd.path != 0
            || nleaves < vlanes
        {
            return false;
        }
        match cd.r#type {
            SIFT_COLT_MONEY | SIFT_COLT_TIME | SIFT_COLT_ENUM | SIFT_COLT_NUMERIC
            | SIFT_COLT_INTERVAL => true,
            SIFT_COLT_TEXT | SIFT_COLT_UUID | SIFT_COLT_BYTEA | SIFT_COLT_VARLENA
            | SIFT_COLT_MACADDR | SIFT_COLT_MACADDR8 | SIFT_COLT_TIMETZ | SIFT_COLT_OTHER => {
                cd.store == SIFT_COLS_STR
            }
            _ => false,
        }
    }
}
pub unsafe fn sift_f2as_pg_store_from_oid(
    relid: u32,
    is_table: bool,
    check_trusted: bool,
    trusted_out: &mut bool,
    err: &mut SiftErrBuf,
) -> *const c_void {
    unsafe {
        let mut r = SiftF2AsPgReq::sub(3).u(0, relid);
        if f2_op_err(3, &mut r, err) != SiftStatus::Ok {
            return ptr::null();
        }
        let st = r.p[1];
        *trusted_out = true;
        if check_trusted && is_table && !st.is_null() {
            let rel = f2_rel_open(0, relid, 1, err);
            if rel.is_null() {
                return ptr::null();
            }
            let mut tr = SiftF2AsPgReq::sub(6).ptrs((rel, st));
            let ok = f2_op_err(3, &mut tr, err) == SiftStatus::Ok;
            let _ = f2_rel_close(0, rel, 1, err);
            if ok {
                *trusted_out = tr.u64s[0] == 0;
            }
        }
        st
    }
}
pub unsafe fn sift_f2as_pg_proj_sort_offered(rel: *const c_void) -> bool {
    unsafe {
        let mut rr = SiftF2AsPgReq::default();
        let mut eb = SiftErrBuf::default();
        rr.p[0] = rel.cast_mut();
        let _ = sift_f2as_rel_info(&mut rr, &mut eb);
        let paths = rr.p[2];
        let target = cbs_ext().p[4];
        let n = sift_r3_pg_list_len(paths.cast());
        for i in 0..n {
            let p = sift_r3_pg_list_nth(paths.cast(), i);
            let mut nr = SiftF2AsPgReq::default().p(0, p);
            let _ = sift_f2as_node_info(&mut nr, &mut eb);
            if nr.i32s[1] == 11 && nr.p[1] == target {
                return true;
            }
        }
        false
    }
}
