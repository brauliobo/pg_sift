use crate::common::RecoveryInProgress;
use crate::consts::{
    SIFT_GVIS_SETTLED, SIFT_PART_ID_ANY, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL, SPO_IN,
};
use crate::leaf::pg_context::sift_f2as_pg_mcxt_delete;
use crate::leaf::pg_req::{
    cbs_ext, expr, f2_cur_mcxt, f2_mcxt_create, f2_mcxt_switch, f2_palloc_in, scan,
    sift_f2as_array_info, sift_f2as_attr_info, sift_f2as_consume, sift_f2as_detoast,
    sift_f2as_index_cost, sift_f2as_invariant, sift_f2as_numeric_bounds, sift_f2as_proj_columns,
    sift_f2as_snapshot,
};
use crate::preagg::core::abi::CSiftAggProjHost;
use crate::proj::ctx_key::CKeyScanMeta;
use crate::proj::host::sift_r3_pg_host_base_build;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_abi::pg::{BLCKSZ, BOOLOID, DATEOID, FLOAT4OID, INT2OID, INT4OID, INVALID_BLOCK_NUMBER};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::f2_proj::{CSiftProjConst, CSiftProjPred};
use sift_pg_agg_plan::plan::scope::scan_shell::UUID_LEN;
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
/* ---- proj/ctx.c + proj/key.c ---- */
pub unsafe fn sift_r3_pg_proj_ctx_open_parts(
    c: *mut crate::proj::ctx_key::CSiftAggProjCtx,
    h_p: *const c_void,
    flush: bool,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let h = &*h_p.cast::<CSiftAggProjHost>();
        ptr::write_bytes(c.cast::<u8>(), 0, 152);
        (*c).h = h_p;
        if h.derived.is_null() {
            return false;
        }
        if flush && !{ RecoveryInProgress() } {
            let mut pr_flag0: bool = Default::default();
            if { scan::sift_pg_f2scan_stage_has_pending(h.rel.cast(), &raw mut pr_flag0, err) }
                != SiftStatus::Ok
            {
                return false;
            }
            if pr_flag0 {
                if { scan::sift_pg_f2scan_stage_flush(h.rel.cast(), err) } != SiftStatus::Ok {
                    return false;
                }
            }
        }
        let cur_cx = { f2_cur_mcxt() };
        let mut pgr_ptr3 = core::ptr::null_mut();
        if {
            scan::sift_pg_f2scan_plan_cache_get(h.rel.cast(), cur_cx.cast(), &raw mut pgr_ptr3, err)
        } != SiftStatus::Ok
        {
            return false;
        }
        let mut plan = pgr_ptr3;
        if flush && h.heap.is_null() {
            let mut svr_ptr3 = core::ptr::null_mut();
            if {
                scan::sift_pg_f2scan_f2_slab_view(
                    h.rel.cast(),
                    h.store.cast(),
                    cur_cx.cast(),
                    &raw mut svr_ptr3,
                    plan.cast(),
                    true,
                    err,
                )
            } != SiftStatus::Ok
            {
                return false;
            }
            plan = svr_ptr3;
        }
        (*c).plan = plan.cast();
        let mut cr = expr::F2AsProjColumns {
            columns: (&raw mut (*c).cols).cast(),
            store: h.rel.cast(),
            spec: h.store.cast(),
        };
        if sift_f2as_proj_columns(&mut cr, err) != SiftStatus::Ok {
            return false;
        }
        sift_r3_pg_host_base_build(
            h_p.cast(),
            &raw mut (*c).plan,
            true,
            (&raw mut (*c).base).cast(),
            err,
        );
        if crate::common::err_failed(err) {
            return false;
        }
        let base_n: c_int = (*c).base.n;
        if base_n <= 0 {
            return false;
        }
        let src = { f2_palloc_in(ptr::null_mut(), 408, true, err) };
        if crate::common::err_failed(err) {
            return false;
        }
        (*c).src = src.cast();
        crate::proj::qual_store::f2_proj_am_source_err(c.cast(), src.cast(), err)
    }
}
pub unsafe fn sift_r3_pg_proj_ctx_choose_env(
    c: *const crate::proj::ctx_key::CSiftAggProjCtx,
    cost_out: &mut sift_pg_agg_exec::f2_proj::CSiftAggProjCost,
    base_order_out: *mut sift_pg_agg_exec::f2_proj::CSiftProjSpec,
    ncols_out: &mut c_int,
) {
    unsafe {
        let h: *const CSiftAggProjHost = (*c).h.cast();
        let store = (*h).store;
        let ce = cbs_ext();
        let mut icr = expr::F2AsIndexCost::default();
        let mut eb = SiftErrBuf::default();
        let _ = sift_f2as_index_cost(&mut icr, &mut eb);
        {
            cost_out.seq_page = ce.sequential_page;
            cost_out.random_page = ce.random_page;
            cost_out.cpu_tuple = ce.cpu_tuple;
            cost_out.cpu_operator = ce.cpu_operator;
            cost_out.cpu_index_tuple = icr.cpu_index_tuple;
            ptr::write_bytes(base_order_out, 0, 1);
            let nkey: c_int = (*store).nkey;
            (*base_order_out).nkeys = nkey;
            for k in 0..nkey.max(0) as usize {
                let sf: u8 = (*store).spec.sort_flags[k];
                let kp = &mut (*base_order_out).key[k];
                kp.leaf = (*store).key_cols[k] as i16;
                kp.desc = (u32::from(sf) & SIFT_KEY_DESC) != 0;
                kp.nulls_first = (u32::from(sf) & SIFT_KEY_NULLS_FIRST) != 0;
            }
            *ncols_out = (*store).ncols;
        }
    }
}
pub unsafe fn sift_r3_pg_proj_rest_stage_and_slabs(
    c: *const crate::proj::ctx_key::CSiftAggProjCtx,
    rows_io: &mut f64,
    bytes_io: &mut f64,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let h: *const CSiftAggProjHost = (*c).h.cast();
        let rel = (*h).rel;
        let mut sr_u64 = 0u64;
        if scan::sift_pg_f2scan_f2_manifest_meta(rel.cast(), false, &raw mut sr_u64, err)
            != SiftStatus::Ok
        {
            return;
        }
        *rows_io += sr_u64 as f64;
        let plan = (*c).plan;
        let npart: c_int = (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).npartitions;
        let parts_arr: *const CSiftPartitionEntry = (*plan
            .cast::<sift_pg_table::types::CSiftPlanSnapshot>())
        .partitions
        .cast();
        let tails: *const CSiftPartTailView = (*plan
            .cast::<sift_pg_table::types::CSiftPlanSnapshot>())
        .tails
        .cast();
        let slabs_in_mem: bool =
            (*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>()).slabs_in_memory;
        for i in 0..npart.max(0) as usize {
            let e = { parts_arr.add(i) };
            let l0_head = if !tails.is_null() {
                (*tails.add(i)).l0_head
            } else {
                let mut lr_oid0: u32 = Default::default();
                if {
                    scan::sift_pg_f2scan_part_l0_head(
                        rel.cast(),
                        (e.cast_mut()).cast(),
                        &raw mut lr_oid0,
                        err,
                    )
                } != SiftStatus::Ok
                {
                    return;
                }
                lr_oid0
            };
            if !slabs_in_mem && l0_head != INVALID_BLOCK_NUMBER {
                let mut str_r_value1: u64 = Default::default();
                let mut str_r_value2: u64 = Default::default();
                if {
                    scan::sift_pg_f2scan_l0_slab_stamp(
                        rel.cast(),
                        l0_head,
                        (*e).part_id,
                        &raw mut str_r_value1,
                        &raw mut str_r_value2,
                        err,
                    )
                } != SiftStatus::Ok
                {
                    return;
                }
                *rows_io += str_r_value1 as f64;
                *bytes_io += (str_r_value2 as f64) * BLCKSZ as f64;
            }
        }
    }
}
pub unsafe fn sift_r3_pg_proj_plan_rest_rows(
    h_in: *const c_void,
    name: *const c_char,
    all: f64,
    err: &mut SiftErrBuf,
) -> f64 {
    unsafe {
        let mut h = { *h_in.cast::<CSiftAggProjHost>() };
        let mut snr = expr::F2AsSnapshot {
            ..Default::default()
        };
        if { sift_f2as_snapshot(&mut snr, err) } != SiftStatus::Ok || snr.active.is_null() {
            return all;
        }
        h.snap = snr.active.cast();
        let cur_cx = { f2_cur_mcxt() };
        let cx = { f2_mcxt_create(0, cur_cx, c"sift proj plan", err) };
        if crate::common::err_failed(err) {
            return all;
        }
        let old = f2_mcxt_switch(cx);
        let mut c_buf: crate::proj::ctx_key::CSiftAggProjCtx = core::mem::zeroed();
        let mut r = all;
        let (mut bytes, mut opened) = (0.0f64, false);
        let st = crate::proj::ctx_key::sift_r3_rs_proj_ctx_open(
            &raw mut c_buf,
            (&raw const h).cast(),
            false,
            &mut opened,
            err,
        );
        if st == SiftStatus::Ok && opened {
            let nsrc: c_int = c_buf.nsrc;
            let src_arr = c_buf.src;
            let want = CStr::from_ptr(name).to_bytes();
            for i in 0..nsrc.max(0) as usize {
                let sp = src_arr.add(i);
                let sname = CStr::from_ptr((*sp).name.as_ptr()).to_bytes();
                if sname == want {
                    let _ = crate::proj::ctx_key::sift_r3_rs_proj_rest_size(
                        &raw const c_buf,
                        &*sp,
                        &mut r,
                        &mut bytes,
                        err,
                    );
                }
            }
        }
        {
            let _ = f2_mcxt_switch(old);
            sift_f2as_pg_mcxt_delete(cx, err);
        }
        if crate::common::err_failed(err) {
            all
        } else {
            r
        }
    }
}
pub unsafe fn sift_r3_pg_proj_part_missing_err(
    name: *const c_char,
    gen_val: u64,
    err: &mut SiftErrBuf,
) {
    let n = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    let msg = std::ffi::CString::new(format!(
        "projection \"{n}\" has no part {gen_val} its link names"
    ))
    .unwrap_or_default();
    let mut er = expr::F2AsInvariant {
        message: (msg.as_ptr().cast_mut()).cast(),
    };
    let _ = unsafe { sift_f2as_invariant(&mut er, err) };
}
pub(crate) unsafe fn sift_r3_pg_proj_key_meta(
    store: *const sift_pg_table::types::CSiftF2Store,
    td: *mut sift_abi::PgTupleDesc,
    sk: *const c_void,
    out: &mut CKeyScanMeta,
    err: &mut SiftErrBuf,
) {
    let scan_key = sk.cast::<sift_pg_f2_scope::scope::unnest::run::abi::CScanKeyData>();

    unsafe {
        let flags: c_int = (*scan_key).sk_flags;
        let attno: i16 = (*scan_key).sk_attno;
        let strat: u16 = (*scan_key).sk_strategy as u16;
        let sub: u32 = (*scan_key).sk_subtype;
        let coll: u32 = (*scan_key).sk_collation;
        let mut ar = sift_pg_base::req!(expr::F2AsAttrInfo; index: i32::from(attno) - 1, descriptor: td.cast());
        if sift_f2as_attr_info(&mut ar, err) != SiftStatus::Ok {
            return;
        }
        let att = ar.type_id;
        let arr = (flags & SK_SEARCHARRAY) != 0;
        let first: *const c_int = (*store).att_first;
        let leaf = *first.add(attno as usize);
        let mut arg = if sub != 0 { sub } else { att };
        let mut nitems = 1;
        if arr && (flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) == 0 {
            let mut arr_r = sift_pg_base::req!(expr::F2AsArrayInfo; deconstruct: false, datum: (*scan_key).sk_argument as u64);
            if sift_f2as_array_info(&mut arr_r, err) != SiftStatus::Ok {
                return;
            }
            arg = arr_r.element_type;
            nitems = arr_r.count;
        }
        let headerless: bool = (*store).headerless;
        let kinds: *const u32 = (*store).kinds.cast();
        let scales: *const u8 = (*store).scales;
        *out = CKeyScanMeta {
            att,
            arg,
            leaf,
            flags,
            strategy: strat,
            collation: coll,
            headerless,
            leaf_kind: if leaf >= 0 {
                *kinds.add(leaf as usize)
            } else {
                0
            },
            leaf_scale: if leaf >= 0 {
                i32::from(*scales.add(leaf as usize))
            } else {
                0
            },
            array_nitems: nitems,
        };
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
unsafe fn f2as_excl_bytes_val(kc: u32, d: u64, err: &mut SiftErrBuf) -> CSiftProjConst {
    let mut out = unsafe { core::mem::zeroed::<CSiftProjConst>() };
    if kc == 6 {
        out.s = d as usize as *const c_char;
        out.len = UUID_LEN;
        return out;
    }
    let mut dr = expr::F2AsDetoast {
        datum: d,
        ..Default::default()
    };
    if unsafe { sift_f2as_detoast(&mut dr, err) } == SiftStatus::Ok {
        out.s = dr.bytes.cast();
        out.len = dr.length;
    }
    out
}
#[derive(Debug)]
pub struct SiftR3PgProjKeyFillValsArgs<'a0> {
    pub sk: *const c_void,
    pub kc: u32,
    pub scale: c_int,
    pub arg: u32,
    pub st_num: u16,
    pub is_array: bool,
    pub out_pred: *mut CSiftProjPred,
    pub vals: *mut CSiftProjConst,
    pub cx: *mut HostMemCtx,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_r3_pg_proj_key_fill_vals(
    SiftR3PgProjKeyFillValsArgs {
        sk,
        kc,
        scale,
        arg,
        st_num,
        is_array,
        out_pred,
        vals,
        cx,
        err,
    }: SiftR3PgProjKeyFillValsArgs<'_>,
) -> bool {
    unsafe {
        let old = f2_mcxt_switch(cx);
        let sk_arg: u64 = (*sk.cast::<sift_pg_f2_scope::scope::unnest::run::abi::CScanKeyData>())
            .sk_argument as u64;
        let mut ok = false;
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
            if { sift_f2as_array_info(&mut ar, err) } == SiftStatus::Ok {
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
                    let ej = { *el.add(j) };
                    if kc == 3 {
                        let mut nr = expr::F2AsNumericBounds {
                            scale: scale,
                            datum: ej,
                            ..Default::default()
                        };
                        if { sift_f2as_numeric_bounds(&mut nr, err) } != SiftStatus::Ok || !nr.fits
                        {
                            good = false;
                        } else if nr.lower == nr.upper {
                            let mut c = { core::mem::zeroed::<CSiftProjConst>() };
                            c.i = nr.lower;
                            {
                                *vals.add(n) = c
                            };
                            n += 1;
                        }
                    } else if kc == 1 {
                        let mut c = { core::mem::zeroed::<CSiftProjConst>() };
                        c.i = f2as_excl_int_val(arg, ej);
                        {
                            *vals.add(n) = c
                        };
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
                            let mut c = { core::mem::zeroed::<CSiftProjConst>() };
                            c.f = v;
                            {
                                *vals.add(n) = c
                            };
                            n += 1;
                        }
                    } else {
                        let c = { f2as_excl_bytes_val(kc, ej, err) };
                        if crate::common::err_failed(err) {
                            good = false;
                            break;
                        }
                        {
                            *vals.add(n) = c
                        };
                        n += 1;
                    }
                }
                {
                    (*out_pred).nvals = n as c_int
                };
                ok = good && !crate::common::err_failed(err);
            }
        } else if kc == 3 {
            let mut nr = expr::F2AsNumericBounds {
                scale: scale,
                datum: sk_arg,
                ..Default::default()
            };
            if { sift_f2as_numeric_bounds(&mut nr, err) } == SiftStatus::Ok && nr.fits {
                let dn = nr.lower;
                let up = nr.upper;
                if st_num == 3 && dn != up {
                    {
                        (*out_pred).op = SPO_IN as u8;
                        (*out_pred).nvals = 0;
                    }
                } else {
                    {
                        (*vals).i = if matches!(st_num, 5 | 2 | 3) { dn } else { up };
                    }
                }
                ok = true;
            }
        } else if kc == 2 {
            let v = if arg == FLOAT4OID {
                f64::from(f32::from_bits(sk_arg as u32))
            } else {
                f64::from_bits(sk_arg)
            };
            let mut c = { core::mem::zeroed::<CSiftProjConst>() };
            c.f = v;
            {
                *vals = c
            };
            ok = true;
        } else if kc == 1 {
            let mut c = { core::mem::zeroed::<CSiftProjConst>() };
            c.i = f2as_excl_int_val(arg, sk_arg);
            {
                *vals = c
            };
            ok = true;
        } else {
            let c = { f2as_excl_bytes_val(kc, sk_arg, err) };
            if !crate::common::err_failed(err) {
                {
                    *vals = c
                };
                ok = true;
            }
        }
        let _ = { f2_mcxt_switch(old) };
        ok
    }
}
pub unsafe fn sift_r3_pg_preagg_probe_first_granule(
    heap: *mut HostRel,
    base: *mut u8,
    snap: *mut sift_abi::HostSnap,
    probe_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let cur_cx = { f2_cur_mcxt() };
        let scratch = { f2_mcxt_create(0, cur_cx, c"sift preagg probe", err) };
        if crate::common::err_failed(err) {
            return;
        }
        let old = { f2_mcxt_switch(scratch) };
        let mut pgr_ptr3 = core::ptr::null_mut();
        let _ = {
            scan::sift_pg_f2scan_plan_cache_get(base.cast(), scratch.cast(), &raw mut pgr_ptr3, err)
        };
        let mut plan: *const c_void = pgr_ptr3.cast();
        let mut store: *mut c_void = ptr::null_mut();
        if heap == base.cast() && !plan.is_null() && !crate::common::err_failed(err) {
            let mut sr_ptr1 = core::ptr::null_mut();
            let _ = { scan::sift_pg_f2scan_f2_store_open(base.cast(), &raw mut sr_ptr1, err) };
            store = sr_ptr1.cast();
            let mut svr_ptr3 = core::ptr::null_mut();
            let _ = {
                scan::sift_pg_f2scan_f2_slab_view(
                    base.cast(),
                    store.cast(),
                    scratch.cast(),
                    &raw mut svr_ptr3,
                    (plan.cast_mut()).cast(),
                    true,
                    err,
                )
            };
            plan = svr_ptr3.cast();
        }
        let mut desc: *const CSiftPartDesc = ptr::null();
        let mut part_id = SIFT_PART_ID_ANY;
        if !plan.is_null() && !crate::common::err_failed(err) {
            let mut host = MaybeUninit::<CSiftAggProjHost>::zeroed();
            {
                (*host.as_mut_ptr()).heap = if heap != base.cast() {
                    heap
                } else {
                    ptr::null_mut()
                };
                (*host.as_mut_ptr()).rel = base.cast();
                (*host.as_mut_ptr()).snap = snap;
            }
            let mut parts = MaybeUninit::<crate::proj::ctx_key::CSiftAggBaseParts>::zeroed();
            {
                crate::proj::host::sift_r3_pg_host_base_build(
                    host.as_ptr().cast(),
                    &mut plan,
                    false,
                    parts.as_mut_ptr().cast(),
                    err,
                );
            }
            if !crate::common::err_failed(err) {
                let pr = { parts.assume_init() };
                for p in 0..pr.n.max(0) as usize {
                    let d = { pr.part.add(p) };
                    if { (*d).ngranules } > 0 {
                        if desc.is_null() || ({ (*desc).level } == 0 && { (*d).level } > 0) {
                            desc = d;
                            part_id = *pr.part_id.add(p);
                        }
                        if { (*desc).level } > 0 {
                            break;
                        }
                    }
                }
            }
        }
        if !desc.is_null() && !crate::common::err_failed(err) {
            if heap == base.cast() && store.is_null() {
                let mut sr_ptr1 = core::ptr::null_mut();
                let _ = { scan::sift_pg_f2scan_f2_store_open(base.cast(), &raw mut sr_ptr1, err) };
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
                (desc.cast_mut()).cast(),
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
            let mut offer: crate::preagg::elem_month::CSiftF2GranOffer = core::mem::zeroed();
            {
                offer.rel = base.cast();
                offer.part = part.cast();
                offer.desc = desc.cast();
                offer.schema = schema.cast();
                offer.g = 0u32;
                offer.gd = dir;
                offer.snap = snap;
                offer.vis = SIFT_GVIS_SETTLED;
                let _ = f2_mcxt_switch(old);
            }
            if !crate::common::err_failed(err) {
                let mut fr = expr::F2AsConsume {
                    callback: probe_fn.cast_mut().cast(),
                    context: arg.cast(),
                    row: (&raw mut offer).cast(),
                };
                let _ = sift_f2as_consume(&mut fr, err);
            }
        } else {
            let _ = { f2_mcxt_switch(old) };
        }
        {
            sift_f2as_pg_mcxt_delete(scratch, err)
        };
    }
}
