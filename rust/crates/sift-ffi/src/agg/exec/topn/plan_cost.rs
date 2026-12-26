//! Top-N planner hooks, costing, offset pushdown, and spec pack/unpack
//! (replaces Part 1 of `src/host_pg/agg_exec_topn_plan.c`).

use crate::r3_apv_ffi::vexpr_plan_ffi::CSiftAggInput;
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_vec::VEC_LEN;

use crate::agg::exec::abi::misc::sift_agg_forced;
use crate::agg::exec::abi::spec::CSiftAggSpec;
use crate::agg::exec::consts::INT8OID;
use crate::agg::exec::group::topk::CSiftAggTopKItem;
use crate::guard::run_ffi;
use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_attno;

use crate::agg::exec::abi::{
    par::{
        AGG_REFUSE_COST, AGG_REFUSE_NO_SOURCE, PG_COERCE_EXPLICIT_CALL, PG_F_INT8SMALLER,
        PG_UPPERREL_FINAL, PG_UPPERREL_ORDERED, PWT_TAG_CONST, PWT_TAG_CUSTOMPATH,
        PWT_TAG_LIMITPATH, PWT_TAG_PROJECTIONPATH, SIFT_TOURN_MAX_K,
    },
    win_topn::{CSiftAggTopNSpec, CSiftTournKey},
};
use crate::agg::exec::par::path::sift_agg_par_rows_serial_why;
use crate::{
    agg::{
        exec::{
            abi::pg_leaves::{
                alloc_null_safe_cstr, c_try, cpu_operator_cost, cpu_tuple_cost, cstr_from_ptr,
                fast, get_attavgwidth, get_sortgrouplist_exprs, get_typavgwidth, lappend,
                lappend_int, lcons, list_copy_tail, list_len, list_nth_i32, list_nth_ptr,
                makeBoolConst, makeConst, makeFuncExpr, makeString, methods_ptr, node_fields,
                node_tag, p_u64, palloc0, plan_op, pwt_pg_entry, sift_agg_arm_priced,
                sift_agg_arm_refused_by, sift_agg_arm_used, sift_agg_refuse, u64_p,
            },
            gpu::query_api::sift_agg_gpu_topn_forced,
            vexpr::host::sift_agg_col_order_ok,
        },
        plan::pb::exports::part2::{
            sift_agg_base_lead_att, sift_agg_clause_prune, sift_agg_var_clustered,
        },
    },
    agg_core::plan::pb::{
        cost_scan::sift_agg_topk_offset_cost, exports::sift_agg_normal_cost,
        read::sift_agg_fetch_cost,
    },
    agg_plan_pl_rest_ffi::{
        path_build::{sift_agg_add_path, sift_agg_plan_scan, sift_agg_stage_target},
        plan_core::sift_agg_group_methods,
    },
    ile::{
        host_spec::{sift_agg_spec_pack, sift_agg_spec_unpack},
        keys_src::{
            sift_agg_base_rel_ok, sift_agg_rel_sources_alloc, sift_agg_source_scan_price,
            sift_agg_source_usable,
        },
        safety_pred::{agg_node_alone, agg_node_has_param},
        util::{sift_agg_rel_ordered, sift_agg_rel_sorted_by},
    },
    pg::externs::work_mem,
    sys::crt::host::store_host::{sift_store_ops_for_oid, sift_store_order_ops},
};

use crate::agg::exec::topn::plan::*;

unsafe fn leading_key_clustered(p: &TopNPlan) -> Result<f64, SiftError> {
    let att = i32::from(p.spec.key[0].attno);
    // SAFETY: checks sorted_by or falls back to `sift_agg_var_clustered`.
    unsafe {
        if c_try(|| sift_agg_col_order_ok(p.spec.key[0].typid, p.spec.collation[0], true))?
            && c_try(|| {
                sift_agg_rel_sorted_by(p.spec.indexoid, p.spec.is_table, &raw const att, 1)
            })?
        {
            return Ok(1.0);
        }
        c_try(|| sift_agg_var_clustered(p.root, p.lead, 0))
    }
}

unsafe fn keyexprs(spec: &CSiftAggTopNSpec) -> Result<*mut c_void, SiftError> {
    let mut l: *mut c_void = ptr::null_mut();
    for k in 0..(spec.nkeys as usize) {
        if !spec.keyexpr[k].is_null() {
            // SAFETY: `lappend` runs under `c_try`.
            l = unsafe { c_try(|| lappend(l, spec.keyexpr[k]))? };
        }
    }
    Ok(l)
}

