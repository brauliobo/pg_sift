use crate::common::{
    MemoryContextReset, RecoveryInProgress, sift_agg_key_generic, sift_agg_par_end,
    sift_f2pg_two_sort_stored, two_preagg_batch_flush, two_preagg_close_stored,
    two_preagg_open_stored, two_preagg_try_granule,
};
use crate::consts::{
    SAGG_J_RANGE_SMALL, SIFT_GVIS_SETTLED, SIFT_MUNIT_MONTH, SIFT_PART_ID_ANY, SIFT_PREAGG_GRANULE,
    SIFT_PREAGG_PART, SIFT_PREAGG_UNIT_SINGLE_GRAN, SIFT_PREAGG_UNIT_WHOLE_PART, STWO_KEY_CONST,
    STWO_KEY_DERIVE, STWO_KEY_DIM, STWO_KEY_ELEM, STWO_KEY_JEXPR, STWO_KEY_NONE, STWO_KEY_RDIM_PAY,
    STWO_KEY_SPINE,
};
use crate::leaf::pg_context::{sift_f2as_pg_mcxt_delete, sift_r3_pg_list_len, sift_r3_pg_list_nth};
use crate::leaf::pg_req::{
    expr, f2_cur_mcxt, f2_mcxt_create, f2_mcxt_switch, f2_palloc_aligned, f2_palloc_in,
    f2_rel_close, f2_rel_fields, f2_rel_open, scan, sift_f2as_filter_action, sift_f2as_index_info,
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
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_I64};
use sift_abi::pg::DATEOID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::abi::spec::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::unnest_leaf_ffi::sift_agg_month_unit_stride;
use sift_pg_agg_exec::gather::sift_gather_width;
use sift_pg_agg_plan::plan::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_scope::shared::CSiftPreaggVisibleParts;
use sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaGranMap;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;

