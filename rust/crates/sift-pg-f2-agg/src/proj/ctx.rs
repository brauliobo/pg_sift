use crate::common::{RecoveryInProgress, call_eb};
use crate::consts::{SIFT_GVIS_SETTLED, SIFT_PART_ID_ANY, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL, SPO_IN};
use crate::leaf::pg_context::sift_f2as_pg_mcxt_delete;
use crate::leaf::pg_req::{
    cbs_ext, expr, f2_attr_info, f2_cur_mcxt, f2_mcxt_create, scan, sift_f2as_array_info, sift_f2as_detoast,
    sift_f2as_index_cost, sift_f2as_numeric_bounds, sift_f2as_proj_columns, sift_f2as_snapshot,
};
use crate::preagg::core::abi::CSiftAggProjHost;
use crate::proj::ctx_key::CKeyScanMeta;
use crate::proj::host::sift_r3_pg_host_base_build;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_abi::pg::{BLCKSZ, BOOLOID, DATEOID, FLOAT4OID, INT2OID, INT4OID, INVALID_BLOCK_NUMBER};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::{CSiftProjConst, CSiftProjPred};
use sift_pg_agg_plan::plan::scope::scan_shell::UUID_LEN;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
/* ---- proj/ctx.c + proj/key.c ---- */
pub(crate) fn sift_r3_pg_proj_ctx_open_parts(
    c: &mut crate::proj::ctx_key::CSiftAggProjCtx,
    h: &CSiftAggProjHost,
    flush: bool,
) -> Result<bool, SiftError> {
    unsafe {
        *c = sift_pg_base::zero::FromZeros::new_zeroed();
        c.h = h;
        if h.derived.is_null() {
            return Ok(false);
        }
        if flush && !RecoveryInProgress() {
            let mut pr_flag0 = false;
            pg_try(|eb| scan::sift_pg_f2scan_stage_has_pending(h.rel.cast(), &raw mut pr_flag0, eb))?;
            if pr_flag0 {
                pg_try(|eb| scan::sift_pg_f2scan_stage_flush(h.rel.cast(), eb))?;
            }
        }
        let cur_cx = f2_cur_mcxt();
        let mut plan = core::ptr::null_mut();
        pg_try(|eb| scan::sift_pg_f2scan_plan_cache_get(h.rel.cast(), cur_cx.cast(), &raw mut plan, eb))?;
        if flush && h.heap.is_null() {
            let mut svr_ptr3 = core::ptr::null_mut();
            pg_try(|eb| {
                scan::sift_pg_f2scan_f2_slab_view(
                    h.rel.cast(),
                    h.store.cast(),
                    cur_cx.cast(),
                    &raw mut svr_ptr3,
                    plan.cast(),
                    true,
                    eb,
                )
            })?;
            plan = svr_ptr3;
        }
        c.plan = plan.cast();
        let mut cr =
            expr::F2AsProjColumns { columns: (&raw mut c.cols).cast(), store: h.rel.cast(), spec: h.store.cast() };
        pg_try(|eb| sift_f2as_proj_columns(&mut cr, eb))?;
        c.base = sift_r3_pg_host_base_build(h, &mut c.plan, true)?;
        if c.base.n <= 0 {
            return Ok(false);
        }
        c.src = sift_pg_base::pg::mem::alloc_typed(1, true)?;
        crate::proj::am::open_projection_source(c)
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_pg_proj_ctx_choose_env(c: &crate::proj::ctx_key::CSiftAggProjCtx, cost_out: &mut sift_pg_agg_exec::f2_proj::CSiftAggProjCost, base_order_out: &mut sift_pg_agg_exec::f2_proj::CSiftProjSpec,) -> Result<c_int, SiftError> => {
        let h = &*c.h;
        let store = &*h.store;
        let ce = cbs_ext();
        let mut icr = expr::F2AsIndexCost::default();
        pg_try(|eb| sift_f2as_index_cost(&mut icr, eb))?;
        cost_out.seq_page = ce.sequential_page;
        cost_out.random_page = ce.random_page;
        cost_out.cpu_tuple = ce.cpu_tuple;
        cost_out.cpu_operator = ce.cpu_operator;
        cost_out.cpu_index_tuple = icr.cpu_index_tuple;
        *base_order_out = sift_pg_base::zero::FromZeros::new_zeroed();
        base_order_out.nkeys = store.nkey;
        for k in 0..store.nkey.max(0) as usize {
            let sf = store.spec.sort_flags[k];
            let kp = &mut base_order_out.key[k];
            kp.leaf = store.key_cols[k] as i16;
            kp.desc = (u32::from(sf) & SIFT_KEY_DESC) != 0;
            kp.nulls_first = (u32::from(sf) & SIFT_KEY_NULLS_FIRST) != 0;
        }
        Ok(store.ncols)
    };
}
pub(crate) fn sift_r3_pg_proj_rest_stage_and_slabs(
    c: &crate::proj::ctx_key::CSiftAggProjCtx,
    rows_io: &mut f64,
    bytes_io: &mut f64,
) -> Result<(), SiftError> {
    unsafe {
        let h = &*c.h;
        let rel = h.rel;
        let mut sr_u64 = 0u64;
        pg_try(|eb| scan::sift_pg_f2scan_f2_manifest_meta(rel.cast(), false, &raw mut sr_u64, eb))?;
        *rows_io += sr_u64 as f64;
        let Some(plan_view) = crate::views::PlanView::from_optional(
            c.plan.cast::<crate::preagg::core::abi::CSiftPlanSnapshot>().as_ref(),
        ) else {
            return Ok(());
        };
        let slabs_in_mem = plan_view.slabs_in_memory();
        for (i, e) in plan_view.partitions().iter().enumerate() {
            let l0_head = if let Some(tv) = plan_view.tail(i) {
                tv.l0_head
            } else {
                let mut lr_oid0 = 0u32;
                pg_try(|eb| {
                    scan::sift_pg_f2scan_part_l0_head(
                        rel.cast(),
                        crate::common::host_arg(ptr::from_ref(e)),
                        &raw mut lr_oid0,
                        eb,
                    )
                })?;
                lr_oid0
            };
            if !slabs_in_mem && l0_head != INVALID_BLOCK_NUMBER {
                let (mut r_rows, mut r_blks) = (0u64, 0u64);
                pg_try(|eb| {
                    scan::sift_pg_f2scan_l0_slab_stamp(
                        rel.cast(),
                        l0_head,
                        e.part_id,
                        &raw mut r_rows,
                        &raw mut r_blks,
                        eb,
                    )
                })?;
                *rows_io += r_rows as f64;
                *bytes_io += (r_blks as f64) * BLCKSZ as f64;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_pg_proj_plan_rest_rows(
    h_in: &CSiftAggProjHost,
    name: *const c_char,
    all: f64,
) -> Result<f64, SiftError> {
    unsafe {
        let mut h = *h_in;
        let mut snr = expr::F2AsSnapshot::default();
        pg_try(|eb| sift_f2as_snapshot(&mut snr, eb))?;
        if snr.active.is_null() {
            return Ok(all);
        }
        h.snap = snr.active.cast();
        let cur_cx = f2_cur_mcxt();
        let cx = call_eb(|eb| f2_mcxt_create(0, cur_cx, c"sift proj plan", eb))?;
        let old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let body = (|| -> Result<f64, SiftError> {
            let mut c_buf: crate::proj::ctx_key::CSiftAggProjCtx = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut r = all;
            if crate::proj::ctx_key::sift_r3_rs_proj_ctx_open(&mut c_buf, &h, false)? {
                let want = sift_pg_base::cstr::cstr_bytes(name);
                for sp in sift_pg_base::guard::opt_slice(c_buf.src, c_buf.nsrc.max(0) as usize) {
                    if CStr::from_ptr(sp.name.as_ptr()).to_bytes() == want {
                        let (rows, _bytes) = crate::proj::ctx_key::sift_r3_rs_proj_rest_size(&c_buf, sp)?;
                        r = rows;
                    }
                }
            }
            Ok(r)
        })();
        drop(old_mcxt);
        let del = call_eb(|eb| sift_f2as_pg_mcxt_delete(cx, eb));
        let r = body?;
        del?;
        Ok(r)
    }
}
pub(crate) fn sift_r3_pg_proj_part_missing_err(name: &core::ffi::CStr, gen_val: u64) -> SiftError {
    let n = name.to_string_lossy();
    SiftError::invariant(format!("projection \"{n}\" has no part {gen_val} its link names"))
}
pub(crate) fn sift_r3_pg_proj_key_meta(
    store: &sift_pg_table::types::CSiftF2Store,
    td: Option<&sift_abi::PgTupleDesc>,
    scan_key: &sift_pg_sys::pg::ScanKeyData,
) -> Result<CKeyScanMeta, SiftError> {
    let td = td.map_or(ptr::null_mut(), |t| ptr::from_ref(t).cast_mut());
    unsafe {
        let (flags, attno, strat, sub, coll) =
            (scan_key.sk_flags, scan_key.sk_attno, scan_key.sk_strategy, scan_key.sk_subtype, scan_key.sk_collation);
        let ar = call_eb(|eb| f2_attr_info(td, i32::from(attno) - 1, eb).1)?;
        let att = ar.type_id;
        let arr = (flags & SK_SEARCHARRAY) != 0;
        let leaf = sift_pg_base::guard::opt_slice(store.att_first, store.natts.max(0) as usize + 1)[attno as usize];
        let mut arg = if sub != 0 { sub } else { att };
        let mut nitems = 1;
        if arr && (flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) == 0 {
            let mut arr_r =
                expr::F2AsArrayInfo { deconstruct: false, datum: scan_key.sk_argument as u64, ..Default::default() };
            pg_try(|eb| sift_f2as_array_info(&mut arr_r, eb))?;
            arg = arr_r.element_type;
            nitems = arr_r.count;
        }
        let ncols = store.ncols.max(0) as usize;
        let (kinds, scales) = (
            sift_pg_base::guard::opt_slice(store.kinds.cast::<u32>(), ncols),
            sift_pg_base::guard::opt_slice(store.scales, ncols),
        );
        let lidx = usize::try_from(leaf).ok();
        Ok(CKeyScanMeta {
            att,
            arg,
            leaf,
            flags,
            strategy: strat,
            collation: coll,
            headerless: store.headerless,
            leaf_kind: lidx.map_or(0, |l| kinds[l]),
            leaf_scale: lidx.map_or(0, |l| i32::from(scales[l])),
            array_nitems: nitems,
        })
    }
}
#[inline]
fn f2as_excl_int_val(t: u32, d: u64) -> i64 {
    match t {
        INT2OID => i64::from(d as i16),
        INT4OID | DATEOID => i64::from(d as i32),
        BOOLOID => i64::from((d as u8) != 0),
        _ => d as i64,
    }
}
crate::scan::pg_safe_fns! {
    f2as_excl_bytes_val(kc: u32, d: u64) -> Result<CSiftProjConst, SiftError> => {
        let mut out = <CSiftProjConst as sift_pg_base::zero::FromZeros>::new_zeroed();
        if kc == 6 {
            out.s = core::ptr::with_exposed_provenance::<c_char>(d as usize);
            out.len = UUID_LEN;
            return Ok(out);
        }
        let mut dr = expr::F2AsDetoast { datum: d, ..Default::default() };
        pg_try(|eb| sift_f2as_detoast(&mut dr, eb))?;
        out.s = dr.bytes.cast();
        out.len = dr.length;
        Ok(out)
    };
}
pub(crate) fn sift_r3_pg_proj_key_fill_vals(
    sk: &sift_pg_sys::pg::ScanKeyData,
    kc: u32,
    scale: c_int,
    arg: u32,
    st_num: u16,
    is_array: bool,
    out_pred: &mut CSiftProjPred,
    vals: &mut [CSiftProjConst],
    cx: &HostMemCtx,
) -> Result<bool, SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
        let sk_arg: u64 = sk.sk_argument as u64;
        let res = (|| -> Result<bool, SiftError> {
            if is_array {
                let mut el: *mut u64 = ptr::null_mut();
                let mut nl: *mut bool = ptr::null_mut();
                let mut ar = expr::F2AsArrayInfo {
                    deconstruct: true,
                    datum: sk_arg,
                    type_id: arg,
                    values: (&raw mut el).cast(),
                    nulls: (&raw mut nl).cast(),
                    ..Default::default()
                };
                pg_try(|eb| sift_f2as_array_info(&mut ar, eb))?;
                let cnt = ar.elements.max(0) as usize;
                let (nl_sl, el_sl) = (sift_pg_base::guard::opt_slice(nl, cnt), sift_pg_base::guard::opt_slice(el, cnt));
                let mut n = 0usize;
                let mut good = true;
                for (&is_null, &ej) in nl_sl.iter().zip(el_sl) {
                    if !good {
                        break;
                    }
                    if is_null {
                        continue;
                    }
                    if kc == 3 {
                        let mut nr = expr::F2AsNumericBounds { scale, datum: ej, ..Default::default() };
                        pg_try(|eb| sift_f2as_numeric_bounds(&mut nr, eb))?;
                        if !nr.fits {
                            good = false;
                        } else if nr.lower == nr.upper {
                            vals[n] = CSiftProjConst { i: nr.lower, ..sift_pg_base::zero::FromZeros::new_zeroed() };
                            n += 1;
                        }
                    } else if kc == 1 {
                        vals[n] = CSiftProjConst {
                            i: f2as_excl_int_val(arg, ej),
                            ..sift_pg_base::zero::FromZeros::new_zeroed()
                        };
                        n += 1;
                    } else if kc == 2 {
                        let v =
                            if arg == FLOAT4OID { f64::from(f32::from_bits(ej as u32)) } else { f64::from_bits(ej) };
                        if v.is_nan() {
                            good = false;
                        } else {
                            vals[n] = CSiftProjConst { f: v, ..sift_pg_base::zero::FromZeros::new_zeroed() };
                            n += 1;
                        }
                    } else {
                        vals[n] = f2as_excl_bytes_val(kc, ej)?;
                        n += 1;
                    }
                }
                out_pred.nvals = n as c_int;
                Ok(good)
            } else if kc == 3 {
                let mut nr = expr::F2AsNumericBounds { scale, datum: sk_arg, ..Default::default() };
                pg_try(|eb| sift_f2as_numeric_bounds(&mut nr, eb))?;
                if !nr.fits {
                    return Ok(false);
                }
                if st_num == 3 && nr.lower != nr.upper {
                    out_pred.op = SPO_IN as u8;
                    out_pred.nvals = 0;
                } else {
                    vals[0].i = if matches!(st_num, 5 | 2 | 3) { nr.lower } else { nr.upper };
                }
                Ok(true)
            } else if kc == 2 {
                let v =
                    if arg == FLOAT4OID { f64::from(f32::from_bits(sk_arg as u32)) } else { f64::from_bits(sk_arg) };
                vals[0] = CSiftProjConst { f: v, ..sift_pg_base::zero::FromZeros::new_zeroed() };
                Ok(true)
            } else if kc == 1 {
                vals[0] =
                    CSiftProjConst { i: f2as_excl_int_val(arg, sk_arg), ..sift_pg_base::zero::FromZeros::new_zeroed() };
                Ok(true)
            } else {
                vals[0] = f2as_excl_bytes_val(kc, sk_arg)?;
                Ok(true)
            }
        })();
        drop(_old_mcxt);
        res
    }
}
pub(crate) fn probe_first_granule(
    heap: &HostRel,
    base: &HostRel,
    snap: Option<&sift_abi::HostSnap>,
    probe: impl FnOnce(&sift_pg_f2_storage::host::GranuleOffer<'_>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let snapshot = snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr);
    unsafe {
        let scratch = call_eb(|eb| f2_mcxt_create(0, f2_cur_mcxt(), c"sift preagg probe", eb))?;
        let probed = (|| {
            let previous = sift_pg_base::pg::PgMcxtGuard::switch(scratch);
            let mut pgr_ptr3 = core::ptr::null_mut();
            pg_try(|eb| {
                scan::sift_pg_f2scan_plan_cache_get(base.as_ptr().cast(), scratch.cast(), &raw mut pgr_ptr3, eb)
            })?;
            let mut plan: *const c_void = pgr_ptr3.cast();
            let mut store: *mut c_void = ptr::null_mut();
            if heap.as_ptr() == base.as_ptr().cast() && !plan.is_null() {
                let mut sr_ptr1 = core::ptr::null_mut();
                pg_try(|eb| scan::sift_pg_f2scan_f2_store_open(base.as_ptr().cast(), &raw mut sr_ptr1, eb))?;
                store = sr_ptr1.cast();
                let mut svr_ptr3 = core::ptr::null_mut();
                pg_try(|eb| {
                    scan::sift_pg_f2scan_f2_slab_view(
                        base.as_ptr().cast(),
                        store.cast(),
                        scratch.cast(),
                        &raw mut svr_ptr3,
                        crate::common::host_arg(plan),
                        true,
                        eb,
                    )
                })?;
                plan = svr_ptr3.cast();
            }
            let mut desc: *const CSiftPartDesc = ptr::null();
            let mut part_id = SIFT_PART_ID_ANY;
            if !plan.is_null() {
                let mut host: CSiftAggProjHost = sift_pg_base::zero::FromZeros::new_zeroed();
                host.heap = if heap.as_ptr() != base.as_ptr().cast() { heap.as_ptr() } else { ptr::null_mut() };
                host.rel = base.as_ptr().cast();
                host.snap = snapshot;

                let pr = sift_r3_pg_host_base_build(&host, &mut plan, false)?;
                {
                    let pn = pr.n.max(0) as usize;
                    for (dr, &pid) in sift_pg_base::guard::opt_slice(pr.part, pn)
                        .iter()
                        .zip(sift_pg_base::guard::opt_slice(pr.part_id, pn))
                    {
                        if dr.ngranules > 0 {
                            if desc.is_null() || ((*desc).level == 0 && dr.level > 0) {
                                (desc, part_id) = (ptr::from_ref(dr), pid);
                            }
                            if (*desc).level > 0 {
                                break;
                            }
                        }
                    }
                }
            }
            if !desc.is_null() {
                if heap.as_ptr() == base.as_ptr().cast() && store.is_null() {
                    let mut sr_ptr1 = core::ptr::null_mut();
                    pg_try(|eb| scan::sift_pg_f2scan_f2_store_open(base.as_ptr().cast(), &raw mut sr_ptr1, eb))?;
                    store = sr_ptr1.cast();
                }
                let schema: *const u8 = if !store.is_null() {
                    (*store.cast::<sift_pg_table::types::CSiftF2Store>()).schema.cast()
                } else {
                    let mut cr_ptr1 = core::ptr::null_mut();
                    pg_try(|eb| {
                        scan::sift_pg_f2scan_col_rel_private(
                            base.as_ptr().cast(),
                            &raw mut cr_ptr1,
                            Default::default(),
                            Default::default(),
                            eb,
                        )
                    })?;
                    (*cr_ptr1.cast::<crate::scan::batch::bridge::CSiftColRelPrefix>()).schema.cast()
                };
                let mut por_ptr3 = core::ptr::null_mut();
                pg_try(|eb| {
                    scan::sift_pg_f2scan_f2_view_part_open(
                        base.as_ptr().cast(),
                        crate::common::host_arg(desc),
                        store.cast(),
                        &raw mut por_ptr3,
                        true,
                        part_id,
                        eb,
                    )
                })?;
                let part = por_ptr3;
                let mut gdr_ptr2 = core::ptr::null_mut();
                pg_try(|eb| {
                    scan::sift_pg_f2scan_part_granule_dir(base.as_ptr().cast(), part.cast(), &raw mut gdr_ptr2, eb)
                })?;
                let dir = gdr_ptr2.cast::<CGranuleDesc>();
                let mut offer: crate::preagg::elem_month::CSiftF2GranOffer =
                    sift_pg_base::zero::FromZeros::new_zeroed();
                {
                    offer.rel = base.as_ptr().cast();
                    offer.part = part.cast();
                    offer.desc = desc.cast();
                    offer.schema = schema.cast();
                    offer.g = 0u32;
                    offer.gd = dir;
                    offer.snap = snapshot;
                    offer.vis = SIFT_GVIS_SETTLED;
                    drop(previous);
                }
                probe(&sift_pg_f2_storage::host::GranuleOffer::new(offer))?;
            }
            Ok(())
        })();
        crate::common::closed(probed, sift_pg_base::pg::mcxt::host_mcxt_delete(scratch))
    }
}