unsafe fn index_walk_rows(p: &TopNPlan, k: f64, allow_quals: bool) -> Result<f64, SiftError> {
    // SAFETY: queries `order->walk_rows` if available.
    unsafe {
        let order = if p.spec.is_table {
            ptr::null()
        } else {
            sift_store_order_ops(p.spec.indexoid, false)
                .cast::<crate::agg::exec::abi::win_topn::CSiftOrderOps>()
        };
        if order.is_null()
            || (*order).walk_rows.is_none()
            || !keyexprs(&p.spec)?.is_null()
            || (!allow_quals && !p.quals.is_null())
            || k <= 0.0
            || k > (SIFT_TOURN_MAX_K as f64)
            || p.spec.with_ties
        {
            return Ok(-1.0);
        }
        let rf = node_fields(17, p.rel)?;
        let sel = if allow_quals && !p.quals.is_null() {
            (f64::from_bits(rf[5]) / f64::from_bits(rf[6]).max(1.0)).max(1e-9)
        } else {
            1.0
        };
        let mut walk: CSiftAggSpec = core::mem::zeroed();
        walk.relid = p.spec.indexoid;
        walk.rows = true;
        walk.nkeys = p.spec.nkeys;
        walk.key = p.spec.key.as_ptr() as *mut _;
        walk.topk = k as u32;
        walk.ntopk = p.spec.nkeys;
        walk.topk_item[0] = CSiftAggTopKItem {
            pos: 0,
            sortop: p.spec.sortop[0],
            collid: p.spec.collation[0],
            nulls_first: p.spec.order[0].nulls_first,
        };
        let wf = (*order).walk_rows.unwrap_or_else(|| unreachable!());
        c_try(|| wf(&raw const walk, sel))
    }
}

unsafe fn index_total(p: &TopNPlan, k: f64, page: f64) -> Result<f64, SiftError> {
    // SAFETY: computes tournament path cost matching `index_total`.
    unsafe {
        let rf = node_fields(17, p.rel)?;
        let rel_rows = f64::from_bits(rf[5]);
        let rel_tups = f64::from_bits(rf[6]);
        let bri: *mut c_void = u64_p(rf[7]);
        let sel = (rel_rows / rel_tups.max(1.0)).max(1e-9);
        let ordered = sift_agg_topn_leading_key_ordered(&raw const p.spec);
        let clustered = leading_key_clustered(p)?;
        let walked = index_walk_rows(p, k, false)?;
        let read = clustered * rel_tups.min(k / sel + 4.0 * (VEC_LEN as f64))
            + (1.0 - clustered) * rel_tups;
        let rtf = node_fields(19, p.root)?;
        let qf = node_fields(20, u64_p(rtf[0]))?;
        let sort_exprs = c_try(|| get_sortgrouplist_exprs(u64_p(qf[3]), u64_p(qf[2])))?;
        let has_param = !p.quals.is_null() && c_try(|| agg_node_has_param(p.quals))?;
        let ops = sift_store_ops_for_oid(p.spec.indexoid, p.spec.is_table)
            .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>();
        let defers_secondary =
            !p.spec.is_table && !ops.is_null() && cstr_from_ptr((*ops).name) == "f2";
        let mut keys_cost = if has_param {
            1.0
        } else {
            f64::from(p.spec.nkeys)
        };
        if !has_param && defers_secondary && p.spec.nkeys > 1 && !p.lead.is_null() {
            let vd = plan_op(3, &[p_u64(p.root), p_u64(p.lead)])?;
            let nd = f64::from_bits(vd[1]);
            if vd[0] == 0 && nd > 1.0 {
                keys_cost =
                    1.0 + f64::from(p.spec.nkeys - 1) * ((rel_tups / nd) / k.max(1.0)).min(1.0);
            }
        }
        let prune = if has_param {
            let lead =
                c_try(|| sift_agg_base_lead_att(p.spec.indexoid, p.spec.is_table, (*p.src).ix))?;
            c_try(|| sift_agg_clause_prune(p.root, bri, lead))?
        } else {
            1.0
        };
        let sp = plan_op(
            12,
            &[
                0,
                p_u64(p.root),
                p_u64(p.rel),
                p_u64(sort_exprs),
                p_u64(p.src),
            ],
        )?;
        let open = f64::from_bits(sp[0]);
        let scan = f64::from_bits(sp[1]);
        if walked >= 0.0 {
            return Ok(open
                + (sift_agg_fetch_cost(false) + cpu_operator_cost) * walked.min(rel_tups)
                + cpu_tuple_cost * k);
        }
        if !p.spec.is_table
            && !p.spec.with_ties
            && !ordered
            && c_try(|| sift_agg_gpu_topn_forced((&raw const p.spec).cast()))?
        {
            return Ok(open + cpu_tuple_cost * k);
        }
        let off_cost =
            sift_agg_topk_offset_cost(if ordered { k.min(rel_rows) } else { rel_rows }, k, page);
        Ok(open
            + (scan - open) * read / rel_tups.max(1.0)
            + (cpu_tuple_cost + sift_agg_fetch_cost(p.spec.is_table)) * k
            + cpu_operator_cost * read * prune * (keys_cost + f64::from(list_len(p.quals)))
            + off_cost)
    }
}

