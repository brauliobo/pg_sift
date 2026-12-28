use crate::leaf::pg::CSiftStoreScanOpts;
use crate::leaf::pg_context::{
    sift_f2as_pg_err_raise, sift_f2as_pg_pin_aux, sift_r3_pg_list_len, sift_r3_pg_list_nth,
};
use crate::leaf::pg_req::{
    cbs_ext, cbs_main, expr, f2_mcxt_switch, f2_rel_close, f2_rel_open, scan, sift_f2as_answered,
    sift_f2as_lookup, sift_f2as_node_info, sift_f2as_prune, sift_f2as_rel_info,
    sift_f2as_scan_span, sift_f2as_scan_stat, sift_f2as_unit,
};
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
use sift_pg_f2_storage::storage::root::scan::par::sift_f2_scan_morsel_set_view;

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
    let mut r = expr::F2AsScanStat {
        ..Default::default()
    };
    let mut eb = SiftErrBuf::default();
    r.statistic = kind;
    r.amount = n;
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
    plan: *const sift_abi::handles::Plan,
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
    part: *const sift_abi::handles::SiftPart,
    g: u32,
    nrows: c_int,
    n_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> *mut sift_abi::ffi::CSiftTimeStride {
    unsafe {
        let mut r_ptr2: *mut u8 = core::ptr::null_mut();
        let mut r_index1: i32 = Default::default();
        if {
            scan::sift_pg_f2scan_part_read_tstride(
                rel.cast(),
                (part.cast_mut()).cast(),
                (&raw mut r_ptr2).cast(),
                g,
                &raw mut r_index1,
                err,
            )
        } != SiftStatus::Ok
        {
            return ptr::null_mut();
        }
        let n = r_index1;
        *n_out = n;
        if n != (nrows + 255) / 256 {
            let pgen: u64 = (*part.cast::<sift_pg_col::host::types::CSiftPart>())
                .hdr
                .part_gen;
            let msg = std::ffi::CString::new(format!(
                "The time stride count does not match granule {g}."
            ))
            .unwrap_or_default();
            {
                sift_f2as_pg_err_raise(1, rel, pgen, msg.as_ptr(), ptr::null(), err)
            };
            return ptr::null_mut();
        }
        r_ptr2.cast()
    }
}
#[derive(Debug)]
pub struct SiftF2asPgFrontierUnitCallArgs {
    pub fn_cb: *const c_void,
    pub s: *mut c_void,
    pub rel: *mut HostRel,
    pub e: *const CSiftPartitionEntry,
    pub d: *const CSiftPartDesc,
    pub px: *const sift_abi::HostPendingIndex,
    pub tv: *const CSiftPartTailView,
    pub mver: u64,
    pub arg: *mut c_void,
    pub err: *mut SiftErrBuf,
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
    }: SiftF2asPgFrontierUnitCallArgs,
) -> SiftStatus {
    let mut request = expr::F2AsUnit {
        callback: fn_cb.cast_mut().cast(),
        scan: s.cast(),
        relation: rel.cast(),
        entry: e.cast_mut().cast(),
        descriptor: d.cast_mut().cast(),
        pending: px.cast_mut().cast(),
        tail: tv.cast_mut().cast(),
        manifest_version: mver,
        argument: arg,
    };
    unsafe { sift_f2as_unit(&mut request, err) }
}
#[derive(Debug)]
pub struct SiftF2asPgFrontierScanSpanArgs {
    pub rel: *mut HostRel,
    pub s: *mut sift_abi::HostF2Scan,
    pub schema: *const sift_abi::handles::SiftColSchema,
    pub pin: *mut c_void,
    pub pp: *const c_void,
    pub lo: u32,
    pub hi: u32,
    pub px: *const sift_abi::HostPendingIndex,
    pub snap: *mut sift_abi::HostSnap,
    pub err: *mut SiftErrBuf,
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
    }: SiftF2asPgFrontierScanSpanArgs,
) {
    let mut r = expr::F2AsScanSpan {
        relation: rel.cast(),
        scan: s.cast(),
        schema: schema.cast_mut().cast(),
        pin: pin.cast(),
        predicates: pp.cast_mut().cast(),
        pending: px.cast_mut().cast(),
        snapshot: snap.cast(),
        start: lo,
        end: hi,
    };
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
        *selective_out = sift_store_pred_likely_selective(&*p.cast()) && (gseen == 0 || !dense);
    }
}
pub unsafe fn sift_f2as_pg_store_pf_remote_op(
    p: *mut c_void,
    cur_g: u32,
    close: bool,
    err: *mut SiftErrBuf,
) {
    let store_part = p.cast::<CSiftStorePart>();
    unsafe {
        let rpf = (*store_part).remote_pf;
        if close {
            let _ = scan::sift_pg_f2scan_tier_pf_close(rpf.cast(), err);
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
            let _ = { scan::sift_pg_f2scan_tier_pf_advance(rpf.cast(), off, err) };
        }
    }
}
pub unsafe fn sift_f2as_pg_store_pf_granule_wanted(
    p: *mut c_void,
    g: u32,
    err: *mut SiftErrBuf,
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
            let fn_p = (*filter.cast::<CSiftScanRowMask>()).rows as *mut u8;
            let arg = (*filter.cast::<CSiftScanRowMask>()).arg.cast_mut();
            let mut mr = expr::F2AsLookup {
                callback: fn_p.cast(),
                context: arg.cast(),
                key: (*d).part_gen,
                index: g,
                ..Default::default()
            };
            if sift_f2as_lookup(&mut mr, err) != SiftStatus::Ok {
                return false;
            }
            mr.result.cast::<u64>()
        } else {
            ptr::null()
        };
        if !mask.is_null() && { scan_mask_empty_rs(mask, c_int::from(gd.nrows)) } {
            return false;
        }
        if {
            (*o).tid_range
                && sift_f2_tid_range_excludes((*o).tid_lo, (*o).tid_hi, hcd, gd.tid_min, gd.tid_max)
        } {
            return false;
        }
        let bridge = { (*o).bridge };
        if !bridge.is_null() {
            let tix = { sift_f2as_pg_pin_aux((*o).rel, pin, 2, 0, err) };
            if crate::common::err_failed(err) {
                return false;
            }
            let te = {
                &*tix
                    .cast::<sift_abi::ffi::CSiftTidIndexEntry>()
                    .add(g as usize)
            };
            if !{
                sift_tidbridge_granule_may_match(
                    bridge.cast(),
                    te.tid_min,
                    te.tid_max,
                    te.blk_bloom,
                )
            } {
                return false;
            }
        }
        let decided: *mut u8 = (*pr).decided.cast();
        let exc: *mut u8 = (*pr).exceptions.cast();
        let mut prr = expr::F2AsPrune {
            store: p.cast(),
            granule: g,
            predicates: decided.cast(),
            context: exc.cast(),
            ..Default::default()
        };
        if sift_f2as_prune(&mut prr, err) != SiftStatus::Ok || prr.verdict != 0 {
            return false;
        }
        if mask.is_null() && { (*o).bound.is_null() && !(*o).gran_sink.is_null() } {
            let npreds = { (*o).npreds };
            if npreds > 0 {
                let offer_dec: *mut u8 = (*s).offer_decided.cast();
                ptr::copy_nonoverlapping(decided, offer_dec, npreds as usize);
            }
            let mut ar = sift_pg_base::req!(expr::F2AsAnswered; store: (p).cast(), granule: g);
            if { sift_f2as_answered(&mut ar, err) } != SiftStatus::Ok {
                return false;
            }
            let ans = ar.answered;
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
    err: *mut SiftErrBuf,
) -> bool {
    let s = unsafe { (*p.cast::<CSiftStorePart>()).s };
    let o: *const CSiftStoreScanOpts = unsafe { (*s).o };
    let pin: *const CSiftF2PartPin = unsafe { (*p.cast::<CSiftStorePart>()).pin };
    let (part, dir) = unsafe { ((*pin).part, (*pin).gdir) };
    let gs = unsafe { sift_part_section(part, 3) };
    if gs.is_null() {
        return false;
    }
    let mut rpf = unsafe { (*p.cast::<CSiftStorePart>()).remote_pf };
    if rpf.is_null() {
        let mut or_ptr2: *mut u8 = core::ptr::null_mut();
        if unsafe {
            scan::sift_pg_f2scan_tier_host_pf_open(
                ((*o).rel).cast(),
                ((*part).remote).cast(),
                (&raw mut or_ptr2).cast(),
                err,
            )
        } != SiftStatus::Ok
            || or_ptr2.is_null()
        {
            return false;
        }
        rpf = or_ptr2.cast();
        unsafe { (*p.cast::<CSiftStorePart>()).remote_pf = rpf };
    }
    let gs_off: u64 = unsafe { (*gs).off };
    let ngran = unsafe { (*part).hdr.ngranules };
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
        let sp = unsafe { *spans.add(i) };
        let mut g = sp[0];
        while g < sp[1] && nraw < raw.len() {
            if g < ngran {
                let gd = unsafe { &*dir.add(g as usize) };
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
    unsafe {
        scan::sift_pg_f2scan_tier_pf_enqueue(
            rpf.cast(),
            (raw.as_mut_ptr()).cast(),
            nraw as c_int,
            err,
        ) == SiftStatus::Ok
    }
}
/* ---- Small / Plan / Store-schema leaves ---- */
pub unsafe fn sift_f2as_pg_cpu_operator_cost() -> f64 {
    cbs_ext().cpu_operator
}
#[derive(Debug)]
pub struct SiftF2asPgPricePreaggSetupArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub rel: *mut sift_abi::HostRel,
    pub base: u32,
    pub spec: *mut sift_abi::handles::SiftAggSpec,
    pub scan: *const sift_abi::HostIndexScan,
    pub groups: f64,
    pub path: *mut sift_abi::PgNode,
    pub rows_out: &'a0 mut f64,
    pub scan_rows_out: &'a1 mut f64,
    pub has_derived_out: &'a2 mut bool,
    pub open_cost_out: &'a3 mut f64,
    pub startup_out: &'a4 mut f64,
    pub emit_out: &'a5 mut f64,
    pub err: *mut SiftErrBuf,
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
    }: SiftF2asPgPricePreaggSetupArgs<'_, '_, '_, '_, '_, '_>,
) {
    let mut r_flag0: bool = Default::default();
    let mut r_value0: u64 = Default::default();
    let mut r_float0: f64 = groups;
    let mut r_float1: f64 = Default::default();
    let mut r_float2: f64 = Default::default();
    let mut r_float3: f64 = Default::default();
    if unsafe {
        scan::sift_pg_f2scan_agg_preagg_base_scan_rows(
            root.cast(),
            rel.cast(),
            spec.cast(),
            (scan.cast_mut()).cast(),
            path.cast(),
            &raw mut r_flag0,
            base,
            &raw mut r_value0,
            &raw mut r_float0,
            &raw mut r_float1,
            &raw mut r_float2,
            &raw mut r_float3,
            err,
        )
    } == SiftStatus::Ok
    {
        {
            *rows_out = r_float0;
            *scan_rows_out = r_float1;
            *startup_out = r_float2;
            *emit_out = r_float3;
            *has_derived_out = r_flag0;
            if r_flag0 {
                *open_cost_out = f64::from_bits(r_value0);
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
    err: *mut SiftErrBuf,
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
        let pull_l = (*u_lead).pull;
        (*u).pull = pull_l;
        (*u).pcol = col_idx;
        let _ = scan::sift_pg_f2scan_f2_unnest_batch(u.cast(), view.cast_mut().cast(), err);
        (*u).pcol = saved_pcol;
        (*u).pull = ptr::null_mut();
    }
}
pub unsafe fn sift_f2as_pg_dlp_mvcc_ok(
    dlp: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r_flag0: bool = Default::default();
    unsafe {
        scan::sift_pg_f2scan_derived_list_mvcc_ok(dlp.cast(), snap.cast(), &raw mut r_flag0, err)
            == SiftStatus::Ok
            && r_flag0
    }
}
pub unsafe fn sift_f2as_pg_dlp_unlock(dlp: *mut c_void, err: *mut SiftErrBuf) {
    let _ = unsafe { scan::sift_pg_f2scan_derived_list_unlock(dlp.cast(), err) };
}
pub(crate) unsafe fn begin_index_morsel(
    s: *mut crate::scan::fill::CAggScan,
    staged: *const u64,
    nstaged: u32,
    lookup: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let old = f2_mcxt_switch((*s).cx);
        let mut index = ptr::null_mut();
        if lookup.is_null() {
            let _ = scan::sift_pg_f2scan_f2_staged_index(
                staged.cast_mut(),
                &mut index,
                nstaged as c_int,
                err,
            );
        } else {
            let _ = scan::sift_pg_f2scan_pdel_lookup(lookup.cast_mut(), arg, &mut index, err);
        }
        if !crate::common::err_failed(err) {
            let status = scan::sift_pg_f2scan_f2_scan_morsel_begin(
                (*s).scan,
                cbs_main()[2].cast(),
                s.cast(),
                (*s).leaves,
                index,
                (*s).nleaves,
                err,
            );
            if status == SiftStatus::Ok && !staged.is_null() {
                sift_f2_scan_morsel_set_view((*s).scan, staged);
            }
        }
        let _ = f2_mcxt_switch(old);
    }
}
pub unsafe fn sift_f2as_pg_inj_pgexpr_inputs(
    spec: *const sift_abi::handles::SiftAggSpec,
    drv: *const c_void,
    cols_out: *mut u8,
    nin_out: &mut c_int,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let mut item = Box::<crate::preagg::core::abi::CSiftAggPgItem>::new_uninit();
        item.as_mut_ptr().write_bytes(0, 1);
        if scan::sift_pg_f2scan_agg_pgexpr_item(
            spec.cast_mut().cast(),
            drv.cast_mut().cast(),
            item.as_mut_ptr().cast(),
            err,
        ) == SiftStatus::Ok
        {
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
    eev: *mut sift_abi::handles::SiftAggElemEval,
    v0: *const CSiftVec,
    cnt: u32,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_agg_elem_eval(
            eev.cast(),
            (v0.cast_mut()).cast(),
            keep.cast(),
            cnt,
            err,
        )
    };
}
pub unsafe fn sift_f2as_pg_inj_run_derive(
    spec: *const sift_abi::handles::SiftAggSpec,
    em: *mut c_void,
    k: c_int,
    cnt: u32,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let kind: c_int = (*spec.cast::<sift_pg_agg_exec::abi::spec::CSiftAggSpec>()).derive
            [k as usize]
            .kind as c_int;
        let _ = if kind == 7 {
            scan::sift_pg_f2scan_un_emit_pg_pairs(em.cast(), k, err)
        } else {
            scan::sift_pg_f2scan_un_emit_arith_pairs(em.cast(), cnt, k, err)
        };
    }
}
pub unsafe fn sift_f2as_pg_max_scale() -> c_int {
    cbs_ext().max_scale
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
    err: *mut SiftErrBuf,
) -> *const c_void {
    unsafe {
        let mut r_ptr1: *mut u8 = core::ptr::null_mut();
        if { scan::sift_pg_f2scan_f2_store_from_oid((&raw mut r_ptr1).cast(), relid, err) }
            != SiftStatus::Ok
        {
            return ptr::null();
        }
        let st = r_ptr1;
        *trusted_out = true;
        if check_trusted && is_table && !st.is_null() {
            let rel = { f2_rel_open(0, relid, 1, err) };
            if rel.is_null() {
                return ptr::null();
            }
            let mut tr_value0: u64 = Default::default();
            let ok = {
                scan::sift_pg_f2scan_f2_key_trusted_gen(
                    rel.cast(),
                    st.cast(),
                    &raw mut tr_value0,
                    err,
                ) == SiftStatus::Ok
            };
            let _ = { f2_rel_close(0, rel, 1, err) };
            if ok {
                *trusted_out = tr_value0 == 0;
            }
        }
        st.cast()
    }
}
pub unsafe fn sift_f2as_pg_proj_sort_offered(rel: *const sift_abi::HostRel) -> bool {
    unsafe {
        let mut rr = expr::F2AsRelInfo {
            ..Default::default()
        };
        let mut eb = SiftErrBuf::zero();
        rr.relation = rel.cast_mut().cast();
        let _ = { sift_f2as_rel_info(&mut rr, &mut eb) };
        let paths = rr.paths;
        let target = { cbs_ext().path_methods };
        let n = { sift_r3_pg_list_len(paths.cast()) };
        for i in 0..n {
            let p = { sift_r3_pg_list_nth(paths.cast(), i) };
            let mut nr = sift_pg_base::req!(expr::F2AsNodeInfo; node: (p).cast());
            let _ = { sift_f2as_node_info(&mut nr, &mut eb) };
            if nr.kind == 11 && nr.arguments == target {
                return true;
            }
        }
        false
    }
}
