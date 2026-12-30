use crate::leaf::pg_context::{
    sift_f2as_pg_err_raise, sift_f2as_pg_pin_aux,
};
use crate::leaf::pg_req::{
    cbs_ext, cbs_main, expr, f2_rel_close, f2_rel_open, scan, sift_f2as_answered, sift_f2as_lookup,
    sift_f2as_node_info, sift_f2as_prune, sift_f2as_rel_info, sift_f2as_scan_span,
    sift_f2as_scan_stat, sift_f2as_unit,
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
    CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::meta::key_marks::SiftKeyMarksC;
use sift_pg_f2_storage::storage::meta::key_plan_probe::sift_key_plan_overlaps;
use sift_pg_f2_storage::storage::part::base::read::sift_part_section;
use sift_pg_f2_storage::storage::root::scan::par::sift_f2_scan_morsel_set_view;

use sift_pg_f2_storage::storage::store::scan_rows::sift_store_pred_likely_selective;
use sift_pg_f2_storage::storage::store::types_scan::CSiftStorePart;
#[inline]
pub(crate) unsafe fn scan_mask_empty_rs(mask: *const u64, nrows: c_int) -> bool {
    let words = (nrows.max(0) as usize).div_ceil(64);
    unsafe { sift_pg_base::guard::opt_slice(mask, words) }
        .iter()
        .all(|&w| w == 0)
}
pub unsafe fn sift_f2as_pg_stat_add(kind: c_int, n: u64) {
    let mut r = expr::F2AsScanStat {
        statistic: kind,
        amount: n,
    };
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { sift_f2as_scan_stat(&mut r, &mut eb) };
}
pub unsafe fn sift_f2as_pg_stride_sub_count(km: &SiftKeyMarksC, g: u32) -> u32 {
    if !km.has_sub || g >= km.ngranules {
        return 0;
    }
    let gi = g as usize;
    let offs = unsafe { sift_pg_base::guard::opt_slice(km.sub_off, gi + 2) };
    offs[gi + 1] - offs[gi]
}
pub unsafe fn sift_f2as_pg_stride_sub_overlaps(
    plan: *const sift_abi::handles::Plan,
    km: &SiftKeyMarksC,
    g: u32,
    i: u32,
    kb: u8,
) -> bool {
    unsafe {
        let gi = g as usize;
        let off = sift_pg_base::guard::opt_slice(km.sub_off, gi + 1)[gi];
        let lo = km.sub_base.add((off + i) as usize * km.sub_stride as usize);
        let hi = lo.add(usize::from(km.key_bytes));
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
    if !km.has_sub || km.sub_time_col == 0 {
        return false;
    }
    unsafe {
        let gi = g as usize;
        let off = sift_pg_base::guard::opt_slice(km.sub_off, gi + 1)[gi];
        let p = km
            .sub_base
            .add((off + i) as usize * km.sub_stride as usize)
            .add(usize::from(km.key_bytes) * 2);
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
        if scan::sift_pg_f2scan_part_read_tstride(
            rel.cast(),
            crate::common::host_arg(part),
            (&raw mut r_ptr2).cast(),
            g,
            &raw mut r_index1,
            err,
        ) != SiftStatus::Ok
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

            sift_f2as_pg_err_raise(1, rel, pgen, msg.as_ptr(), ptr::null(), err);
            return ptr::null_mut();
        }
        r_ptr2.cast()
    }
}
pub unsafe fn sift_f2as_pg_frontier_unit_call(
    fn_cb: *const c_void,
    s: *mut c_void,
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    px: *const sift_abi::HostPendingIndex,
    tv: *const CSiftPartTailView,
    mver: u64,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut request = expr::F2AsUnit {
        callback: crate::common::host_arg(fn_cb),
        scan: s.cast(),
        relation: rel.cast(),
        entry: crate::common::host_arg(e),
        descriptor: crate::common::host_arg(d),
        pending: crate::common::host_arg(px),
        tail: crate::common::host_arg(tv),
        manifest_version: mver,
        argument: arg,
    };
    unsafe { sift_f2as_unit(&mut request, err) }
}
pub unsafe fn sift_f2as_pg_frontier_scan_span(
    rel: *mut HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const sift_abi::handles::SiftColSchema,
    pin: *mut c_void,
    pp: *const c_void,
    lo: u32,
    hi: u32,
    px: *const sift_abi::HostPendingIndex,
    snap: *mut sift_abi::HostSnap,
    err: *mut SiftErrBuf,
) {
    let mut r = expr::F2AsScanSpan {
        relation: rel.cast(),
        scan: s.cast(),
        schema: crate::common::host_arg(schema),
        pin: pin.cast(),
        predicates: crate::common::host_arg(pp),
        pending: crate::common::host_arg(px),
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
    unsafe {
        let store_part = &mut *p.cast::<CSiftStorePart>();
        let rpf = store_part.remote_pf;
        if close {
            let _ = scan::sift_pg_f2scan_tier_pf_close(rpf.cast(), err);
            store_part.remote_pf = ptr::null_mut();
        } else {
            let pin = &*store_part.pin;
            let part = &*pin.part;
            let gs = sift_part_section(pin.part, 3); // SEC_GRANULES == 3
            let off = if let Some(gsr) = gs.as_ref()
                && cur_g < part.hdr.ngranules
            {
                let gdirs = sift_pg_base::guard::opt_slice(pin.gdir, part.hdr.ngranules as usize);
                gsr.off + u64::from(gdirs[cur_g as usize].data_off)
            } else {
                0
            };
            let _ = scan::sift_pg_f2scan_tier_pf_advance(rpf.cast(), off, err);
        }
    }
}
pub unsafe fn sift_f2as_pg_store_pf_granule_wanted(
    p: *mut c_void,
    g: u32,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let sp = &*p.cast::<CSiftStorePart>();
        let s = &*sp.s;
        let o = &*s.o;
        let d = &*sp.d;
        let pin = sp.pin;
        let hcd = sp.has_col_delta;
        let pr = &mut *sp.r;
        let gd = &*(*pin).gdir.add(g as usize);
        let mask = if let Some(rm) = o.row_mask.cast::<CSiftScanRowMask>().as_ref() {
            let mut mr = expr::F2AsLookup {
                callback: (rm.rows as *mut u8).cast(),
                context: crate::common::host_arg(rm.arg),
                key: d.part_gen,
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
        if !mask.is_null() && scan_mask_empty_rs(mask, c_int::from(gd.nrows)) {
            return false;
        }
        if o.tid_range
            && sift_f2_tid_range_excludes(o.tid_lo, o.tid_hi, hcd, gd.tid_min, gd.tid_max)
        {
            return false;
        }
        let bridge = o.bridge;
        if !bridge.is_null() && !hcd {
            let tix = sift_f2as_pg_pin_aux(o.rel, pin, 2, 0, err);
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
        let decided: *mut u8 = pr.decided.cast();
        let exc: *mut u8 = pr.exceptions.cast();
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
        if mask.is_null() && o.bound.is_null() && !o.gran_sink.is_null() {
            let npreds = o.npreds;
            if npreds > 0 {
                sift_pg_base::guard::copy_opt(decided, s.offer_decided.cast(), npreds as usize);
            }
            let mut ar = expr::F2AsAnswered {
                store: p.cast(),
                granule: g,
                ..Default::default()
            };
            if sift_f2as_answered(&mut ar, err) != SiftStatus::Ok {
                return false;
            }
            let ans = ar.answered;
            let nchk = usize::from(pr.pf_nchecked);
            pr.pf_checked_g[nchk] = g;
            pr.pf_checked_ans[nchk] = ans;
            pr.pf_nchecked += 1;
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
    unsafe {
        let sp = &mut *p.cast::<CSiftStorePart>();
        let o = &*(*sp.s).o;
        let pin = &*sp.pin;
        let part = &*pin.part;
        let Some(gs) = sift_part_section(pin.part, 3).as_ref() else {
            return false;
        };
        let mut rpf = sp.remote_pf;
        if rpf.is_null() {
            let mut or_ptr2: *mut u8 = core::ptr::null_mut();
            if scan::sift_pg_f2scan_tier_host_pf_open(
                o.rel.cast(),
                part.remote.cast(),
                (&raw mut or_ptr2).cast(),
                err,
            ) != SiftStatus::Ok
                || or_ptr2.is_null()
            {
                return false;
            }
            rpf = or_ptr2.cast();
            sp.remote_pf = rpf;
        }
        let gs_off = gs.off;
        let ngran = part.hdr.ngranules;
        let dirs = sift_pg_base::guard::opt_slice(pin.gdir, ngran as usize);
        #[derive(Copy, Clone, Default)]
        #[repr(C)]
        struct RawRange {
            off: u64,
            len: u32,
        }
        let mut raw = [RawRange::default(); 64];
        let mut nraw = 0usize;
        for &span in sift_pg_base::guard::opt_slice(spans, nspans.max(0) as usize) {
            if nraw >= raw.len() {
                break;
            }
            for g in span[0]..span[1] {
                if nraw >= raw.len() {
                    break;
                }
                if let Some(gd) = dirs.get(g as usize)
                    && gd.data_len > 0
                {
                    raw[nraw] = RawRange {
                        off: gs_off + u64::from(gd.data_off),
                        len: gd.data_len,
                    };
                    nraw += 1;
                }
            }
        }
        if nraw == 0 {
            return false;
        }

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
pub unsafe fn sift_f2as_pg_price_preagg_setup(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRel,
    base: u32,
    spec: *mut sift_abi::handles::SiftAggSpec,
    scan: *const sift_abi::HostIndexScan,
    groups: f64,
    path: *mut sift_abi::PgNode,
    rows_out: &mut f64,
    scan_rows_out: &mut f64,
    has_derived_out: &mut bool,
    open_cost_out: &mut f64,
    startup_out: &mut f64,
    emit_out: &mut f64,
    err: *mut SiftErrBuf,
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
            crate::common::host_arg(scan),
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
        let ctx_i = &mut *ctxs.add(idx as usize);
        let u = &mut *ctx_i.u;
        let u_lead = &*(*ctxs.add(lead_idx as usize)).u;
        let saved_pcol = u.pcol;
        if let Err(e) = crate::two::fold::par_batch::two_preagg_batch_flush_rs(ctx_i) {
            let _ = crate::common::result_to_status(err, Err(e));
            return;
        }
        let arm_i = &mut *arms
            .cast::<crate::two::core::abi::CSiftTwoSharedArm>()
            .add(idx as usize);
        arm_i.has_l0_overlay = true;
        u.pull = u_lead.pull;
        u.pcol = col_idx;
        let _ = scan::sift_pg_f2scan_f2_unnest_batch(
            ctx_i.u.cast(),
            crate::common::host_arg(view),
            err,
        );
        u.pcol = saved_pcol;
        u.pull = ptr::null_mut();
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
        let sr = &*s;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sr.cx);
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
                sr.scan,
                cbs_main()[2].cast(),
                s.cast(),
                sr.leaves,
                index,
                sr.nleaves,
                err,
            );
            if status == SiftStatus::Ok && !staged.is_null() {
                sift_f2_scan_morsel_set_view(sr.scan, staged);
            }
        }
        drop(_old_mcxt);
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
        let mut item: Box<crate::preagg::core::abi::CSiftAggPgItem> =
            Box::new(sift_pg_base::zero::FromZeros::new_zeroed());
        if scan::sift_pg_f2scan_agg_pgexpr_item(
            spec.cast_mut(),
            crate::common::host_arg(drv),
            (&raw mut *item).cast(),
            err,
        ) == SiftStatus::Ok
        {
            let nin: c_int = item.nin;
            {
                *nin_out = nin;
                let nbytes = (nin.max(0) as usize) * 44; // sizeof(SiftAggCol)
                sift_pg_base::guard::copy_opt((&raw const item.col).cast(), cols_out, nbytes);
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
            crate::common::host_arg(v0),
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
        if scan::sift_pg_f2scan_f2_store_from_oid((&raw mut r_ptr1).cast(), relid, err)
            != SiftStatus::Ok
        {
            return ptr::null();
        }
        let st = r_ptr1;
        *trusted_out = true;
        if check_trusted && is_table && !st.is_null() {
            let rel = f2_rel_open(0, relid, 1, err);
            if rel.is_null() {
                return ptr::null();
            }
            let mut tr_value0: u64 = Default::default();
            let ok = scan::sift_pg_f2scan_f2_key_trusted_gen(
                rel.cast(),
                st.cast(),
                &raw mut tr_value0,
                err,
            ) == SiftStatus::Ok;
            let _ = f2_rel_close(0, rel, 1, err);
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
        rr.relation = rel.cast_mut();
        let _ = sift_f2as_rel_info(&mut rr, &mut eb);
        let paths = rr.paths;
        let target = cbs_ext().path_methods;
        for p in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(paths.cast()) {
            let mut nr = expr::F2AsNodeInfo {
                node: p.cast(),
                ..Default::default()
            };
            let _ = sift_f2as_node_info(&mut nr, &mut eb);
            if nr.kind == 11 && nr.arguments == target {
                return true;
            }
        }
        false
    }
}