unsafe fn rows_total(p: &TopNPlan, k: f64, page: f64) -> Result<f64, SiftError> {
    // SAFETY: computes blocksort fallback Top-N path cost.
    unsafe {
        let rf = node_fields(17, p.rel)?;
        let rel_rows = f64::from_bits(rf[5]);
        let rel_tups = f64::from_bits(rf[6]);
        let fetch = sift_agg_fetch_cost(p.spec.is_table);
        let payload = list_len(p.scan_tlist) > p.spec.nkeys;
        let rte = plan_op(2, &[p_u64(p.root), 0, rf[0], 0])?;
        let relid = rte[0] as u32;
        let mut width = 0i32;
        for i in 0..(p.spec.nkeys as usize) {
            let avg = if !p.spec.keyexpr[i].is_null() {
                0
            } else {
                let att =
                    sift_agg_input_attno((&raw const p.inp).cast(), i32::from(p.spec.key[i].attno));
                c_try(|| get_attavgwidth(relid, att as i16))?
            };
            width += if avg > 0 {
                avg
            } else {
                c_try(|| get_typavgwidth(p.spec.key[i].typid, -1))?
            };
        }
        let kexprs = keyexprs(&p.spec)?;
        let keys_pt = f64::from_bits(plan_op(4, &[p_u64(kexprs), p_u64(p.root)])?[0]);
        let mut open = 0.0f64;
        let mut scan = 0.0f64;
        c_try(|| {
            sift_agg_source_scan_price(p.root, p.rel, p.src, 0, &raw mut open, &raw mut scan)
        })?;
        let in_cost = scan
            + (fetch + keys_pt) * rel_rows
            + cpu_operator_cost * rel_tups * f64::from(list_len(p.quals));
        let sort_w = width + if payload { size_of::<u64>() as i32 } else { 0 };
        let sort_lim = if p.spec.with_ties { -1.0 } else { k };
        let sr = plan_op(
            12,
            &[
                1,
                p_u64(p.root),
                in_cost.to_bits(),
                rel_rows.to_bits(),
                i64::from(sort_w) as u64,
                i64::from(work_mem) as u64,
                sort_lim.to_bits(),
            ],
        )?;
        let st = f64::from_bits(sr[0]);
        let tot = f64::from_bits(sr[1]);
        Ok(st
            + (tot - st) * k.min(rel_rows) / rel_rows
            + (cpu_tuple_cost + if payload { fetch } else { 0.0 }) * page)
    }
}

