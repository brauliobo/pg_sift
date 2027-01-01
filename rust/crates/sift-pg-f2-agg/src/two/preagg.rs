use crate::common::{
    RecoveryInProgress, sift_agg_key_generic, sift_agg_par_end, two_preagg_batch_flush, two_preagg_try_granule,
};
use crate::common::{call_eb, closed};
use crate::consts::{
    SAGG_J_RANGE_SMALL, SIFT_GVIS_SETTLED, SIFT_MUNIT_MONTH, SIFT_PART_ID_ANY, SIFT_PREAGG_PART,
    SIFT_PREAGG_UNIT_SINGLE_GRAN, SIFT_PREAGG_UNIT_WHOLE_PART, STWO_KEY_CONST, STWO_KEY_DERIVE, STWO_KEY_DIM,
    STWO_KEY_ELEM, STWO_KEY_JEXPR, STWO_KEY_NONE, STWO_KEY_RDIM_PAY, STWO_KEY_SPINE,
};
use crate::leaf::pg_req::{
    expr, f2_cur_mcxt, f2_mcxt_create, f2_palloc_aligned, f2_palloc_in, f2_rel_close, f2_rel_fields, f2_rel_open, scan,
    sift_f2as_filter_action, sift_f2as_index_info, sift_f2as_rel_info, sift_f2as_snapshot, sift_f2as_sort_put,
};
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::scan::batch::bridge::CF2AggPart;
use crate::scan::fill::CAggScan;
use crate::scan::layout::{OrderedScan, ScanState};
use crate::two::core::abi::{
    CSiftDerivedListBindCtx, CSiftPreaggStored, CSiftTwoCellsPlan, CSiftTwoExtPlan, CTwoPreaggCtx, CTwoUnRun,
};
use crate::two::core::spine::{spine_init, two_preagg_find_month_leaf, two_preagg_joins_ok};
use crate::two::fill::derived::{close_stored, open_stored, sort_stored};
use crate::two::fold::par_batch::two_preagg_batch_init;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_I64};
use sift_abi::pg::DATEOID;
use sift_abi::{HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::spec::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::unnest_leaf_ffi::sift_agg_month_unit_stride;
use sift_pg_agg_exec::gather::sift_gather_width;
use sift_pg_agg_exec::{CSiftVec, CSiftVecParts};
use sift_pg_agg_plan::plan::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{
    mcxt::{host_mcxt_delete, host_mcxt_reset},
    try_call::pg_try_call,
};
use sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaGranMap;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;

use sift_pg_f2_storage::storage::cube::scope::sift_scope_router_wants_part;
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_preagg_read_stats: [u64; 32];
}
/* ---- Preagg cover parts, elem_distinct, two_preagg_ctx ---- */
pub unsafe fn sift_r3_pg_preagg_cover_parts(
    heap: Option<&HostRel>,
    base: *mut u8,
    snap: Option<&sift_abi::HostSnap>,
    router: *const c_void,
    stored: *mut c_void,
    skip_out: *mut *const u64,
    nskip_out: *mut c_int,
    fold_fn: *const c_void,
    arg: *mut c_void,
) -> Result<*const c_void, SiftError> {
    let snapshot = snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr);
    unsafe {
        *skip_out = ptr::null();
        *nskip_out = 0;

        if stored.is_null() {
            return Ok(ptr::null());
        }
        let heap = heap.ok_or_else(|| SiftError::invariant("missing preaggregate heap"))?;
        let mut snr = expr::F2AsSnapshot { snapshot: snapshot.cast(), ..Default::default() };
        pg_try(|eb| sift_f2as_snapshot(&mut snr, eb))?;
        if snr.serializable || !snr.mvcc {
            return Ok(ptr::null());
        }
        let has_part_stored = sift_pg_base::pg::ast::list_iter_ptr::<CSiftPreaggStored>(stored.cast()).any(|s| {
            let st_s = &*s;
            !st_s.rejected && (st_s.granularity as c_int) == SIFT_PREAGG_PART as i32
        });
        if !has_part_stored {
            return Ok(ptr::null());
        }
        let mut pending = false;
        pg_try(|eb| scan::sift_pg_f2scan_stage_has_pending(base.cast(), &mut pending, eb))?;
        if !{ RecoveryInProgress() } && pending {
            pg_try(|eb| scan::sift_pg_f2scan_stage_flush(base.cast(), eb))?;
        }
        pg_try(|eb| scan::sift_pg_f2scan_stage_has_pending(base.cast(), &mut pending, eb))?;
        if pending {
            return Ok(ptr::null());
        }
        let cur_cx = f2_cur_mcxt();
        let mut pgr_ptr3 = core::ptr::null_mut();
        pg_try(|eb| scan::sift_pg_f2scan_plan_cache_get(base.cast(), cur_cx.cast(), &raw mut pgr_ptr3, eb))?;
        let mut plan = pgr_ptr3;
        let store = if heap.as_ptr() == base.cast() {
            let opened = sift_pg_f2_storage::storage::store::store_open_impl(sift_pg_base::pg::held(
                base.cast::<sift_abi::HostRel>(),
            ))?;
            let store = opened.as_ref().ok_or_else(|| SiftError::invariant("missing preaggregate table store"))?;
            let mut svr_ptr3 = core::ptr::null_mut();
            pg_try(|eb| {
                scan::sift_pg_f2scan_f2_slab_view(
                    base.cast(),
                    opened.cast(),
                    cur_cx.cast(),
                    &raw mut svr_ptr3,
                    plan.cast(),
                    true,
                    eb,
                )
            })?;
            plan = svr_ptr3;
            Some(store)
        } else {
            None
        };
        let vp = pg_try_call(|| {
            crate::preagg::core::source::sift_agg_preagg_visible_parts(
                heap,
                &*base.cast(),
                snapshot,
                (&raw mut plan).cast(),
                0,
            )
        })?;
        let nclean: c_int = vp.nclean;
        if nclean <= 0 || plan.is_null() {
            return Ok(ptr::null());
        }
        let schema: *mut u8 = if let Some(store) = store {
            store.schema.cast()
        } else {
            let mut cr_ptr1: *mut u8 = core::ptr::null_mut();
            pg_try(|eb| {
                scan::sift_pg_f2scan_col_rel_private(
                    base.cast(),
                    (&raw mut cr_ptr1).cast(),
                    Default::default(),
                    false,
                    eb,
                )
            })?;
            let cr_ref = &*cr_ptr1.cast::<crate::scan::batch::bridge::CSiftColRelPrefix>();
            crate::common::host_arg(cr_ref.schema)
        };
        let skipped = call_eb(|eb| f2_palloc_in(ptr::null_mut(), nclean as usize * 8, false, eb))?.cast::<u64>();

        let scratch = call_eb(|eb| f2_mcxt_create(0, cur_cx, c"sift preagg whole part", eb))?;

        let covered = (|| -> Result<_, SiftError> {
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
                    pg_try(|eb| {
                        scan::sift_pg_f2scan_preagg_record_unit(
                            s.cast(),
                            crate::common::host_arg(desc),
                            &raw mut ur_index1,
                            eb,
                        )
                    })?;
                    if ur_index1 == SIFT_PREAGG_UNIT_WHOLE_PART || ur_index1 == SIFT_PREAGG_UNIT_SINGLE_GRAN {
                        has_rec = true;
                        break;
                    }
                }
                if !has_rec {
                    continue;
                }

                host_mcxt_reset(scratch)?;
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch);
                let mut por_ptr3 = core::ptr::null_mut();
                pg_try(|eb| {
                    scan::sift_pg_f2scan_f2_view_part_open(
                        base.cast(),
                        crate::common::host_arg(desc),
                        store.map_or(core::ptr::null_mut(), |h| core::ptr::from_ref(h).cast_mut()).cast(),
                        &raw mut por_ptr3,
                        true,
                        SIFT_PART_ID_ANY,
                        eb,
                    )
                })?;
                drop(_old_mcxt);
                let mut cd_filter: CSiftColDeltaGranMap = sift_pg_base::zero::FromZeros::new_zeroed();
                cd_filter.attnum_bloom = part_cd;
                let mut offer: CSiftF2GranOffer = sift_pg_base::zero::FromZeros::new_zeroed();
                offer.rel = base.cast();
                offer.part = por_ptr3.cast();
                offer.desc = desc.cast();
                offer.schema = schema.cast();
                offer.snap = snapshot;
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
                pg_try(|eb| sift_f2as_filter_action(&mut fr, eb))?;
                if fr.accepted {
                    if let Some(slot) = skipped_sl.get_mut(nskip as usize) {
                        *slot = part_gen;
                    }
                    nskip += 1;
                }
            }

            Ok(nskip)
        })();
        let nskip = closed(covered, host_mcxt_delete(scratch))?;
        if nskip <= 0 {
            return Ok(ptr::null());
        }
        {
            *skip_out = skipped;
            *nskip_out = nskip;
        }
        Ok(plan.cast())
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
    unsafe {
        crate::preagg::core::host::run_pg_res(ptr::null(), || {
            sift_r3_pg_preagg_cover_parts(
                heap.as_ref(),
                base.cast(),
                snap.as_ref(),
                router.cast(),
                stored.cast(),
                skip_out,
                nskip_out,
                fold_fn,
                arg,
            )
        })
    }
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
            let mut rr = expr::F2AsRelInfo { relation: (rel).cast(), ..Default::default() };
            if sift_f2as_rel_info(&mut rr, eb) != SiftStatus::Ok {
                return sift_abi::SiftStatus::from_u32(eb.status);
            }
            let idxlist = rr.indexes;
            for ix in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(idxlist.cast()) {
                let mut ir = expr::F2AsIndexInfo { index: (ix).cast(), ..Default::default() };
                if sift_f2as_index_info(&mut ir, eb) != SiftStatus::Ok {
                    return sift_abi::SiftStatus::from_u32(eb.status);
                }
                if ir.access_method != am {
                    continue;
                }
                let idx = f2_rel_open(1, ir.oid, 1, eb);
                if idx.is_null() {
                    return sift_abi::SiftStatus::from_u32(eb.status);
                }
                let (_, rfr) = f2_rel_fields(idx, false, eb);
                let opt = rfr.options;
                let mut has_dist = false;
                if let Some(opt_r) = opt.cast::<sift_pg_f2_scope::preagg::pdl::abi::CPdlPreaggIndexOptions>().as_ref() {
                    let u_off: i32 = opt_r.unnest;
                    let m_off: i32 = opt_r.measures;
                    if u_off > 0 && m_off > 0 {
                        let u_str = sift_pg_base::cstr::cstr_lossy(opt.cast::<c_char>().add(u_off as usize));
                        let m_str = sift_pg_base::cstr::cstr_lossy(opt.cast::<c_char>().add(m_off as usize));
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
            sift_abi::SiftStatus::from_u32(eb.status)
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
    plan: *const sift_pg_sys::pg::Plan,
    ext: *const c_void,
    inner_spec: *const c_void,
    inner_group: *mut c_void,
    heap: &HostRel,
    index: Option<&HostRel>,
    keys: *mut c_void,
    nkeys: c_int,
    snap: Option<&sift_abi::HostSnap>,
    router: *const c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut c_void,
    shared_stored: *mut c_void,
    shared: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let init_vec = |v: &mut CSiftVec, data: *mut u8, valid: *mut u64, ty: u32, all_valid: bool| {
            let vec =
                CSiftVec::from_parts(CSiftVecParts { data, valid, all_valid, dense: true, r#type: ty, ..v.parts() });
            vec.map(|next| *v = next)
        };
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
            || !sift_pg_agg_exec::compat::execution_kernels::group_cells::sift_agg_group_takes_cells(outer_group.cast())
        {
            return Ok(false);
        }
        let outer_keys_sl = &*outer.keys;
        let month_kidx: c_int = cells.month_key_idx;
        for (i, k) in outer_keys_sl.iter().enumerate() {
            let ke: c_int = cells.key_ecol[i];
            if ke < 0 && (i as c_int) != month_kidx && sift_agg_key_generic(outer, k) {
                let kind: u8 = extended.map_or(STWO_KEY_NONE, |e| e.keys[i].kind);
                if !matches!(kind, STWO_KEY_JEXPR | STWO_KEY_DERIVE | STWO_KEY_DIM | STWO_KEY_SPINE | STWO_KEY_CONST) {
                    return Ok(false);
                }
            }
        }
        pg_try(|eb| {
            scan::sift_pg_f2scan_f2_unnest_open(
                u.cast(),
                crate::common::host_arg(inner_spec),
                inner_group.cast(),
                heap.as_ptr().cast(),
                index.map_or(ptr::null_mut(), HostRel::as_ptr),
                keys.cast(),
                snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr).cast(),
                stats.cast(),
                star.cast(),
                nkeys,
                eb,
            )
        })?;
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
            pg_try(|eb| scan::sift_pg_f2scan_f2_unnest_close(u.cast(), eb))?;
            return Ok(false);
        }
        let ml = two_preagg_find_month_leaf(u.cast::<CTwoUnRun>().as_ref(), ext.cast());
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
                let in_keys_sl = &*inner.keys;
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
        if !spine_init(&mut *state)? {
            let close = crate::two::core::spine::sift_rs_two_preagg_spine_close(state);
            (*run).star = ptr::null_mut();
            closed(close, pg_try(|eb| scan::sift_pg_f2scan_f2_unnest_close(u.cast(), eb)))?;
            return Ok(false);
        }
        let npred: c_int = (&*run).ps.npred;
        if npred > 0 {
            let ps = pg_try_call(|| {
                crate::source::pred::set::sift_f2_pred_sets_new(sift_pg_base::pg::mcxt_current(), npred)
            })?;
            (&mut *state).psets = ps.cast();
        }
        let cur_cx = f2_cur_mcxt();
        let (upipe, rdim) = {
            let run_r = &*run;
            let state_m = &mut *state;
            for c in 0..run_r.nel.max(0) as usize {
                let etype = run_r.st[0].etype[c];
                let data =
                    call_eb(|eb| f2_palloc_aligned(cur_cx, SIFT_VEC_LEN * 16 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0, eb))?;
                let valid = call_eb(|eb| f2_palloc_in(ptr::null_mut(), (SIFT_VEC_WORDS + 1) * 8, true, eb))?;

                init_vec(&mut state_m.ev[c], data.cast(), valid.cast(), etype, false)?;
            }
            (&*run_r.pipe, state_m.range_dim)
        };
        for (i, k) in outer_keys_sl.iter().enumerate() {
            let c: c_int = cells.key_ecol[i];
            let kind: u8 = extended.map_or(STWO_KEY_NONE, |e| e.keys[i].kind);
            let ktypid: u32 = k.typid;
            (&mut *state).rpay[i] = -1;
            if (i as c_int) == month_kidx
                || (extended.is_some() && kind != STWO_KEY_NONE && kind != STWO_KEY_ELEM && kind != STWO_KEY_RDIM_PAY)
            {
                crate::two::core::spine::sift_rs_two_preagg_alloc_key_vec(ctx.cast(), i as c_int, ktypid)?;
            } else if c < 0 {
                let pay = -1 - c;
                let dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim = upipe.dim[rdim as usize];
                let vt = StarDimView::new(&*dim).pay_vec_type(pay as usize);
                let rval = call_eb(|eb| f2_palloc_in(ptr::null_mut(), SIFT_VEC_WORDS * 8, true, eb))?;
                let w = sift_gather_width(vt);
                let data =
                    call_eb(|eb| f2_palloc_aligned(cur_cx, SIFT_VEC_LEN * w + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0, eb))?;

                let state_m = &mut *state;
                state_m.rpay[i] = pay;
                state_m.rvalid[i] = rval.cast();
                let rv = &mut state_m.rvec[i];
                init_vec(rv, data.cast(), rval.cast(), vt, false)?;
                state_m.keyvec[i] = rv;
            } else {
                let ev_is_i64 = (&*state).ev[c as usize].ty() == SVEC_I64;
                if agg_class_i32(ktypid) && ev_is_i64 {
                    crate::two::core::spine::sift_rs_two_preagg_alloc_key_vec(ctx.cast(), i as c_int, ktypid)?;
                } else {
                    let state_m = &mut *state;
                    state_m.keyvec[i] = &raw mut state_m.ev[c as usize];
                }
            }
        }
        crate::two::core::spine_emit::sift_rs_two_preagg_const_keys(ctx.cast())?;

        let dv_data = call_eb(|eb| f2_palloc_aligned(cur_cx, SIFT_VEC_LEN * 16 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0, eb))?;
        let nvec = outer.vectors().max(1);
        let naggs = outer.calls.count();
        let argvec = call_eb(|eb| f2_palloc_in(ptr::null_mut(), nvec * 8, true, eb))?;
        let acc = call_eb(|eb| f2_palloc_in(ptr::null_mut(), SIFT_VEC_LEN * naggs.max(1) as usize * 32, false, eb))?;
        let pcx = call_eb(|eb| f2_mcxt_create(0, cur_cx, c"sift agg two preagg part", eb))?;
        let part_cx = call_eb(|eb| f2_mcxt_create(0, cur_cx, c"sift agg two preagg base", eb))?;
        let payload_cx = call_eb(|eb| f2_mcxt_create(0, cur_cx, c"sift agg two preagg payload", eb))?;
        let gcx = call_eb(|eb| f2_mcxt_create(0, cur_cx, c"sift agg two preagg batch", eb))?;
        let gscx = call_eb(|eb| f2_mcxt_create(0, gcx, c"sift agg two preagg granule", eb))?;
        let list_bind = call_eb(|eb| f2_palloc_aligned(cur_cx, 72, 64, 2, eb))?; // MCXT_ALLOC_ZERO == 2? use zeroed manually!

        let vmem = {
            let state_m = &mut *state;
            init_vec(&mut state_m.dv, dv_data.cast(), ptr::null_mut(), 0, true)?;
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
        pg_try(|eb| scan::sift_pg_f2scan_mem_init(vmem.cast(), eb))?;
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
                let rfr = crate::common::relation_fields(&*sidx.cast())?;
                let vetoed = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(veto.cast()).any(|ent| {
                    let oid_node =
                        sift_pg_base::pg::ast::list_iter_ptr::<c_void>(ent.cast()).next().unwrap_or(ptr::null_mut());
                    let e_oid: i32 = sift_pg_sys::pg_int_value(oid_node.cast()); // Integer.ival
                    e_oid as u32 == rfr.oid
                });
                if vetoed {
                    continue;
                }
                let next_list = pg_try_call(|| sift_pg_base::pg::server::lappend(out_list.cast(), s.cast()))?;
                out_list = next_list.cast();
                let (is_pg, att) = {
                    let sr = &*s.cast::<CSiftPreaggStored>();
                    (sift_f2_agg::preagg::is_per_granule(sr.granularity, sr.has_lookup), sr.attached)
                };
                sgran |= is_pg;
                if att {
                    #[cfg(feature = "testing")]
                    {
                        sift_preagg_read_stats[10] += 1; // stored_reuses at offset 80 = idx 10
                    }
                } else if !noted {
                    pg_try_call(|| {
                        crate::preagg::core::source_ledger::sift_preagg_stored_note_open(&mut *s.cast());
                    })?;
                    noted = true;
                }
                (&mut *s.cast::<CSiftPreaggStored>()).attached = true;
            }
            {
                let state_m = &mut *state;
                state_m.stored = out_list.cast();
                state_m.stored_granules = sgran;
            }
            (&mut *state).stored_shared = true;
        }
        let stored = &mut *state;
        if stored.stored_shared {
            sort_stored(stored)?;
        } else {
            open_stored(stored)?;
        }
        two_preagg_batch_init(ctx.cast());
        let run_m = &mut *run;
        run_m.ps.gran_sink = Some(two_preagg_try_granule);
        run_m.ps.gran_flush = Some(two_preagg_batch_flush);
        run_m.ps.gran_arg = ctx;
        Ok(true)
    }
}
pub unsafe fn sift_r3_pg_two_preagg_ctx_finish(state: &mut CTwoPreaggCtx) -> Result<(), SiftError> {
    unsafe {
        crate::two::core::jexpr_memo::two_preagg_jexpr_memo_clear(state);
        let mut result = close_stored(state);
        result = closed(result, pg_try(|eb| scan::sift_pg_f2scan_mem_end((&raw mut state.validation_mem).cast(), eb)));
        for cx in [state.payload_cx, state.part_cx, state.pcx, state.gcx] {
            result = closed(result, host_mcxt_delete(cx));
        }
        result = closed(result, crate::two::core::spine::sift_rs_two_preagg_spine_close(state));
        (*state.u).star = ptr::null_mut();
        closed(result, pg_try(|eb| scan::sift_pg_f2scan_f2_unnest_close(state.u.cast(), eb)))
    }
}
/* ---- C -> Rust callback handlers routed from sift_r3_rs_cb_dispatch ---- */
pub(crate) unsafe fn f2as_ord_release_rs(arg: &mut OrderedScan) {
    unsafe {
        let os = &mut *arg;
        os.mat_valid = false;
        for cur in opt_slice_mut(os.cur, os.ncur.max(0) as usize) {
            let pin = cur.pin;
            if !pin.is_null() {
                crate::leaf::index_access::sift_f2as_pg_pin_slot_detach((&raw mut cur.pin_slot).cast(), pin.cast());
            }
        }
        os.ncur = 0;
    }
}
pub(crate) unsafe fn f2as_pin_slot_release_rs(arg: &mut CF2AggPart) {
    unsafe {
        let part = &mut *arg;
        let pin = part.pin;
        if !pin.is_null() {
            crate::leaf::index_access::sift_f2as_pg_pin_slot_detach((&raw mut part.pin_slot).cast(), pin.cast());
        }
    }
}
pub(crate) unsafe fn f2as_table_par_done_rs(arg: &mut CAggScan<'_>) {
    unsafe {
        let scan = &mut *arg;
        sift_agg_par_end(scan.par.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast());
        scan.par = None;
    }
}
pub(crate) unsafe fn f2as_sort_put_key_rs(scan_state: &ScanState, key: u64) {
    unsafe {
        let (put, sort) = (scan_state.put.get(), scan_state.sort.get());
        pg_global::result(|| {
            let slot = &*put.cast::<sift_abi::HostSlot>();
            slot.store_values(&[(0, key as usize)])?;
            let mut tr = expr::F2AsSortPut { sort: sort.cast(), slot: put.cast() };
            pg_try(|eb| sift_f2as_sort_put(&mut tr, eb))?;
            Ok(slot.clear()?)
        });
    }
}
