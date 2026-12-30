use crate::common::{
    MemoryContextReset, RecoveryInProgress, sift_agg_key_generic, sift_agg_par_end,
    two_preagg_batch_flush, two_preagg_close_stored,
    two_preagg_open_stored, two_preagg_try_granule,
};
use crate::consts::{
    SAGG_J_RANGE_SMALL, SIFT_GVIS_SETTLED, SIFT_MUNIT_MONTH, SIFT_PART_ID_ANY, SIFT_PREAGG_PART,
    SIFT_PREAGG_UNIT_SINGLE_GRAN, SIFT_PREAGG_UNIT_WHOLE_PART, STWO_KEY_CONST, STWO_KEY_DERIVE,
    STWO_KEY_DIM, STWO_KEY_ELEM, STWO_KEY_JEXPR, STWO_KEY_NONE, STWO_KEY_RDIM_PAY, STWO_KEY_SPINE,
};
use crate::leaf::pg_context::sift_f2as_pg_mcxt_delete;
use crate::leaf::pg_req::{
    expr, f2_cur_mcxt, f2_mcxt_create, f2_palloc_aligned, f2_palloc_in, f2_rel_close,
    f2_rel_fields, f2_rel_open, scan, sift_f2as_filter_action, sift_f2as_index_info,
    sift_f2as_rel_info, sift_f2as_slot_action, sift_f2as_snapshot, sift_f2as_sort_put,
};
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::elem_month::plan::sift_agg_preagg_star_vec_type;
use crate::scan::batch::bridge::CF2AggPart;
use crate::scan::fill::CAggScan;
use crate::scan::layout::{OrderedScan, ScanState};
use crate::two::core::abi::{
    CSiftDerivedListBindCtx, CSiftPreaggStored, CSiftTwoCellsPlan, CSiftTwoExtPlan, CTwoPreaggCtx,
    CTwoUnRun,
};
use crate::two::core::spine::{two_preagg_find_month_leaf, two_preagg_joins_ok};
use crate::two::fold::par_batch::two_preagg_batch_init;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_I64};
use sift_abi::pg::DATEOID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::abi::spec::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::unnest_leaf_ffi::sift_agg_month_unit_stride;
use sift_pg_agg_exec::gather::sift_gather_width;
use sift_pg_agg_plan::plan::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaGranMap;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;