unsafe fn topn_spec_pack(s: *const CSiftAggTopNSpec) -> Result<*mut c_void, SiftError> {
    // SAFETY: packs `SiftAggTopNSpec` into 2-element PG `List`.
    unsafe {
        let sp = &*s;
        let mut l: *mut c_void = ptr::null_mut();
        for v in [
            sp.indexoid as i32,
            sp.rti as i32,
            sp.nkeys,
            i32::from(sp.is_table),
        ] {
            l = c_try(|| lappend_int(l, v))?;
        }
        let mut exprs: *mut c_void = ptr::null_mut();
        for i in 0..(sp.nkeys as usize) {
            let ord_bits = i32::from(sp.order[i].desc) | (i32::from(sp.order[i].nulls_first) << 1);
            for v in [
                i32::from(sp.key[i].attno),
                sp.key[i].typid as i32,
                i32::from(sp.key[i].scale),
                ord_bits,
                sp.sortop[i] as i32,
                sp.collation[i] as i32,
            ] {
                l = c_try(|| lappend_int(l, v))?;
            }
            exprs = c_try(|| lappend(exprs, sp.keyexpr[i]))?;
        }
        let ties_n = c_try(|| makeBoolConst(sp.with_ties, false))?;
        let ser_n = if !sp.serial_because.is_null() {
            let cs = alloc_null_safe_cstr(cstr_from_ptr(sp.serial_because))?;
            c_try(|| makeString(cs))?
        } else {
            ptr::null_mut()
        };
        let skip_n = c_try(|| makeBoolConst(sp.skips_offset, false))?;
        let mut rest: *mut c_void = ptr::null_mut();
        for item in [sp.limit, sp.offset, ties_n, sp.desc, ser_n, skip_n, exprs] {
            rest = c_try(|| lappend(rest, item))?;
        }
        c_try(|| lappend(lappend(ptr::null_mut(), l), rest))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_topn_spec_unpack(l: *const c_void) -> *mut CSiftAggTopNSpec {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let ints = list_nth_ptr(l, 0);
            let rest = list_nth_ptr(l, 1);
            let exprs = list_nth_ptr(rest, 6);
            let s = palloc0(size_of::<CSiftAggTopNSpec>())?.cast::<CSiftAggTopNSpec>();
            (*s).indexoid = list_nth_i32(ints, 0) as u32;
            (*s).rti = list_nth_i32(ints, 1) as u32;
            (*s).nkeys = list_nth_i32(ints, 2);
            (*s).is_table = list_nth_i32(ints, 3) != 0;
            for i in 0..((*s).nkeys as usize) {
                let at = 4 + 6 * (i as i32);
                (*s).key[i].attno = list_nth_i32(ints, at);
                (*s).key[i].typid = list_nth_i32(ints, at + 1) as u32;
                (*s).key[i].scale = list_nth_i32(ints, at + 2);
                let ob = list_nth_i32(ints, at + 3);
                (*s).order[i] = CSiftTournKey {
                    desc: (ob & 1) != 0,
                    nulls_first: ((ob >> 1) & 1) != 0,
                };
                (*s).sortop[i] = list_nth_i32(ints, at + 4) as u32;
                (*s).collation[i] = list_nth_i32(ints, at + 5) as u32;
                (*s).keyexpr[i] = list_nth_ptr(exprs, i as i32);
            }
            (*s).limit = list_nth_ptr(rest, 0);
            (*s).offset = list_nth_ptr(rest, 1);
            (*s).with_ties = (node_fields(1, list_nth_ptr(rest, 2))?[2] & 0xff) != 0;
            (*s).desc = list_nth_ptr(rest, 3);
            let ser = list_nth_ptr(rest, 4);
            (*s).serial_because = if !ser.is_null() {
                u64_p(fast(13, p_u64(ser), 0, 0))
            } else {
                ptr::null()
            };
            (*s).skips_offset = (node_fields(1, list_nth_ptr(rest, 5))?[2] & 0xff) != 0;
            Ok(s)
        })
    }
}

unsafe fn topn_add_path(p: &mut TopNPlan) -> Result<(), SiftError> {
    // SAFETY: prices and registers Sift Top-N CustomPath.
    unsafe {
        let rf = node_fields(17, p.rel)?;
        let rel_rows = f64::from_bits(rf[5]);
        let k = plan_rows(p.spec.limit, p.spec.offset)?;
        let limit = plan_rows(p.spec.limit, ptr::null())?;
        let page = if p.spec.with_ties {
            k.min(rel_rows)
        } else {
            limit.min((rel_rows - (k - limit)).max(0.0))
        };
        let tournament =
            k <= (SIFT_TOURN_MAX_K as f64) && sift_agg_topn_tournament_keys_ok(&raw const p.spec);
        let total = if tournament {
            index_total(p, k, limit)?
        } else {
            rows_total(p, k, page)?
        };
        let emit = if tournament { k.min(rel_rows) } else { page };
        let norm = c_try(|| sift_agg_normal_cost(p.out, k))?;
        c_try(|| {
            sift_agg_arm_priced(c"topn".as_ptr(), total, norm);
            sift_agg_arm_refused_by(
                c"topn".as_ptr(),
                AGG_REFUSE_COST as u32,
                c"the normal plan with the LIMIT reads fewer rows".as_ptr(),
            );
        })?;
        let packed = topn_spec_pack(&raw const p.spec)?;
        let priv_ = c_try(|| {
            lappend(
                lappend(lappend(ptr::null_mut(), packed), p.scan_tlist),
                p.quals,
            )
        })?;
        let sort_pk: *mut c_void = u64_p(node_fields(19, p.root)?[5]);
        let mth = methods_ptr(2);
        let st = sift_agg_forced(total - cpu_tuple_cost * emit);
        let tot = sift_agg_forced(total);
        c_try(|| {
            sift_agg_add_path(
                p.out,
                mth,
                st,
                tot,
                k.min(rel_rows),
                sort_pk,
                priv_,
                ptr::null_mut(),
            )
        })
    }
}