use sift_pg_f2_storage::storage::cube::scope::sift_scope_router_wants_part;
unsafe extern "C" {
    fn two_preagg_spine_init(ctx: *mut sift_abi::handles::TwoPreaggCtx) -> bool;
    fn two_preagg_spine_close(ctx: *mut sift_abi::handles::TwoPreaggCtx);
    fn two_preagg_scratch_vec(etype: c_int) -> CSiftVec;
    fn two_preagg_alloc_key_vec(ctx: *mut sift_abi::handles::TwoPreaggCtx, i: c_int, typid: u32);
    fn two_preagg_const_keys(ctx: *mut sift_abi::handles::TwoPreaggCtx);
    #[cfg(feature = "testing")]
    static mut sift_preagg_read_stats: [u64; 32];
}
/* ---- Preagg cover parts, elem_distinct, two_preagg_ctx ---- */
#[derive(Debug)]
pub struct SiftR3PgPreaggCoverPartsArgs {
    pub heap: *mut HostRel,
    pub base: *mut u8,
    pub snap: *mut sift_abi::HostSnap,
    pub router: *const c_void,
    pub stored: *mut c_void,
    pub skip_out: *mut *const u64,
    pub nskip_out: *mut c_int,
    pub fold_fn: *const c_void,
    pub arg: *mut c_void,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_pg_preagg_cover_parts(
    SiftR3PgPreaggCoverPartsArgs {
        heap,
        base,
        snap,
        router,
        stored,
        skip_out,
        nskip_out,
        fold_fn,
        arg,
        err,
    }: SiftR3PgPreaggCoverPartsArgs,
) -> *const c_void {
    unsafe {
        {
            *skip_out = ptr::null();
            *nskip_out = 0;
        }
        if stored.is_null() {
            return ptr::null();
        }
        let mut snr = expr::F2AsSnapshot {
            snapshot: (snap).cast(),
            ..Default::default()
        };
        if { sift_f2as_snapshot(&mut snr, err) } != SiftStatus::Ok || snr.serializable || !snr.mvcc
        {
            return ptr::null();
        }
        let nstored = { sift_r3_pg_list_len(stored.cast()) };
        let mut has_part_stored = false;
        for i in 0..nstored {
            let s = { sift_r3_pg_list_nth(stored.cast(), i) };
            let rej: bool = (*s.cast::<CSiftPreaggStored>()).rejected;
            let gran: c_int = (*s.cast::<CSiftPreaggStored>()).granularity as c_int;
            if !rej && gran == SIFT_PREAGG_PART as i32 {
                has_part_stored = true;
            }
        }
        if !has_part_stored {
            return ptr::null();
        }
        let mut pending = false;
        if { scan::sift_pg_f2scan_stage_has_pending(base.cast(), &mut pending, err) }
            != SiftStatus::Ok
        {
            return ptr::null();
        }
        if !{ RecoveryInProgress() } && pending {
            if { scan::sift_pg_f2scan_stage_flush(base.cast(), err) } != SiftStatus::Ok {
                return ptr::null();
            }
        }
        if { scan::sift_pg_f2scan_stage_has_pending(base.cast(), &mut pending, err) }
            != SiftStatus::Ok
            || pending
        {
            return ptr::null();
        }
        let cur_cx = { f2_cur_mcxt() };
        let mut pgr_ptr3 = core::ptr::null_mut();
        if {
            scan::sift_pg_f2scan_plan_cache_get(base.cast(), cur_cx.cast(), &raw mut pgr_ptr3, err)
        } != SiftStatus::Ok
        {
            return ptr::null();
        }
        let mut plan = pgr_ptr3;
        let mut store = ptr::null_mut();
        if heap == base.cast() {
            let mut sr_ptr1 = core::ptr::null_mut();
            if { scan::sift_pg_f2scan_f2_store_open(base.cast(), &raw mut sr_ptr1, err) }
                != SiftStatus::Ok
            {
                return ptr::null();
            }
            store = sr_ptr1;
            let mut svr_ptr3 = core::ptr::null_mut();
            if {
                scan::sift_pg_f2scan_f2_slab_view(
                    base.cast(),
                    store.cast(),
                    cur_cx.cast(),
                    &raw mut svr_ptr3,
                    plan.cast(),
                    true,
                    err,
                )
            } != SiftStatus::Ok
            {
                return ptr::null();
            }
            plan = svr_ptr3;
        }
        let mut vp: CSiftPreaggVisibleParts = core::mem::zeroed();
        let mut vpr_ptr4: *mut core::ffi::c_void = (&raw mut vp).cast();
        if {
            scan::sift_pg_f2scan_agg_preagg_visible_parts(
                heap.cast(),
                base.cast(),
                snap.cast(),
                (&raw mut plan).cast(),
                (&raw mut vpr_ptr4).cast(),
                err,
            )
        } != SiftStatus::Ok
        {
            return ptr::null();
        }
        let nclean: c_int = vp.nclean;
        if nclean <= 0 || plan.is_null() {
            return ptr::null();
        }
        let schema: *mut u8 = if heap == base.cast() {
            (*store.cast::<sift_pg_table::types::CSiftF2Store>())
                .schema
                .cast()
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
            (*cr_ptr1.cast::<crate::scan::batch::bridge::CSiftColRelPrefix>())
                .schema
                .cast_mut()
                .cast()
        };
        let skipped = f2_palloc_in(ptr::null_mut(), nclean as usize * 8, false, err).cast::<u64>();
        if crate::common::err_failed(err) {
            return ptr::null();
        }
        let scratch = f2_mcxt_create(0, cur_cx, c"sift preagg whole part", err);
        if crate::common::err_failed(err) {
            return ptr::null();
        }
        let clean_arr = vp.clean;
        let bloom_arr = vp.cd_bloom;
        let mut nskip = 0;
        for (i, &desc) in sift_pg_base::guard::opt_slice(clean_arr, nclean as usize)
            .iter()
            .enumerate()
        {
            let part_gen: u64 = (*desc.cast::<CSiftPartDesc>()).part_gen;
            if !router.is_null() && !{ sift_scope_router_wants_part(router.cast(), part_gen) } {
                continue;
            }
            let part_cd = { *bloom_arr.add(i) };
            let mut has_rec = false;
            for j in 0..nstored {
                let s = { sift_r3_pg_list_nth(stored.cast(), j) };
                let st_s = s.cast::<CSiftPreaggStored>();
                let rej: bool = (*st_s).rejected;
                let gran: c_int = (*st_s).granularity as c_int;
                let abloom: u64 = (*st_s).att_bloom;
                if rej || gran != SIFT_PREAGG_PART as i32 || (part_cd & abloom) != 0 {
                    continue;
                }
                let mut ur_index1: i32 = Default::default();
                if {
                    scan::sift_pg_f2scan_preagg_record_unit(
                        s.cast(),
                        (desc.cast_mut()).cast(),
                        &raw mut ur_index1,
                        err,
                    )
                } != SiftStatus::Ok
                {
                    {
                        sift_f2as_pg_mcxt_delete(scratch.cast(), err)
                    };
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
            {
                MemoryContextReset(scratch)
            };
            let old = { f2_mcxt_switch(scratch) };
            let mut por_ptr3 = core::ptr::null_mut();
            let st = {
                scan::sift_pg_f2scan_f2_view_part_open(
                    base.cast(),
                    (desc.cast_mut()).cast(),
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
                )
            };
            let _ = { f2_mcxt_switch(old) };
            if st != SiftStatus::Ok {
                {
                    sift_f2as_pg_mcxt_delete(scratch, err)
                };
                return ptr::null();
            }
            let mut cd_filter: CSiftColDeltaGranMap = core::mem::zeroed();
            cd_filter.attnum_bloom = part_cd;
            let mut offer: CSiftF2GranOffer = core::mem::zeroed();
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
                callback: (fold_fn.cast_mut()).cast(),
                context: (arg).cast(),
                filter: (op).cast(),
                ..Default::default()
            };
            if { sift_f2as_filter_action(&mut fr, err) } != SiftStatus::Ok {
                {
                    sift_f2as_pg_mcxt_delete(scratch, err)
                };
                return ptr::null();
            }
            if fr.accepted {
                {
                    *skipped.add(nskip as usize) = part_gen
                };
                nskip += 1;
            }
        }
        {
            sift_f2as_pg_mcxt_delete(scratch, err)
        };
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
            r = sift_r3_pg_preagg_cover_parts(SiftR3PgPreaggCoverPartsArgs {
                heap,
                base: base.cast(),
                snap,
                router: router.cast(),
                stored: stored.cast(),
                skip_out,
                nskip_out,
                fold_fn,
                arg,
                err: eb,
            });
            crate::common::err_status(eb)
        });
    }
    r
}
pub unsafe extern "C" fn sift_agg_preagg_has_elem_distinct(rel: *mut HostRel) -> bool {
    let am = unsafe { (*(crate::host().sift_catalog)()).preagg_am };
    if am == 0 {
        return false;
    }
    let mut found = false;
    unsafe {
        pg_global::call(|eb| {
            let mut rr = expr::F2AsRelInfo {
                relation: (rel).cast(),
                ..Default::default()
            };
            if sift_f2as_rel_info(&mut rr, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let idxlist = rr.indexes;
            let n = sift_r3_pg_list_len(idxlist.cast());
            for i in 0..n {
                let ix = sift_r3_pg_list_nth(idxlist.cast(), i);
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
                if !opt.is_null() {
                    let u_off: i32 =
                        (*opt.cast::<sift_pg_f2_scope::preagg::pdl::abi::CPdlPreaggIndexOptions>())
                            .unnest;
                    let m_off: i32 =
                        (*opt.cast::<sift_pg_f2_scope::preagg::pdl::abi::CPdlPreaggIndexOptions>())
                            .measures;
                    if u_off > 0 && m_off > 0 {
                        let u_str = CStr::from_ptr(opt.cast::<c_char>().add(u_off as usize))
                            .to_string_lossy();
                        let m_str = CStr::from_ptr(opt.cast::<c_char>().add(m_off as usize))
                            .to_string_lossy();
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
    }
    found
}
#[inline]
fn agg_class_i32(typid: u32) -> bool {
    matches!(typid, 21 | 23 | 1082) // INT2OID, INT4OID, DATEOID
}
#[derive(Debug)]
pub struct SiftR3PgTwoPreaggCtxInitArgs {
    pub ctx: *mut c_void,
    pub u: *mut c_void,
    pub outer_spec: *const c_void,
    pub outer_group: *mut c_void,
    pub plan: *const sift_abi::handles::Plan,
    pub ext: *const c_void,
    pub inner_spec: *const c_void,
    pub inner_group: *mut c_void,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub keys: *mut c_void,
    pub nkeys: c_int,
    pub snap: *mut sift_abi::HostSnap,
    pub router: *const c_void,
    pub stats: *mut sift_abi::handles::SiftAggScanStats,
    pub star: *mut c_void,
    pub shared_stored: *mut c_void,
    pub shared: *mut c_void,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_pg_two_preagg_ctx_init(
    SiftR3PgTwoPreaggCtxInitArgs {
        ctx,
        u,
        outer_spec,
        outer_group,
        plan,
        ext,
        inner_spec,
        inner_group,
        heap,
        index,
        keys,
        nkeys,
        snap,
        router,
        stats,
        star,
        shared_stored,
        shared,
        err,
    }: SiftR3PgTwoPreaggCtxInitArgs,
) -> bool {
    unsafe {
        let state = ctx.cast::<CTwoPreaggCtx>();
        let run = u.cast::<CTwoUnRun>();
        let inner = inner_spec.cast::<CSiftAggSpec>();
        let outer = outer_spec.cast::<CSiftAggSpec>();
        let cells = plan.cast::<CSiftTwoCellsPlan>();
        let extended = ext.cast::<CSiftTwoExtPlan>();
        ptr::write_bytes(state, 0, 1);
        let inner_ext = (*inner).ext;
        let elem_gleaf = (*inner_ext).elem.group_leaf;
        let elem_fn = (*inner_ext).elem.r#fn;
        if elem_gleaf < 0
            || !crate::preagg::elem::dicts::sift_agg_preagg_fn_ok(elem_fn)
            || !sift_pg_agg_exec::compat::execution_kernels::group_cells::sift_agg_group_takes_cells(
                outer_group.cast(),
            )
        {
            return false;
        }
        let outer_nkeys: c_int = (*outer).nkeys;
        let outer_keys = (*outer).key;
        let month_kidx: c_int = (*cells).month_key_idx;
        for i in 0..outer_nkeys.max(0) as usize {
            let ke: c_int = (*cells).key_ecol[i];
            let kcol = outer_keys.add(i).cast();
            if ke < 0 && (i as c_int) != month_kidx && sift_agg_key_generic(outer_spec, kcol) {
                let kind: u8 = if ext.is_null() {
                    STWO_KEY_NONE
                } else {
                    (*extended).keys[i].kind
                };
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
        if {
            scan::sift_pg_f2scan_f2_unnest_open(
                u.cast(),
                (inner_spec.cast_mut()).cast(),
                inner_group.cast(),
                heap.cast(),
                index.cast(),
                keys.cast(),
                snap.cast(),
                stats.cast(),
                star.cast(),
                nkeys,
                err,
            )
        } != SiftStatus::Ok
        {
            return false;
        }
        let where_empty: bool = (*run).where_empty;
        let where_preds: bool = (*run).where_preds;
        let ext_where: *const c_void = (*inner_ext).r#where.cast();
        if where_empty
            || (!ext_where.is_null() && !where_preds)
            || !{ two_preagg_joins_ok(ctx.cast(), u.cast(), plan.cast(), ext.cast()) }
        {
            (*run).star = ptr::null_mut();
            let _ = scan::sift_pg_f2scan_f2_unnest_close(u.cast(), err);
            return false;
        }
        {
            (*state).u = u.cast();
            (*state).outer_spec = outer_spec.cast();
            (*state).outer_group = outer_group;
            (*state).plan = plan.cast();
            (*state).ext = ext.cast();
            (*state).inner_spec = inner_spec.cast();
            (*state).shared = shared;
            (*state).range_dim = -1;
            (*state).range_leaf = -1;
            let ml = two_preagg_find_month_leaf(u.cast(), ext.cast());
            (*state).month_leaf = ml;
            let has_month = !ext.is_null() && (*extended).has_month;
            let mshifted = !ext.is_null() && (*extended).month_shifted;
            let munit: c_int = if ext.is_null() {
                0
            } else {
                (*extended).month_unit as c_int
            };
            if has_month && (mshifted || munit != SIFT_MUNIT_MONTH) {
                (*state).cal_stride = sift_agg_month_unit_stride(munit as u32);
                (*state).cal_typid = DATEOID;
                (*state).cal_date_source = true;
            } else {
                let in_nkeys: c_int = (*inner).nkeys;
                let in_keys = (*inner).key;
                let nbins: c_int = (*inner).nbins;
                for i in 0..in_nkeys.max(0) {
                    let mut found_b: Option<usize> = None;
                    for b in 0..nbins.max(0) as usize {
                        let bk: c_int = (*inner).bin[b].key;
                        if bk == i {
                            found_b = Some(b);
                            break;
                        }
                    }
                    if let Some(b) = found_b {
                        let stride: i64 = (*inner).bin[b].stride_us;
                        let dsrc: bool = (*inner).bin[b].date_source;
                        let tid: u32 = (*in_keys.add(i as usize)).typid;
                        (*state).cal_stride = stride;
                        (*state).cal_typid = tid;
                        (*state).cal_date_source = dsrc;
                        break;
                    }
                }
            }
            let ux = (*run).x;
            let ndims: c_int = (*ux).ndims;
            let upipe = (*run).pipe;
            let ucols = (*run).cols;
            for d in 0..ndims.max(0) as usize {
                let mode: c_int = (*ux).dim[d].mode as c_int;
                if mode == SAGG_J_RANGE_SMALL {
                    let fslot0: c_int = (*upipe).fslot[d][0]; // SIFT_STAR_MAX_KEYS=8 * 4=32
                    let leaf: c_int = (*ucols.add(fslot0 as usize)).leaf;
                    (*state).range_dim = d as c_int;
                    (*state).range_leaf = leaf;
                    break;
                }
            }
        }
        if !two_preagg_spine_init(ctx.cast()) {
            two_preagg_spine_close(ctx.cast());
            (*run).star = ptr::null_mut();
            let _ = scan::sift_pg_f2scan_f2_unnest_close(u.cast(), err);
            return false;
        }
        let npred: c_int = (*run).ps.npred;
        if npred > 0 {
            let mut psr_ptr1 = core::ptr::null_mut();
            if { scan::sift_pg_f2scan_f2_pred_sets_new(&raw mut psr_ptr1, npred, err) }
                != SiftStatus::Ok
            {
                return false;
            }
            (*state).psets = psr_ptr1.cast();
        }
        let nel: c_int = (*run).nel;
        for c in 0..nel.max(0) as usize {
            let etype: c_int = (*run).st[0].etype[c] as c_int;
            let sv = two_preagg_scratch_vec(etype);
            (*state).ev[c] = sv;
        }
        let cur_cx = f2_cur_mcxt();
        let upipe = (*run).pipe;
        let rdim: c_int = (*state).range_dim;
        for i in 0..outer_nkeys.max(0) as usize {
            let c: c_int = (*cells).key_ecol[i];
            let kind: u8 = if ext.is_null() {
                STWO_KEY_NONE
            } else {
                (*extended).keys[i].kind
            };
            let ktypid: u32 = (*outer_keys.add(i)).typid;
            (*state).rpay[i] = -1;
            if (i as c_int) == month_kidx
                || (!ext.is_null()
                    && kind != STWO_KEY_NONE
                    && kind != STWO_KEY_ELEM
                    && kind != STWO_KEY_RDIM_PAY)
            {
                {
                    two_preagg_alloc_key_vec(ctx.cast(), i as c_int, ktypid)
                };
            } else if c < 0 {
                let pay = -1 - c;
                let dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim =
                    (*upipe).dim[rdim as usize];
                let vt = sift_agg_preagg_star_vec_type(dim, pay);
                let rval = f2_palloc_in(ptr::null_mut(), SIFT_VEC_WORDS * 8, true, err);
                let w = sift_gather_width(vt);
                let data = {
                    f2_palloc_aligned(
                        cur_cx,
                        SIFT_VEC_LEN * w + SIFT_VEC_PAD,
                        SIFT_VEC_ALIGN,
                        0,
                        err,
                    )
                };
                if crate::common::err_failed(err) {
                    return false;
                }
                (*state).rpay[i] = pay;
                (*state).rvalid[i] = rval.cast();
                let rv = &raw mut (*state).rvec[i];
                (*rv).data = data.cast();
                (*rv).valid = rval.cast();
                (*rv).dense = true;
                (*rv).r#type = vt;
                (*state).keyvec[i] = rv;
            } else {
                let ev = &raw mut (*state).ev[c as usize];
                if agg_class_i32(ktypid) && (*ev).r#type == SVEC_I64 {
                    two_preagg_alloc_key_vec(ctx.cast(), i as c_int, ktypid);
                } else {
                    (*state).keyvec[i] = ev;
                }
            }
        }
        two_preagg_const_keys(ctx.cast());
        let dv_data = f2_palloc_aligned(
            cur_cx,
            SIFT_VEC_LEN * 16 + SIFT_VEC_PAD,
            SIFT_VEC_ALIGN,
            0,
            err,
        );
        let outer = &*outer;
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
        (*state).dv.data = dv_data.cast();
        (*state).dv.all_valid = true;
        (*state).dv.dense = true;
        (*state).argvec = argvec.cast();
        (*state).acc = acc.cast();
        (*state).pcx = pcx;
        (*state).part_cx = part_cx;
        (*state).payload_cx = payload_cx;
        (*state).gcx = gcx;
        (*state).gran_scratch_cx = gscx;
        (*run).ps.router = router;
        if scan::sift_pg_f2scan_mem_init((&raw mut (*state).validation_mem).cast(), err)
            != SiftStatus::Ok
        {
            return false;
        }
        let list = list_bind.cast::<CSiftDerivedListBindCtx>();
        ptr::write_bytes(list, 0, 1);
        (*list).u = run;
        (*list).ext = extended;
        (*list).cache_cx = gcx;
        (*list).validation_mem = &raw mut (*state).validation_mem;
        (*state).list_bind = list;
        if !shared.is_null() || !shared_stored.is_null() {
            let mut noted = false;
            let veto = (*inner).derived_list_veto;
            let ns = sift_r3_pg_list_len(shared_stored.cast());
            let mut out_list: *mut c_void = ptr::null_mut();
            let mut sgran = false;
            for i in 0..ns {
                let s = sift_r3_pg_list_nth(shared_stored.cast(), i);
                let sidx: *mut c_void = (*s.cast::<CSiftPreaggStored>()).index.cast();
                let (_, rfr) = f2_rel_fields(sidx.cast(), false, err);
                let mut vetoed = false;
                let nv = { sift_r3_pg_list_len(veto.cast()) };
                for vi in 0..nv {
                    let ent = sift_r3_pg_list_nth(veto.cast(), vi);
                    let oid_node = sift_r3_pg_list_nth(ent.cast(), 0);
                    let e_oid: i32 = sift_pg_sys::pg_int_value(oid_node.cast()); // Integer.ival
                    if e_oid as u32 == rfr.oid {
                        vetoed = true;
                        break;
                    }
                }
                if vetoed {
                    continue;
                }
                let mut ar_ptr0: *mut core::ffi::c_void = (out_list).cast();
                if {
                    scan::sift_pg_f2scan_memory_context_switch_to_1_0(
                        (&raw mut ar_ptr0).cast(),
                        s.cast(),
                        Default::default(),
                        err,
                    )
                } != SiftStatus::Ok
                {
                    return false;
                }
                out_list = ar_ptr0.cast();
                let gran: c_int = (*s.cast::<CSiftPreaggStored>()).granularity as c_int;
                sgran |= gran == SIFT_PREAGG_GRANULE as i32;
                let att: bool = (*s.cast::<CSiftPreaggStored>()).attached;
                if att {
                    #[cfg(feature = "testing")]
                    {
                        sift_preagg_read_stats[10] += 1; // stored_reuses at offset 80 = idx 10
                    }
                } else if !noted {
                    let _ = { scan::sift_pg_f2scan_preagg_stored_note_open(s.cast(), err) };
                    noted = true;
                }
                (*s.cast::<CSiftPreaggStored>()).attached = true;
            }
            (*state).stored = out_list.cast();
            (*state).stored_granules = sgran;
            sift_f2pg_two_sort_stored(ctx, err);
            (*state).stored_shared = true;
        } else {
            {
                two_preagg_open_stored(ctx.cast())
            };
        }
        two_preagg_batch_init(ctx.cast());
        (*run).ps.gran_sink = Some(two_preagg_try_granule);
        (*run).ps.gran_flush = Some(two_preagg_batch_flush);
        (*run).ps.gran_arg = ctx;
        true
    }
}
pub unsafe fn sift_r3_pg_two_preagg_ctx_finish(ctx: *mut c_void, err: *mut SiftErrBuf) {
    unsafe {
        let state = ctx.cast::<CTwoPreaggCtx>();
        two_preagg_close_stored(ctx.cast());
        let _ = scan::sift_pg_f2scan_mem_end((&raw mut (*state).validation_mem).cast(), err);
        {
            for cx in [
                (*state).payload_cx,
                (*state).part_cx,
                (*state).pcx,
                (*state).gcx,
            ] {
                sift_f2as_pg_mcxt_delete(cx, err);
            }
            two_preagg_spine_close(ctx.cast());
            let run = (*state).u;
            (*run).star = ptr::null_mut();
            let u = run;
            let _ = scan::sift_pg_f2scan_f2_unnest_close(u.cast(), err);
        }
    }
}
/* ---- C -> Rust callback handlers routed from sift_r3_rs_cb_dispatch ---- */
pub(crate) unsafe fn f2as_ord_release_rs(arg: *mut c_void) {
    unsafe {
        let os = arg.cast::<OrderedScan>();
        (*os).mat_valid = false;
        for i in 0..(*os).ncur.max(0) as usize {
            let cur = (*os).cur.add(i);
            let pin = (*cur).pin;
            if !pin.is_null() {
                crate::leaf::index_access::sift_f2as_pg_pin_slot_detach(
                    (&raw mut (*cur).pin_slot).cast(),
                    pin.cast(),
                );
            }
        }
        (*os).ncur = 0;
    }
}
pub(crate) unsafe fn f2as_pin_slot_release_rs(arg: *mut c_void) {
    unsafe {
        let part = arg.cast::<CF2AggPart>();
        let pin = (*part).pin;
        if !pin.is_null() {
            crate::leaf::index_access::sift_f2as_pg_pin_slot_detach(
                (&raw mut (*part).pin_slot).cast(),
                pin.cast(),
            );
        }
    }
}
pub(crate) unsafe fn f2as_table_par_done_rs(arg: *mut c_void) {
    unsafe {
        let scan = arg.cast::<CAggScan>();
        sift_agg_par_end((*scan).par.cast());
        (*scan).par = ptr::null_mut();
    }
}
pub(crate) unsafe fn f2as_sort_put_key_rs(s: *mut c_void, key: u64) {
    let scan_state = s.cast::<ScanState>();
    unsafe {
        let (put, sort) = ((*scan_state).put, (*scan_state).sort);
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
