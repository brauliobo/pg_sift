use crate::common::{RecoveryInProgress, call_eb};
use crate::consts::{
    SIFT_GVIS_SETTLED, SIFT_PART_ID_ANY, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL, SPO_IN,
};
use crate::leaf::pg_context::sift_f2as_pg_mcxt_delete;
use crate::leaf::pg_req::{
    cbs_ext, expr, f2_attr_info, f2_cur_mcxt, f2_mcxt_create, f2_palloc_in, scan,
    sift_f2as_array_info, sift_f2as_detoast, sift_f2as_index_cost, sift_f2as_numeric_bounds,
    sift_f2as_proj_columns, sift_f2as_snapshot,
};
use crate::preagg::core::abi::CSiftAggProjHost;
use crate::proj::ctx_key::CKeyScanMeta;
use crate::proj::host::sift_r3_pg_host_base_build;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_abi::pg::{BLCKSZ, BOOLOID, DATEOID, FLOAT4OID, INT2OID, INT4OID, INVALID_BLOCK_NUMBER};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::{CSiftProjConst, CSiftProjPred};
use sift_pg_agg_plan::plan::scope::scan_shell::UUID_LEN;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
/* ---- proj/ctx.c + proj/key.c ---- */
pub(crate) unsafe fn sift_r3_pg_proj_ctx_open_parts(
    c: &mut crate::proj::ctx_key::CSiftAggProjCtx,
    h_p: *const c_void,
    flush: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let h = &*h_p.cast::<CSiftAggProjHost>();
        *c = sift_pg_base::zero::FromZeros::new_zeroed();
        c.h = h_p;
        if h.derived.is_null() {
            return Ok(false);
        }
        if flush && !RecoveryInProgress() {
            let mut pr_flag0 = false;
            pg_try(|eb| {
                scan::sift_pg_f2scan_stage_has_pending(h.rel.cast(), &raw mut pr_flag0, eb)
            })?;
            if pr_flag0 {
                pg_try(|eb| scan::sift_pg_f2scan_stage_flush(h.rel.cast(), eb))?;
            }
        }
        let cur_cx = f2_cur_mcxt();
        let mut plan = core::ptr::null_mut();
        pg_try(|eb| {
            scan::sift_pg_f2scan_plan_cache_get(h.rel.cast(), cur_cx.cast(), &raw mut plan, eb)
        })?;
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
        let mut cr = expr::F2AsProjColumns {
            columns: (&raw mut c.cols).cast(),
            store: h.rel.cast(),
            spec: h.store.cast(),
        };
        pg_try(|eb| sift_f2as_proj_columns(&mut cr, eb))?;
        call_eb(|eb| {
            sift_r3_pg_host_base_build(
                h_p.cast(),
                &raw mut c.plan,
                true,
                (&raw mut c.base).cast(),
                eb,
            )
        })?;
        if c.base.n <= 0 {
            return Ok(false);
        }
        let src = call_eb(|eb| f2_palloc_in(ptr::null_mut(), 408, true, eb))?;
        c.src = src.cast();
        call_eb(|eb| {
            crate::proj::qual_store::f2_proj_am_source_err(
                ptr::from_mut(c).cast(),
                src.cast(),
                &mut *eb,
            )
        })
    }
}
pub(crate) unsafe fn sift_r3_pg_proj_ctx_choose_env(
    c: &crate::proj::ctx_key::CSiftAggProjCtx,
    cost_out: &mut sift_pg_agg_exec::f2_proj::CSiftAggProjCost,
    base_order_out: &mut sift_pg_agg_exec::f2_proj::CSiftProjSpec,
) -> c_int {
    unsafe {
        let h = &*c.h.cast::<CSiftAggProjHost>();
        let store = &*h.store;
        let ce = cbs_ext();
        let mut icr = expr::F2AsIndexCost::default();
        let _ = pg_try(|eb| sift_f2as_index_cost(&mut icr, eb));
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
        store.ncols
    }
}
pub(crate) unsafe fn sift_r3_pg_proj_rest_stage_and_slabs(
    c: &crate::proj::ctx_key::CSiftAggProjCtx,
    rows_io: &mut f64,
    bytes_io: &mut f64,
) -> Result<(), SiftError> {
    unsafe {
        let h = &*c.h.cast::<CSiftAggProjHost>();
        let rel = h.rel;
        let mut sr_u64 = 0u64;
        pg_try(|eb| scan::sift_pg_f2scan_f2_manifest_meta(rel.cast(), false, &raw mut sr_u64, eb))?;
        *rows_io += sr_u64 as f64;
        let Some(plan_view) = crate::views::PlanView::from_raw(c.plan.cast()) else {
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
    h_in: *const c_void,
    name: *const c_char,
    all: f64,
) -> Result<f64, SiftError> {
    unsafe {
        let mut h = *h_in.cast::<CSiftAggProjHost>();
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
            let mut c_buf: crate::proj::ctx_key::CSiftAggProjCtx =
                sift_pg_base::zero::FromZeros::new_zeroed();
            let mut r = all;
            if crate::proj::ctx_key::sift_r3_rs_proj_ctx_open(
                &mut c_buf,
                (&raw const h).cast(),
                false,
            )? {
                let want = sift_pg_base::cstr::cstr_bytes(name);
                for sp in sift_pg_base::guard::opt_slice(c_buf.src, c_buf.nsrc.max(0) as usize) {
                    if CStr::from_ptr(sp.name.as_ptr()).to_bytes() == want {
                        let (rows, _bytes) =
                            crate::proj::ctx_key::sift_r3_rs_proj_rest_size(&c_buf, sp)?;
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
pub(crate) unsafe fn sift_r3_pg_proj_part_missing_err(
    name: *const c_char,
    gen_val: u64,
) -> SiftError {
    let n = unsafe { sift_pg_base::cstr::cstr_lossy(name) };
    SiftError::invariant(format!(
        "projection \"{n}\" has no part {gen_val} its link names"
    ))
}
pub(crate) unsafe fn sift_r3_pg_proj_key_meta(
    store: &sift_pg_table::types::CSiftF2Store,
    td: *const sift_abi::PgTupleDesc,
    sk: *const c_void,
) -> Result<CKeyScanMeta, SiftError> {
    unsafe {
        let scan_key = &*sk.cast::<sift_pg_f2_scope::scope::unnest::run::abi::CScanKeyData>();
        let flags = scan_key.sk_flags;
        let attno = scan_key.sk_attno;
        let strat = scan_key.sk_strategy as u16;
        let sub = scan_key.sk_subtype;
        let coll = scan_key.sk_collation;
        let ar = call_eb(|eb| f2_attr_info(td.cast_mut(), i32::from(attno) - 1, eb).1)?;
        let att = ar.type_id;
        let arr = (flags & SK_SEARCHARRAY) != 0;
        let leaf = *store.att_first.add(attno as usize);
        let mut arg = if sub != 0 { sub } else { att };
        let mut nitems = 1;
        if arr && (flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) == 0 {
            let mut arr_r = expr::F2AsArrayInfo {
                deconstruct: false,
                datum: scan_key.sk_argument as u64,
                ..Default::default()
            };
            pg_try(|eb| sift_f2as_array_info(&mut arr_r, eb))?;
            arg = arr_r.element_type;
            nitems = arr_r.count;
        }
        let kinds: *const u32 = store.kinds.cast();
        Ok(CKeyScanMeta {
            att,
            arg,
            leaf,
            flags,
            strategy: strat,
            collation: coll,
            headerless: store.headerless,
            leaf_kind: if leaf >= 0 {
                *kinds.add(leaf as usize)
            } else {
                0
            },
            leaf_scale: if leaf >= 0 {
                i32::from(*store.scales.add(leaf as usize))
            } else {
                0
            },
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
unsafe fn f2as_excl_bytes_val(kc: u32, d: u64) -> Result<CSiftProjConst, SiftError> {
    unsafe {
        let mut out = <CSiftProjConst as sift_pg_base::zero::FromZeros>::new_zeroed();
        if kc == 6 {
            out.s = core::ptr::with_exposed_provenance::<c_char>(d as usize);
            out.len = UUID_LEN;
            return Ok(out);
        }
        let mut dr = expr::F2AsDetoast {
            datum: d,
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_detoast(&mut dr, eb))?;
        out.s = dr.bytes.cast();
        out.len = dr.length;
        Ok(out)
    }
}
pub(crate) unsafe fn sift_r3_pg_proj_key_fill_vals(
    sk: *const c_void,
    kc: u32,
    scale: c_int,
    arg: u32,
    st_num: u16,
    is_array: bool,
    out_pred: &mut CSiftProjPred,
    vals: *mut CSiftProjConst,
    cx: *mut HostMemCtx,
) -> Result<bool, SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let sk_arg: u64 = (*sk.cast::<sift_pg_f2_scope::scope::unnest::run::abi::CScanKeyData>())
            .sk_argument as u64;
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
                let mut n = 0usize;
                let mut good = true;
                for j in 0..cnt {
                    if !good {
                        break;
                    }
                    if *nl.add(j) {
                        continue;
                    }
                    let ej = *el.add(j);
                    if kc == 3 {
                        let mut nr = expr::F2AsNumericBounds {
                            scale,
                            datum: ej,
                            ..Default::default()
                        };
                        pg_try(|eb| sift_f2as_numeric_bounds(&mut nr, eb))?;
                        if !nr.fits {
                            good = false;
                        } else if nr.lower == nr.upper {
                            let mut c =
                                <CSiftProjConst as sift_pg_base::zero::FromZeros>::new_zeroed();
                            c.i = nr.lower;
                            *vals.add(n) = c;
                            n += 1;
                        }
                    } else if kc == 1 {
                        let mut c = <CSiftProjConst as sift_pg_base::zero::FromZeros>::new_zeroed();
                        c.i = f2as_excl_int_val(arg, ej);
                        *vals.add(n) = c;
                        n += 1;
                    } else if kc == 2 {
                        let v = if arg == FLOAT4OID {
                            f64::from(f32::from_bits(ej as u32))
                        } else {
                            f64::from_bits(ej)
                        };
                        if v.is_nan() {
                            good = false;
                        } else {
                            let mut c =
                                <CSiftProjConst as sift_pg_base::zero::FromZeros>::new_zeroed();
                            c.f = v;
                            *vals.add(n) = c;
                            n += 1;
                        }
                    } else {
                        *vals.add(n) = f2as_excl_bytes_val(kc, ej)?;
                        n += 1;
                    }
                }
                out_pred.nvals = n as c_int;
                Ok(good)
            } else if kc == 3 {
                let mut nr = expr::F2AsNumericBounds {
                    scale,
                    datum: sk_arg,
                    ..Default::default()
                };
                pg_try(|eb| sift_f2as_numeric_bounds(&mut nr, eb))?;
                if !nr.fits {
                    return Ok(false);
                }
                if st_num == 3 && nr.lower != nr.upper {
                    out_pred.op = SPO_IN as u8;
                    out_pred.nvals = 0;
                } else {
                    (*vals).i = if matches!(st_num, 5 | 2 | 3) {
                        nr.lower
                    } else {
                        nr.upper
                    };
                }
                Ok(true)
            } else if kc == 2 {
                let v = if arg == FLOAT4OID {
                    f64::from(f32::from_bits(sk_arg as u32))
                } else {
                    f64::from_bits(sk_arg)
                };
                let mut c = <CSiftProjConst as sift_pg_base::zero::FromZeros>::new_zeroed();
                c.f = v;
                *vals = c;
                Ok(true)
            } else if kc == 1 {
                let mut c = <CSiftProjConst as sift_pg_base::zero::FromZeros>::new_zeroed();
                c.i = f2as_excl_int_val(arg, sk_arg);
                *vals = c;
                Ok(true)
            } else {
                *vals = f2as_excl_bytes_val(kc, sk_arg)?;
                Ok(true)
            }
        })();
        drop(_old_mcxt);
        res
    }
}
pub unsafe fn sift_r3_pg_preagg_probe_first_granule(
    heap: *mut HostRel,
    base: *mut u8,
    snap: *mut sift_abi::HostSnap,
    probe_fn: unsafe extern "C" fn(
        *mut c_void,
        *const crate::preagg::elem_month::CSiftF2GranOffer,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let cur_cx = f2_cur_mcxt();
        let scratch = f2_mcxt_create(0, cur_cx, c"sift preagg probe", err);
        if crate::common::err_failed(err) {
            return;
        }
        let mut _old_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(scratch));
        let mut pgr_ptr3 = core::ptr::null_mut();
        let _ = scan::sift_pg_f2scan_plan_cache_get(
            base.cast(),
            scratch.cast(),
            &raw mut pgr_ptr3,
            err,
        );
        let mut plan: *const c_void = pgr_ptr3.cast();
        let mut store: *mut c_void = ptr::null_mut();
        if heap == base.cast() && !plan.is_null() && !crate::common::err_failed(err) {
            let mut sr_ptr1 = core::ptr::null_mut();
            let _ = scan::sift_pg_f2scan_f2_store_open(base.cast(), &raw mut sr_ptr1, err);
            store = sr_ptr1.cast();
            let mut svr_ptr3 = core::ptr::null_mut();
            let _ = scan::sift_pg_f2scan_f2_slab_view(
                base.cast(),
                store.cast(),
                scratch.cast(),
                &raw mut svr_ptr3,
                crate::common::host_arg(plan),
                true,
                err,
            );
            plan = svr_ptr3.cast();
        }
        let mut desc: *const CSiftPartDesc = ptr::null();
        let mut part_id = SIFT_PART_ID_ANY;
        if !plan.is_null() && !crate::common::err_failed(err) {
            let mut host: CSiftAggProjHost = sift_pg_base::zero::FromZeros::new_zeroed();
            host.heap = if heap != base.cast() {
                heap
            } else {
                ptr::null_mut()
            };
            host.rel = base.cast();
            host.snap = snap;

            let mut pr = crate::proj::ctx_key::CSiftAggBaseParts::default();
            crate::proj::host::sift_r3_pg_host_base_build(
                &raw const host,
                &mut plan,
                false,
                (&raw mut pr).cast(),
                err,
            );

            if !crate::common::err_failed(err) {
                for p in 0..pr.n.max(0) as usize {
                    let d = pr.part.add(p);
                    let dr = &*d;
                    if dr.ngranules > 0 {
                        if desc.is_null() || ((*desc).level == 0 && dr.level > 0) {
                            desc = d;
                            part_id = *pr.part_id.add(p);
                        }
                        if (*desc).level > 0 {
                            break;
                        }
                    }
                }
            }
        }
        if !desc.is_null() && !crate::common::err_failed(err) {
            if heap == base.cast() && store.is_null() {
                let mut sr_ptr1 = core::ptr::null_mut();
                let _ = scan::sift_pg_f2scan_f2_store_open(base.cast(), &raw mut sr_ptr1, err);
                store = sr_ptr1.cast();
            }
            let schema: *const u8 = if !store.is_null() {
                (*store.cast::<sift_pg_table::types::CSiftF2Store>())
                    .schema
                    .cast()
            } else {
                let mut cr_ptr1 = core::ptr::null_mut();
                let _ = scan::sift_pg_f2scan_col_rel_private(
                    base.cast(),
                    &raw mut cr_ptr1,
                    Default::default(),
                    Default::default(),
                    err,
                );
                (*cr_ptr1.cast::<crate::scan::batch::bridge::CSiftColRelPrefix>())
                    .schema
                    .cast()
            };
            let mut por_ptr3 = core::ptr::null_mut();
            let _ = scan::sift_pg_f2scan_f2_view_part_open(
                base.cast(),
                crate::common::host_arg(desc),
                store.cast(),
                &raw mut por_ptr3,
                true,
                part_id,
                err,
            );
            let part = por_ptr3;
            let mut gdr_ptr2 = core::ptr::null_mut();
            let _ = scan::sift_pg_f2scan_part_granule_dir(
                base.cast(),
                part.cast(),
                &raw mut gdr_ptr2,
                err,
            );
            let dir = gdr_ptr2.cast::<CGranuleDesc>();
            let mut offer: crate::preagg::elem_month::CSiftF2GranOffer =
                sift_pg_base::zero::FromZeros::new_zeroed();
            {
                offer.rel = base.cast();
                offer.part = part.cast();
                offer.desc = desc.cast();
                offer.schema = schema.cast();
                offer.g = 0u32;
                offer.gd = dir;
                offer.snap = snap;
                offer.vis = SIFT_GVIS_SETTLED;
                drop(_old_mcxt.take());
            }
            if !crate::common::err_failed(err) {
                let _ = probe_fn(arg, &raw const offer, err);
            }
        } else {
            drop(_old_mcxt.take());
        }

        sift_f2as_pg_mcxt_delete(scratch, err);
    }
}