unsafe fn topn_under(mut p: *mut c_void) -> Result<*mut c_void, SiftError> {
    if node_tag(p) == PWT_TAG_PROJECTIONPATH {
        p = u64_p(node_fields(16, p)?[3]);
    }
    if node_tag(p) != PWT_TAG_CUSTOMPATH {
        return Ok(ptr::null_mut());
    }
    let mth: *const c_void = u64_p(node_fields(16, p)?[3]);
    // SAFETY: `sift_agg_group_methods` is infallible.
    let grp_mth = unsafe { sift_agg_group_methods() };
    Ok(if ptr::eq(mth, methods_ptr(2)) || ptr::eq(mth, grp_mth) {
        p
    } else {
        ptr::null_mut()
    })
}

unsafe fn offset_spec(cp: *const c_void, offset: *mut c_void) -> Result<*mut c_void, SiftError> {
    let pe = node_fields(16, cp)?;
    let mth: *const c_void = u64_p(pe[3]);
    let priv_: *const c_void = u64_p(pe[5]);
    // SAFETY: unpacks and updates `skips_offset` or `rows->skip`.
    unsafe {
        if ptr::eq(mth, methods_ptr(2)) {
            let topn = c_try(|| sift_agg_topn_spec_unpack(list_nth_ptr(priv_, 0)))?;
            (*topn).skips_offset = true;
            return if (*topn).with_ties {
                Ok(ptr::null_mut())
            } else {
                topn_spec_pack(topn)
            };
        }
        let rows = c_try(|| sift_agg_spec_unpack(list_nth_ptr(priv_, 0), ptr::null_mut()))?;
        (*rows).skip = offset;
        if (*rows).rows {
            c_try(|| sift_agg_spec_pack(rows))
        } else {
            Ok(ptr::null_mut())
        }
    }
}