use sift_pg_f2_storage::storage::cube::scope::sift_scope_router_wants_part;
unsafe extern "C" {
    fn two_preagg_spine_init(ctx: *mut sift_abi::handles::TwoPreaggCtx) -> bool;
    #[cfg(feature = "testing")]
    static mut sift_preagg_read_stats: [u64; 32];
}
/* ---- Preagg cover parts, elem_distinct, two_preagg_ctx ---- */
pub unsafe fn sift_r3_pg_preagg_cover_parts(
    heap: *mut HostRel,
    base: *mut u8,
    snap: *mut sift_abi::HostSnap,
    router: *const c_void,
    stored: *mut c_void,
    skip_out: *mut *const u64,
    nskip_out: *mut c_int,
    fold_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> *const c_void {
    unsafe {
        *skip_out = ptr::null();
        *nskip_out = 0;

        if stored.is_null() {
            return ptr::null();
        }
        let mut snr = expr::F2AsSnapshot {
            snapshot: (snap).cast(),
            ..Default::default()
        };
        if sift_f2as_snapshot(&mut snr, err) != SiftStatus::Ok || snr.serializable || !snr.mvcc {
            return ptr::null();
        }
        let has_part_stored =
            sift_pg_base::pg::ast::list_iter_ptr::<CSiftPreaggStored>(stored.cast()).any(|s| {
                let st_s = &*s;
                !st_s.rejected && (st_s.granularity as c_int) == SIFT_PREAGG_PART as i32
            });
        if !has_part_stored {
            return ptr::null();
        }
        let mut pending = false;
        if scan::sift_pg_f2scan_stage_has_pending(base.cast(), &mut pending, err) != SiftStatus::Ok
        {
            return ptr::null();
        }
        if !{ RecoveryInProgress() } && pending {
            if scan::sift_pg_f2scan_stage_flush(base.cast(), err) != SiftStatus::Ok {
                return ptr::null();
            }
        }
        if scan::sift_pg_f2scan_stage_has_pending(base.cast(), &mut pending, err) != SiftStatus::Ok
            || pending
        {
            return ptr::null();
        }
        let cur_cx = f2_cur_mcxt();
        let mut pgr_ptr3 = core::ptr::null_mut();
        if scan::sift_pg_f2scan_plan_cache_get(base.cast(), cur_cx.cast(), &raw mut pgr_ptr3, err)
            != SiftStatus::Ok
        {
            return ptr::null();
        }
        let mut plan = pgr_ptr3;
        let mut store = ptr::null_mut();
        if heap == base.cast() {
            let mut sr_ptr1 = core::ptr::null_mut();
            if scan::sift_pg_f2scan_f2_store_open(base.cast(), &raw mut sr_ptr1, err)
                != SiftStatus::Ok
            {
                return ptr::null();
            }
            store = sr_ptr1;
            let mut svr_ptr3 = core::ptr::null_mut();
            if scan::sift_pg_f2scan_f2_slab_view(
                base.cast(),
                store.cast(),
                cur_cx.cast(),
                &raw mut svr_ptr3,
                plan.cast(),
                true,
                err,
            ) != SiftStatus::Ok
            {
                return ptr::null();
            }
            plan = svr_ptr3;
        }
        let (st, vp_out) = crate::leaf::pg_req::try_pg_err(err, || {
            crate::preagg::core::source::sift_agg_preagg_visible_parts(
                heap,
                base.cast(),
                snap,
                (&raw mut plan).cast(),
                0,
            )
        });
        let (SiftStatus::Ok, Some(vp)) = (st, vp_out) else {
            return ptr::null();
        };
        let nclean: c_int = vp.nclean;
        if nclean <= 0 || plan.is_null() {
            return ptr::null();
        }
        let schema: *mut u8 = if heap == base.cast() {
            let st_ref = &*store.cast::<sift_pg_table::types::CSiftF2Store>();
            st_ref.schema.cast()
        } else {
            let mut cr_ptr1: *mut u8 = core::ptr::null_mut();
            if scan::sift_pg_f2scan_col_rel_private(
                base.cast(),
                (&raw mut cr_ptr1).cast(),
                Default::default(),
                false,
                err,
            ) != SiftStatus::Ok
            {
                return ptr::null();
            }
            let cr_ref = &*cr_ptr1.cast::<crate::scan::batch::bridge::CSiftColRelPrefix>();
            crate::common::host_arg(cr_ref.schema)
        };
        let skipped = f2_palloc_in(ptr::null_mut(), nclean as usize * 8, false, err).cast::<u64>();
        if crate::common::err_failed(err) {
            return ptr::null();
        }
        let scratch = f2_mcxt_create(0, cur_cx, c"sift preagg whole part", err);
        if crate::common::err_failed(err) {
            return ptr::null();
        }
        let clean_sl = opt_slice(vp.clean, nclean as usize);
        let bloom_sl = opt_slice(vp.cd_bloom, nclean as usize);
        let skipped_sl = opt_slice_mut(skipped, nclean as usize);
        let mut nskip = 0;
        for (i, &desc) in clean_sl.iter().enumerate() {
            let part_gen = (&*desc.cast::<CSiftPartDesc>()).part_gen;
            if !router.is_null() && !{ sift_scope_router_wants_part(router.cast(), part_gen) } {
                continue;
            }
            let part_cd = bloom_sl.get(i).copied().unwrap_or(0);
            let mut has_rec = false;
            for st_ptr in sift_pg_base::pg::ast::list_iter_ptr::<CSiftPreaggStored>(stored.cast()) {
                let s = st_ptr.cast::<c_void>();
                let st_s = &*st_ptr;
                if st_s.rejected
                    || (st_s.granularity as c_int) != SIFT_PREAGG_PART as i32
                    || (part_cd & st_s.att_bloom) != 0
                {
                    continue;
                }
                let mut ur_index1: i32 = Default::default();
                if scan::sift_pg_f2scan_preagg_record_unit(
                    s.cast(),
                    crate::common::host_arg(desc),
                    &raw mut ur_index1,
                    err,
                ) != SiftStatus::Ok
                {
                    sift_f2as_pg_mcxt_delete(scratch.cast(), err);
                    return ptr::null();
                }
                if ur_index1 == SIFT_PREAGG_UNIT_WHOLE_PART
                    || ur_index1 == SIFT_PREAGG_UNIT_SINGLE_GRAN
                {
                    has_rec = true;
                    break;
                }
            }
            if !has_rec {
                continue;
            }

            MemoryContextReset(scratch);
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch);
            let mut por_ptr3 = core::ptr::null_mut();
            let st = scan::sift_pg_f2scan_f2_view_part_open(
                base.cast(),
                crate::common::host_arg(desc),
                (if heap == base.cast() {
                    store
                } else {
                    ptr::null_mut()
                })
                .cast(),
                &raw mut por_ptr3,
                true,
                SIFT_PART_ID_ANY,
                err,
            );
            drop(_old_mcxt);
            if st != SiftStatus::Ok {
                sift_f2as_pg_mcxt_delete(scratch, err);
                return ptr::null();
            }
            let mut cd_filter: CSiftColDeltaGranMap = sift_pg_base::zero::FromZeros::new_zeroed();
            cd_filter.attnum_bloom = part_cd;
            let mut offer: CSiftF2GranOffer = sift_pg_base::zero::FromZeros::new_zeroed();
            offer.rel = base.cast();
            offer.part = por_ptr3.cast();
            offer.desc = desc.cast();
            offer.schema = schema.cast();
            offer.snap = snap;
            if part_cd != 0 {
                offer.patch = (&raw const cd_filter).cast();
            }
            offer.vis = SIFT_GVIS_SETTLED;
            let op = &raw mut offer;
            let mut fr = expr::F2AsFilterAction {
                callback: crate::common::host_arg(fold_fn),
                context: (arg).cast(),
                filter: (op).cast(),
                ..Default::default()
            };
            if sift_f2as_filter_action(&mut fr, err) != SiftStatus::Ok {
                sift_f2as_pg_mcxt_delete(scratch, err);
                return ptr::null();
            }
            if fr.accepted {
                if let Some(slot) = skipped_sl.get_mut(nskip as usize) {
                    *slot = part_gen;
                }
                nskip += 1;
            }
        }

        sift_f2as_pg_mcxt_delete(scratch, err);
        if nskip <= 0 {
            return ptr::null();
        }
        {
            *skip_out = skipped;
            *nskip_out = nskip;
        }
        plan.cast()
    }
}
pub unsafe extern "C" fn sift_preagg_cover_parts(
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    router: *const sift_abi::handles::SiftScopeRouter,
    stored: *mut sift_abi::PgList,
    skip_out: *mut *const u64,
    nskip_out: *mut c_int,
    fold_fn: *const c_void,
    arg: *mut c_void,
) -> *const c_void {
    let mut r = ptr::null();
    unsafe {
        pg_global::call(|eb| {
            r = sift_r3_pg_preagg_cover_parts(
                heap,
                base.cast(),
                snap,
                router.cast(),
                stored.cast(),
                skip_out,
                nskip_out,
                fold_fn,
                arg,
                eb,
            );
            crate::common::err_status(eb)
        });
    }
    r
}
pub unsafe extern "C" fn sift_agg_preagg_has_elem_distinct(rel: *mut HostRel) -> bool {
    unsafe {
        let cat = &*(crate::host().sift_catalog)();
        let am = cat.preagg_am;
        if am == 0 {
            return false;
        }
        let mut found = false;

        pg_global::call(|eb| {
            let mut rr = expr::F2AsRelInfo {
                relation: (rel).cast(),
                ..Default::default()
            };
            if sift_f2as_rel_info(&mut rr, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let idxlist = rr.indexes;
            for ix in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(idxlist.cast()) {
                let mut ir = expr::F2AsIndexInfo {
                    index: (ix).cast(),
                    ..Default::default()
                };
                if sift_f2as_index_info(&mut ir, eb) != SiftStatus::Ok {
                    return crate::common::err_status(eb);
                }
                if ir.access_method != am {
                    continue;
                }
                let idx = f2_rel_open(1, ir.oid, 1, eb);
                if idx.is_null() {
                    return crate::common::err_status(eb);
                }
                let (_, rfr) = f2_rel_fields(idx, false, eb);
                let opt = rfr.options;
                let mut has_dist = false;
                if let Some(opt_r) = opt
                    .cast::<sift_pg_f2_scope::preagg::pdl::abi::CPdlPreaggIndexOptions>()
                    .as_ref()
                {
                    let u_off: i32 = opt_r.unnest;
                    let m_off: i32 = opt_r.measures;
                    if u_off > 0 && m_off > 0 {
                        let u_str = sift_pg_base::cstr::cstr_lossy(
                            opt.cast::<c_char>().add(u_off as usize),
                        );
                        let m_str = sift_pg_base::cstr::cstr_lossy(
                            opt.cast::<c_char>().add(m_off as usize),
                        );
                        if !u_str.eq_ignore_ascii_case("none")
                            && (m_str.contains("distinct") || m_str.contains("DISTINCT"))
                        {
                            has_dist = true;
                        }
                    }
                }
                let _ = f2_rel_close(1, idx, 1, eb);
                if has_dist {
                    found = true;
                    break;
                }
            }
            crate::common::err_status(eb)
        });

        found
    }
}
#[inline]
fn agg_class_i32(typid: u32) -> bool {
    matches!(typid, 21 | 23 | 1082) // INT2OID, INT4OID, DATEOID
}
pub unsafe fn sift_r3_pg_two_preagg_ctx_init(
    ctx: *mut c_void,
    u: *mut c_void,
    outer_spec: *const c_void,
    outer_group: *mut c_void,
    plan: *const sift_abi::handles::Plan,
    ext: *const c_void,
    inner_spec: *const c_void,
    inner_group: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    router: *const c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut c_void,
    shared_stored: *mut c_void,
    shared: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let state = ctx.cast::<CTwoPreaggCtx>();
        let run = u.cast::<CTwoUnRun>();
        let inner = &*inner_spec.cast::<CSiftAggSpec>();
        let outer = &*outer_spec.cast::<CSiftAggSpec>();
        let cells = &*plan.cast::<CSiftTwoCellsPlan>();
        let extended = ext.cast::<CSiftTwoExtPlan>().as_ref();
        opt_slice_mut(state.cast::<u8>(), size_of::<CTwoPreaggCtx>()).fill(0);
        let inner_ext = &*inner.ext;
        let elem_gleaf = inner_ext.elem.group_leaf;
        let elem_fn = inner_ext.elem.r#fn;
        if elem_gleaf < 0
            || !crate::preagg::elem::dicts::sift_agg_preagg_fn_ok(elem_fn)
            || !sift_pg_agg_exec::compat::execution_kernels::group_cells::sift_agg_group_takes_cells(
                outer_group.cast(),
            )
        {
            return false;
        }
        let outer_keys_sl = opt_slice(outer.key, outer.nkeys.max(0) as usize);
        let month_kidx: c_int = cells.month_key_idx;
        for (i, k) in outer_keys_sl.iter().enumerate() {
            let ke: c_int = cells.key_ecol[i];
            let kcol = core::ptr::from_ref(k).cast();
            if ke < 0 && (i as c_int) != month_kidx && sift_agg_key_generic(outer_spec, kcol) {
                let kind: u8 = extended.map_or(STWO_KEY_NONE, |e| e.keys[i].kind);
                if !matches!(
                    kind,
                    STWO_KEY_JEXPR
                        | STWO_KEY_DERIVE
                        | STWO_KEY_DIM
                        | STWO_KEY_SPINE
                        | STWO_KEY_CONST
                ) {
                    return false;
                }
            }
        }
        if scan::sift_pg_f2scan_f2_unnest_open(
            u.cast(),
            crate::common::host_arg(inner_spec),
            inner_group.cast(),
            heap.cast(),
            index.cast(),
            keys.cast(),
            snap.cast(),
            stats.cast(),
            star.cast(),
            nkeys,
            err,
        ) != SiftStatus::Ok
        {
            return false;
        }
        let (where_empty, where_preds) = {
            let run_r = &*run;
            (run_r.where_empty, run_r.where_preds)
        };
        let ext_where: *const c_void = inner_ext.r#where.cast();
        if where_empty
            || (!ext_where.is_null() && !where_preds)
            || !{ two_preagg_joins_ok(ctx.cast(), u.cast(), plan.cast(), ext.cast()) }
        {
            {
                let run_m = &mut *run;
                run_m.star = ptr::null_mut();
            }
            let _ = scan::sift_pg_f2scan_f2_unnest_close(u.cast(), err);
            return false;
        }
        let ml = two_preagg_find_month_leaf(u.cast(), ext.cast());
        {
            let state_m = &mut *state;
            let run_r = &*run;
            state_m.u = u.cast();
            state_m.outer_spec = outer_spec.cast();
            state_m.outer_group = outer_group;
            state_m.plan = plan.cast();
            state_m.ext = ext.cast();
            state_m.inner_spec = inner_spec.cast();
            state_m.shared = shared;
            state_m.range_dim = -1;
            state_m.range_leaf = -1;
            state_m.month_leaf = ml;
            let has_month = extended.is_some_and(|e| e.has_month);
            let mshifted = extended.is_some_and(|e| e.month_shifted);
            let munit: c_int = extended.map_or(0, |e| e.month_unit as c_int);
            if has_month && (mshifted || munit != SIFT_MUNIT_MONTH) {
                state_m.cal_stride = sift_agg_month_unit_stride(munit as u32);
                state_m.cal_typid = DATEOID;
                state_m.cal_date_source = true;
            } else {
                let in_keys_sl = opt_slice(inner.key, inner.nkeys.max(0) as usize);
                let nbins = inner.nbins.max(0) as usize;
                for (i, ik) in in_keys_sl.iter().enumerate() {
                    if let Some(bin) = inner.bin[..nbins].iter().find(|b| b.key == i as c_int) {
                        state_m.cal_stride = bin.stride_us;
                        state_m.cal_typid = ik.typid;
                        state_m.cal_date_source = bin.date_source;
                        break;
                    }
                }
            }
            let ux = &*run_r.x;
            let upipe = &*run_r.pipe;
            let ucols = opt_slice(run_r.cols, run_r.ncols.max(0) as usize);
            for (d, dim) in ux.dim[..ux.ndims.max(0) as usize].iter().enumerate() {
                if (dim.mode as c_int) == SAGG_J_RANGE_SMALL {
                    let fslot0: c_int = upipe.fslot[d][0]; // SIFT_STAR_MAX_KEYS=8 * 4=32
                    if let Some(uc) = ucols.get(fslot0 as usize) {
                        state_m.range_dim = d as c_int;
                        state_m.range_leaf = uc.leaf;
                    }
                    break;
                }
            }
        }
        if !two_preagg_spine_init(ctx.cast()) {
            let _ = crate::two::core::spine::sift_rs_two_preagg_spine_close(ctx.cast(), err);
            {
                let run_m = &mut *run;
                run_m.star = ptr::null_mut();
            }
            let _ = scan::sift_pg_f2scan_f2_unnest_close(u.cast(), err);
            return false;
        }
        let npred: c_int = (&*run).ps.npred;
        if npred > 0 {
            let (st, ps_out) = crate::leaf::pg_req::try_pg_err(err, || {
                crate::source::pred::set::sift_f2_pred_sets_new(
                    sift_pg_base::pg::mcxt_current(),
                    npred,
                )
            });
            let (SiftStatus::Ok, Some(ps)) = (st, ps_out) else {
                return false;
            };
            (&mut *state).psets = ps.cast();
        }
        let cur_cx = f2_cur_mcxt();
        let (upipe, rdim) = {
            let run_r = &*run;
            let state_m = &mut *state;
            for c in 0..run_r.nel.max(0) as usize {
                let etype = run_r.st[0].etype[c];
                let data = f2_palloc_aligned(
                    cur_cx,
                    SIFT_VEC_LEN * 16 + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    0,
                    err,
                );
                let valid = f2_palloc_in(ptr::null_mut(), (SIFT_VEC_WORDS + 1) * 8, true, err);
                if crate::common::err_failed(err) {
                    return false;
                }
                state_m.ev[c] = CSiftVec {
                    data: data.cast(),
                    valid: valid.cast(),
                    dense: true,
                    r#type: etype,
                    ..sift_pg_base::zero::FromZeros::new_zeroed()
                };
            }
            (&*run_r.pipe, state_m.range_dim)
        };
        for (i, k) in outer_keys_sl.iter().enumerate() {
            let c: c_int = cells.key_ecol[i];
            let kind: u8 = extended.map_or(STWO_KEY_NONE, |e| e.keys[i].kind);
            let ktypid: u32 = k.typid;
            (&mut *state).rpay[i] = -1;
            if (i as c_int) == month_kidx
                || (extended.is_some()
                    && kind != STWO_KEY_NONE
                    && kind != STWO_KEY_ELEM
                    && kind != STWO_KEY_RDIM_PAY)
            {
                let _ = crate::two::core::spine::sift_rs_two_preagg_alloc_key_vec(
                    ctx.cast(),
                    i as c_int,
                    ktypid,
                    err,
                );
                if crate::common::err_failed(err) {
                    return false;
                }
            } else if c < 0 {
                let pay = -1 - c;
                let dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim =
                    upipe.dim[rdim as usize];
                let vt = sift_agg_preagg_star_vec_type(dim, pay);
                let rval = f2_palloc_in(ptr::null_mut(), SIFT_VEC_WORDS * 8, true, err);
                let w = sift_gather_width(vt);
                let data = f2_palloc_aligned(
                    cur_cx,
                    SIFT_VEC_LEN * w + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    0,
                    err,
                );
                if crate::common::err_failed(err) {
                    return false;
                }
                let state_m = &mut *state;
                state_m.rpay[i] = pay;
                state_m.rvalid[i] = rval.cast();
                let rv = &mut state_m.rvec[i];
                rv.data = data.cast();
                rv.valid = rval.cast();
                rv.dense = true;
                rv.r#type = vt;
                state_m.keyvec[i] = rv;
            } else {
                let ev_is_i64 = (&*state).ev[c as usize].r#type == SVEC_I64;
                if agg_class_i32(ktypid) && ev_is_i64 {
                    let _ = crate::two::core::spine::sift_rs_two_preagg_alloc_key_vec(
                        ctx.cast(),
                        i as c_int,
                        ktypid,
                        err,
                    );
                    if crate::common::err_failed(err) {
                        return false;
                    }
                } else {
                    let state_m = &mut *state;
                    state_m.keyvec[i] = &raw mut state_m.ev[c as usize];
                }
            }
        }
        let _ = crate::two::core::spine_emit::sift_rs_two_preagg_const_keys(ctx.cast(), err);
        if crate::common::err_failed(err) {
            return false;
        }
        let dv_data = f2_palloc_aligned(
            cur_cx,
            SIFT_VEC_LEN * 16 + SIFT_VEC_PAD,
            SIFT_VEC_ALIGN,
            0,
            err,
        );
        let nvec = sift_pg_agg_exec::common::spec_nvec(outer).max(1) as usize;
        let naggs = outer.naggs;
        let argvec = f2_palloc_in(ptr::null_mut(), nvec * 8, true, err);
        let acc = f2_palloc_in(
            ptr::null_mut(),
            SIFT_VEC_LEN * naggs.max(1) as usize * 32,
            false,
            err,
        );
        let pcx = f2_mcxt_create(0, cur_cx, c"sift agg two preagg part", err);
        let part_cx = f2_mcxt_create(0, cur_cx, c"sift agg two preagg base", err);
        let payload_cx = f2_mcxt_create(0, cur_cx, c"sift agg two preagg payload", err);
        let gcx = f2_mcxt_create(0, cur_cx, c"sift agg two preagg batch", err);
        let gscx = f2_mcxt_create(0, gcx, c"sift agg two preagg granule", err);
        let list_bind = f2_palloc_aligned(cur_cx, 72, 64, 2, err); // MCXT_ALLOC_ZERO == 2? use zeroed manually!
        if crate::common::err_failed(err) {
            return false;
        }
        let vmem = {
            let state_m = &mut *state;
            state_m.dv.data = dv_data.cast();
            state_m.dv.all_valid = true;
            state_m.dv.dense = true;
            state_m.argvec = argvec.cast();
            state_m.acc = acc.cast();
            state_m.pcx = pcx;
            state_m.part_cx = part_cx;
            state_m.payload_cx = payload_cx;
            state_m.gcx = gcx;
            state_m.gran_scratch_cx = gscx;
            let run_m = &mut *run;
            run_m.ps.router = router;
            &raw mut state_m.validation_mem
        };
        if scan::sift_pg_f2scan_mem_init(vmem.cast(), err) != SiftStatus::Ok {
            return false;
        }
        let list = list_bind.cast::<CSiftDerivedListBindCtx>();
        opt_slice_mut(list.cast::<u8>(), size_of::<CSiftDerivedListBindCtx>()).fill(0);
        {
            let list_m = &mut *list;
            list_m.u = run;
            list_m.ext = ext.cast();
            list_m.cache_cx = gcx;
            list_m.validation_mem = vmem;
            (&mut *state).list_bind = list;
        }
        if !shared.is_null() || !shared_stored.is_null() {
            let mut noted = false;
            let veto = inner.derived_list_veto;
            let mut out_list: *mut c_void = ptr::null_mut();
            let mut sgran = false;
            for s in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(shared_stored.cast()) {
                let sidx: *mut c_void = (&*s.cast::<CSiftPreaggStored>()).index.cast();
                let (_, rfr) = f2_rel_fields(sidx.cast(), false, err);
                let vetoed =
                    sift_pg_base::pg::ast::list_iter_ptr::<c_void>(veto.cast()).any(|ent| {
                        let oid_node = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(ent.cast())
                            .next()
                            .unwrap_or(ptr::null_mut());
                        let e_oid: i32 = sift_pg_sys::pg_int_value(oid_node.cast()); // Integer.ival
                        e_oid as u32 == rfr.oid
                    });
                if vetoed {
                    continue;
                }
                let (st, out) = crate::leaf::pg_req::try_pg_err(err, || {
                    sift_pg_base::pg::server::lappend(out_list.cast(), s.cast())
                });
                let (SiftStatus::Ok, Some(next_list)) = (st, out) else {
                    return false;
                };
                out_list = next_list.cast();
                let (is_pg, att) = {
                    let sr = &*s.cast::<CSiftPreaggStored>();
                    (
                        sift_f2_agg::preagg::is_per_granule(sr.granularity, sr.has_lookup),
                        sr.attached,
                    )
                };
                sgran |= is_pg;
                if att {
                    #[cfg(feature = "testing")]
                    {
                        sift_preagg_read_stats[10] += 1; // stored_reuses at offset 80 = idx 10
                    }
                } else if !noted {
                    let _ = crate::leaf::pg_req::try_pg_err(err, || {
                        crate::preagg::core::source_ledger::sift_preagg_stored_note_open(s.cast());
                    });
                    noted = true;
                }
                (&mut *s.cast::<CSiftPreaggStored>()).attached = true;
            }
            {
                let state_m = &mut *state;
                state_m.stored = out_list.cast();
                state_m.stored_granules = sgran;
            }
            let _ = crate::guard::run_ffi(err, || {
                crate::leaf::ops::two_level_storage::sift_f2pg_two_sort_stored(ctx.cast())
            });
            (&mut *state).stored_shared = true;
        } else {
            two_preagg_open_stored(ctx.cast());
        }
        two_preagg_batch_init(ctx.cast());
        let run_m = &mut *run;
        run_m.ps.gran_sink = Some(two_preagg_try_granule);
        run_m.ps.gran_flush = Some(two_preagg_batch_flush);
        run_m.ps.gran_arg = ctx;
        true
    }
}
pub unsafe fn sift_r3_pg_two_preagg_ctx_finish(ctx: *mut c_void, err: *mut SiftErrBuf) {
    unsafe {
        let state = ctx.cast::<CTwoPreaggCtx>();
        crate::two::core::jexpr_memo::two_preagg_jexpr_memo_clear(state);
        two_preagg_close_stored(ctx.cast());
        let vmem = &raw mut (&mut *state).validation_mem;
        let _ = scan::sift_pg_f2scan_mem_end(vmem.cast(), err);
        let (cxs, run) = {
            let state_r = &*state;
            (
                [
                    state_r.payload_cx,
                    state_r.part_cx,
                    state_r.pcx,
                    state_r.gcx,
                ],
                state_r.u,
            )
        };
        for cx in cxs {
            sift_f2as_pg_mcxt_delete(cx, err);
        }
        let _ = crate::two::core::spine::sift_rs_two_preagg_spine_close(ctx.cast(), err);
        (&mut *run).star = ptr::null_mut();
        let _ = scan::sift_pg_f2scan_f2_unnest_close(run.cast(), err);
    }
}
/* ---- C -> Rust callback handlers routed from sift_r3_rs_cb_dispatch ---- */
pub(crate) unsafe fn f2as_ord_release_rs(arg: *mut c_void) {
    unsafe {
        let os = &mut *arg.cast::<OrderedScan>();
        os.mat_valid = false;
        for cur in opt_slice_mut(os.cur, os.ncur.max(0) as usize) {
            let pin = cur.pin;
            if !pin.is_null() {
                crate::leaf::index_access::sift_f2as_pg_pin_slot_detach(
                    (&raw mut cur.pin_slot).cast(),
                    pin.cast(),
                );
            }
        }
        os.ncur = 0;
    }
}
pub(crate) unsafe fn f2as_pin_slot_release_rs(arg: *mut c_void) {
    unsafe {
        let part = &mut *arg.cast::<CF2AggPart>();
        let pin = part.pin;
        if !pin.is_null() {
            crate::leaf::index_access::sift_f2as_pg_pin_slot_detach(
                (&raw mut part.pin_slot).cast(),
                pin.cast(),
            );
        }
    }
}
pub(crate) unsafe fn f2as_table_par_done_rs(arg: *mut c_void) {
    unsafe {
        let scan = &mut *arg.cast::<CAggScan>();
        sift_agg_par_end(scan.par.cast());
        scan.par = ptr::null_mut();
    }
}
pub(crate) unsafe fn f2as_sort_put_key_rs(s: *mut c_void, key: u64) {
    unsafe {
        let scan_state = &*s.cast::<ScanState>();
        let (put, sort) = (scan_state.put, scan_state.sort);
        pg_global::call(|eb| {
            let mut r = expr::F2AsSlotAction {
                action: 0,
                slot: put.cast(),
                ..Default::default()
            };
            if sift_f2as_slot_action(&mut r, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let (_, sr) = expr::read_slot_info(put.cast(), eb);
            let vals = sr.values.cast::<usize>();
            let nulls = sr.nulls.cast::<bool>();
            *vals = key as usize;
            *nulls = false;
            r.action = 1; // ExecStoreVirtualTuple
            if sift_f2as_slot_action(&mut r, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let mut tr = expr::F2AsSortPut {
                sort: sort.cast(),
                slot: put.cast(),
            };
            if sift_f2as_sort_put(&mut tr, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            r.action = 0; // ExecClearTuple
            sift_f2as_slot_action(&mut r, eb)
        });
    }
}