unsafe fn push_offsets(final_rel: *mut c_void) -> Result<(), SiftError> {
    let plist: *const c_void = u64_p(node_fields(18, final_rel)?[2]);
    let n = list_len(plist);
    // SAFETY: pushes standalone OFFSET into underlying Top-N CustomPath.
    unsafe {
        for i in 0..n {
            let path = list_nth_ptr(plist, i);
            if node_tag(path) != PWT_TAG_LIMITPATH {
                continue;
            }
            let le = node_fields(16, path)?;
            let sub: *mut c_void = u64_p(le[3]);
            let loff: *mut c_void = u64_p(le[4]);
            if loff.is_null() || !c_try(|| agg_node_alone(loff))? {
                continue;
            }
            let cp = topn_under(sub)?;
            if cp.is_null() {
                continue;
            }
            let spec = offset_spec(cp, loff)?;
            if spec.is_null() {
                continue;
            }
            let pushed: *mut c_void = u64_p(plan_op(5, &[1, p_u64(cp)])?[0]);
            let cp_priv: *const c_void = u64_p(node_fields(16, cp)?[5]);
            let new_priv = c_try(|| lcons(spec, list_copy_tail(cp_priv, 1)))?;
            let zero_c =
                c_try(|| makeConst(INT8OID, -1, 0, size_of::<i64>() as i32, 0, false, true))?;
            let args = c_try(|| lappend(lappend(ptr::null_mut(), loff), zero_c))?;
            let clamped = c_try(|| {
                makeFuncExpr(
                    PG_F_INT8SMALLER,
                    INT8OID,
                    args,
                    0,
                    0,
                    PG_COERCE_EXPLICIT_CALL as u32,
                )
            })?;
            let _ = plan_op(
                5,
                &[
                    4,
                    p_u64(path),
                    p_u64(pushed),
                    p_u64(new_priv),
                    p_u64(clamped),
                ],
            )?;
        }
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_topn_upper_paths(
    root: *mut c_void,
    stage: c_int,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    _extra: *mut c_void,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if stage == PG_UPPERREL_FINAL {
                push_offsets(output_rel)?;
            }
            let mut shape: CSiftAggTopNSpec = core::mem::zeroed();
            if stage != PG_UPPERREL_ORDERED
                || !c_try(|| sift_agg_base_rel_ok(root, input_rel))?
                || !shape_ok(root, &raw mut shape)?
            {
                return Ok(());
            }
            let rtf = node_fields(19, root)?;
            let irf = node_fields(17, input_rel)?;
            let in_rows = f64::from_bits(irf[5]);
            if rtf[2] != 0
                && node_tag(shape.limit) == PWT_TAG_CONST
                && plan_rows(shape.limit, ptr::null())? >= in_rows
                && plan_rows(shape.limit, shape.offset)? > (SIFT_TOURN_MAX_K as f64)
            {
                return Ok(());
            }
            c_try(|| sift_agg_stage_target(root, stage as u32, output_rel))?;
            let mut nsrc = 0i32;
            let srcs = c_try(|| sift_agg_rel_sources_alloc(root, input_rel, &raw mut nsrc))?;
            if nsrc == 0 {
                c_try(|| {
                    sift_agg_refuse(
                        c"topn".as_ptr(),
                        AGG_REFUSE_NO_SOURCE,
                        ptr::null(),
                        0.0,
                        -1.0,
                    );
                })?;
            }
            let qf = node_fields(20, u64_p(rtf[0]))?;
            let nsort = list_len(u64_p(qf[3]));
            for i in 0..(nsrc as usize) {
                let s = srcs.add(i);
                if !c_try(|| sift_agg_source_usable(s))?
                    || (!(*s).is_table && !c_try(|| sift_agg_rel_ordered((*s).reloid, false))?)
                {
                    continue;
                }
                let mut p = TopNPlan {
                    root,
                    rel: input_rel,
                    out: output_rel,
                    src: s.cast(),
                    spec: shape,
                    inp: (&raw const (*s).input).cast::<CSiftAggInput>().read(),
                    scan_tlist: ptr::null_mut(),
                    quals: ptr::null_mut(),
                    lead: ptr::null_mut(),
                };
                p.spec.indexoid = (*s).reloid;
                p.spec.is_table = (*s).is_table;
                p.spec.rti = irf[0] as u32;
                if compile_keys(&mut p)?
                    && compile_outputs(&mut p)?
                    && compile_quals(&mut p)?
                    && (p.spec.is_table
                        || p.spec.collation[0] == 0
                        || index_walk_rows(&p, plan_rows(p.spec.limit, p.spec.offset)?, true)?
                            < 0.0)
                {
                    p.spec.desc = c_try(|| sift_agg_topn_desc(root, nsort))?;
                    p.spec.serial_because =
                        c_try(|| sift_agg_par_rows_serial_why(root, input_rel, false))?;
                    topn_add_path(&mut p)?;
                }
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_topn_plan_path(
    root: *mut c_void,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    _clauses: *mut c_void,
    _custom_plans: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        run_ffi(err, || {
            let priv_: *const c_void = u64_p(node_fields(16, best)?[5]);
            let spec = c_try(|| sift_agg_topn_spec_unpack(list_nth_ptr(priv_, 0)))?;
            let qlevel = node_fields(19, root)?[4] as i32;
            c_try(|| sift_agg_arm_used(qlevel, c"topn".as_ptr()))?;
            let exprs = c_try(|| {
                lappend(
                    lappend(lappend(ptr::null_mut(), (*spec).limit), (*spec).offset),
                    list_nth_ptr(priv_, 2),
                )
            })?;
            let mth = methods_ptr(3);
            *out = c_try(|| sift_agg_plan_scan(root, best, tlist, mth, (*spec).indexoid, exprs))?;
            Ok(())
        })
    }
}

#[allow(dead_code)]
fn _keep_cstr(_: &CStr) {}
