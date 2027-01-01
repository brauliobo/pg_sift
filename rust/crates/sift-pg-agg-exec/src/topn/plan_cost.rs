use crate::abi::misc::sift_agg_forced;
use crate::abi::par::{
    AGG_REFUSE_COST, AGG_REFUSE_NO_SOURCE, PG_COERCE_EXPLICIT_CALL, PG_F_INT8SMALLER, PG_UPPERREL_FINAL,
    PG_UPPERREL_ORDERED, PWT_TAG_CONST, PWT_TAG_CUSTOMPATH, PWT_TAG_LIMITPATH, PWT_TAG_PROJECTIONPATH,
    SIFT_TOURN_MAX_K,
};
use crate::abi::pg_leaves::{
    alloc_null_safe_cstr, c_try, cpu_operator_cost, cpu_tuple_cost, get_attavgwidth, get_sortgrouplist_exprs,
    get_typavgwidth, lappend, lappend_int, lcons, list_copy_tail, list_iter_int, list_iter_ptr, list_len, list_nth_i32,
    list_nth_ptr, makeBoolConst, makeConst, makeFuncExpr, makeString, node_fields, node_tag, palloc0, plan_distinct,
    plan_rte, plan_sort_cost, plan_source_cost, pwt_pg_entry, sift_agg_arm_priced, sift_agg_arm_refused_by,
    sift_agg_refuse, sift_plan_copy, sift_plan_limit, sift_plan_qual_cost, u64_p,
};
use crate::abi::spec::CSiftAggSpec;
use crate::abi::win_topn::{CSiftAggTopNSpec, CSiftTournKey};
use crate::consts::INT8OID;
use crate::gpu::query_api::sift_agg_gpu_topn_forced;
use crate::group::topk::CSiftAggTopKItem;
use crate::host::sift_agg_input_attno;
use crate::host::{
    agg_node_alone, agg_node_has_param, sift_agg_add_path, sift_agg_base_lead_att, sift_agg_base_rel_ok,
    sift_agg_clause_prune, sift_agg_fetch_cost, sift_agg_group_methods, sift_agg_normal_cost, sift_agg_rel_ordered,
    sift_agg_rel_sorted_by, sift_agg_rel_sources_alloc, sift_agg_source_scan_price, sift_agg_source_usable,
    sift_agg_spec_pack, sift_agg_spec_unpack, sift_agg_stage_target, sift_agg_topk_offset_cost, sift_agg_var_clustered,
    sift_store_ops_for_oid, sift_store_order_ops,
};
use crate::par::path_add::rows_serial_why;
use crate::pg::externs::work_mem;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::topn::node::sift_agg_topn_path_methods;
use crate::topn::plan::*;
use crate::vexpr::host::col_order_ok;
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgList};
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::planner::live;
use sift_pg_base::zero::FromZeros;
use sift_vec::VEC_LEN;
fn leading_key_clustered(p: &TopNPlan<'_>) -> Result<f64, SiftError> {
    let att = i32::from(p.spec.key[0].attno);
    unsafe {
        if col_order_ok(p.spec.key[0].typid, p.spec.collation[0], true)?
            && c_try(|| sift_agg_rel_sorted_by(p.spec.indexoid, p.spec.is_table, &raw const att, 1))?
        {
            return Ok(1.0);
        }
        c_try(|| {
            sift_agg_var_clustered(p.root.as_ptr().cast(), p.lead.map_or(ptr::null_mut(), |v| v.as_ptr().cast()), 0)
        })
    }
}
fn keyexprs(spec: &CSiftAggTopNSpec) -> Result<*mut u8, SiftError> {
    let mut l: *mut u8 = ptr::null_mut();
    for k in 0..(spec.nkeys as usize) {
        if !spec.keyexpr[k].is_null() {
            l = unsafe { c_try(|| lappend(l.cast(), spec.keyexpr[k]))?.cast() };
        }
    }
    Ok(l)
}
fn index_walk_rows(p: &TopNPlan<'_>, k: f64, allow_quals: bool) -> Result<f64, SiftError> {
    unsafe {
        let order = if p.spec.is_table {
            ptr::null()
        } else {
            sift_store_order_ops(p.spec.indexoid, false).cast::<crate::abi::win_topn::CSiftOrderOps>()
        };
        if order.is_null()
            || (*order).walk_rows.is_none()
            || !keyexprs(&p.spec)?.is_null()
            || (!allow_quals && !p.quals.is_empty())
            || k <= 0.0
            || k > (SIFT_TOURN_MAX_K as f64)
            || p.spec.with_ties
        {
            return Ok(-1.0);
        }
        let rf = node_fields::relation(p.rel);
        let sel = if allow_quals && !p.quals.is_empty() {
            (f64::from_bits(rf[5]) / f64::from_bits(rf[6]).max(1.0)).max(1e-9)
        } else {
            1.0
        };
        let mut walk: CSiftAggSpec = FromZeros::new_zeroed();
        walk.relid = p.spec.indexoid;
        walk.rows = true;
        walk.keys = sift_pg_base::abi::counted::BorrowedCountedArray::from_slice(&p.spec.key[..p.spec.nkeys as usize])?
            .into_raw();
        walk.topk = k as u32;
        walk.ntopk = p.spec.nkeys;
        walk.topk_item[0] = CSiftAggTopKItem {
            pos: 0,
            sortop: p.spec.sortop[0],
            collid: p.spec.collation[0],
            nulls_first: p.spec.order[0].nulls_first,
        };
        let wf = sift_pg_base::guard::require_cb((*order).walk_rows, "walk_rows")?;
        c_try(|| wf(&raw const walk, sel))
    }
}
fn index_total(p: &TopNPlan<'_>, k: f64, page: f64) -> Result<f64, SiftError> {
    unsafe {
        let rf = node_fields::relation(p.rel);
        let rel_rows = f64::from_bits(rf[5]);
        let rel_tups = f64::from_bits(rf[6]);
        let bri: *mut u8 = u64_p(rf[7]);
        let sel = (rel_rows / rel_tups.max(1.0)).max(1e-9);
        let ordered = leading_key_ordered(&p.spec)?;
        let clustered = leading_key_clustered(p)?;
        let walked = index_walk_rows(p, k, false)?;
        let read = clustered * rel_tups.min(k / sel + 4.0 * (VEC_LEN as f64)) + (1.0 - clustered) * rel_tups;
        let rtf = node_fields::root(p.root);
        let qf = node_fields::query_properties(live(u64_p::<u8>(rtf[0]))?);
        let sort_exprs = c_try(|| get_sortgrouplist_exprs(u64_p(qf[3]), u64_p(qf[2])))?;
        let has_param = !p.quals.is_empty() && c_try(|| agg_node_has_param(p.quals.as_ptr().cast()))?;
        let ops =
            sift_store_ops_for_oid(p.spec.indexoid, p.spec.is_table).cast::<crate::abi::win_topn::CSiftStoreOps>();
        let defers_secondary = !p.spec.is_table && !ops.is_null() && cstr_or_empty((*ops).name) == "f2";
        let mut keys_cost = if has_param { 1.0 } else { f64::from(p.spec.nkeys) };
        if !has_param
            && defers_secondary
            && p.spec.nkeys > 1
            && let Some(lead) = p.lead
        {
            let vd = plan_distinct(&*p.root.as_ptr().cast(), &*lead.as_ptr().cast())?;
            let nd = f64::from_bits(vd[1]);
            if vd[0] == 0 && nd > 1.0 {
                keys_cost = 1.0 + f64::from(p.spec.nkeys - 1) * ((rel_tups / nd) / k.max(1.0)).min(1.0);
            }
        }
        let prune = if has_param {
            let lead = c_try(|| sift_agg_base_lead_att(p.spec.indexoid, p.spec.is_table, p.src.ix))?;
            c_try(|| sift_agg_clause_prune(p.root.as_ptr().cast(), bri.cast(), lead))?
        } else {
            1.0
        };
        let sp = plan_source_cost(
            &*p.root.as_ptr().cast(),
            &*p.rel.as_ptr().cast(),
            sort_exprs.cast::<PgList>().as_ref(),
            &*ptr::from_ref(p.src).cast(),
        )?;
        let open = f64::from_bits(sp[0]);
        let scan = f64::from_bits(sp[1]);
        if walked >= 0.0 {
            return Ok(open
                + (sift_agg_fetch_cost(false) + cpu_operator_cost) * walked.min(rel_tups)
                + cpu_tuple_cost * k);
        }
        if !p.spec.is_table && !p.spec.with_ties && !ordered && sift_agg_gpu_topn_forced(&p.spec) {
            return Ok(open + cpu_tuple_cost * k);
        }
        let off_cost = sift_agg_topk_offset_cost(if ordered { k.min(rel_rows) } else { rel_rows }, k, page);
        Ok(open
            + (scan - open) * read / rel_tups.max(1.0)
            + (cpu_tuple_cost + sift_agg_fetch_cost(p.spec.is_table)) * k
            + cpu_operator_cost * read * prune * (keys_cost + p.quals.len() as f64)
            + off_cost)
    }
}
fn rows_total(p: &TopNPlan<'_>, k: f64, page: f64) -> Result<f64, SiftError> {
    unsafe {
        let rf = node_fields::relation(p.rel);
        let rel_rows = f64::from_bits(rf[5]);
        let rel_tups = f64::from_bits(rf[6]);
        let fetch = sift_agg_fetch_cost(p.spec.is_table);
        let payload = p.scan_tlist.len() > p.spec.nkeys as usize;
        let rte = plan_rte(Some(&*p.root.as_ptr().cast()), None, rf[0] as u32, 0)?;
        let relid = rte[0] as u32;
        let mut width = 0i32;
        for i in 0..(p.spec.nkeys as usize) {
            let avg = if !p.spec.keyexpr[i].is_null() {
                0
            } else {
                let att = sift_agg_input_attno(&raw const p.inp, i32::from(p.spec.key[i].attno));
                c_try(|| get_attavgwidth(relid, att as i16))?
            };
            width += if avg > 0 { avg } else { c_try(|| get_typavgwidth(p.spec.key[i].typid, -1))? };
        }
        let kexprs = keyexprs(&p.spec)?;
        let keys_pt = c_try(|| sift_plan_qual_cost(kexprs.cast(), p.root.as_ptr().cast()))?;
        let (mut open, mut scan) = (0.0f64, 0.0f64);
        c_try(|| {
            sift_agg_source_scan_price(
                p.root.as_ptr().cast(),
                p.rel.as_ptr().cast(),
                p.src,
                0,
                &raw mut open,
                &raw mut scan,
            )
        })?;
        let in_cost = scan + (fetch + keys_pt) * rel_rows + cpu_operator_cost * rel_tups * p.quals.len() as f64;
        let sort_w = width + if payload { size_of::<u64>() as i32 } else { 0 };
        let sort_lim = if p.spec.with_ties { -1.0 } else { k };
        let sr = plan_sort_cost(&*p.root.as_ptr().cast(), in_cost, rel_rows, sort_w, work_mem, sort_lim)?;
        let st = f64::from_bits(sr[0]);
        let tot = f64::from_bits(sr[1]);
        Ok(st + (tot - st) * k.min(rel_rows) / rel_rows + (cpu_tuple_cost + if payload { fetch } else { 0.0 }) * page)
    }
}
unsafe fn topn_spec_pack(s: *const CSiftAggTopNSpec) -> Result<*mut PgList, SiftError> {
    unsafe {
        let sp = &*s;
        let mut l: *mut u8 = ptr::null_mut();
        for v in [sp.indexoid as i32, sp.rti as i32, sp.nkeys, i32::from(sp.is_table)] {
            l = c_try(|| lappend_int(l.cast(), v))?.cast();
        }
        let mut exprs: *mut u8 = ptr::null_mut();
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
                l = c_try(|| lappend_int(l.cast(), v))?.cast();
            }
            exprs = c_try(|| lappend(exprs.cast(), sp.keyexpr[i]))?.cast();
        }
        let ties_n = c_try(|| makeBoolConst(sp.with_ties, false))?;
        let ser_n = if !sp.serial_because.is_null() {
            let cs = alloc_null_safe_cstr(cstr_or_empty(sp.serial_because))?;
            c_try(|| makeString(cs))?
        } else {
            ptr::null_mut()
        };
        let skip_n = c_try(|| makeBoolConst(sp.skips_offset, false))?;
        let mut rest: *mut u8 = ptr::null_mut();
        for item in [sp.limit, sp.offset, ties_n.cast(), sp.desc.cast(), ser_n.cast(), skip_n.cast(), exprs.cast()] {
            rest = c_try(|| lappend(rest.cast(), item.cast()))?.cast();
        }
        c_try(|| lappend(lappend(ptr::null_mut(), l.cast()), rest.cast()))
    }
}
pub unsafe fn sift_agg_topn_spec_unpack(l: *const PgList) -> *mut CSiftAggTopNSpec {
    unsafe {
        pwt_pg_entry(|| {
            let ints = list_nth_ptr(l.cast::<PgList>().as_ref(), 0);
            let rest = list_nth_ptr(l.cast::<PgList>().as_ref(), 1);
            let exprs = list_nth_ptr(rest.cast::<PgList>().as_ref(), 6);
            let s = &mut *palloc0(size_of::<CSiftAggTopNSpec>())?.cast::<CSiftAggTopNSpec>();
            s.indexoid = list_nth_i32(ints.cast::<PgList>().as_ref(), 0) as u32;
            s.rti = list_nth_i32(ints.cast::<PgList>().as_ref(), 1) as u32;
            s.nkeys = list_nth_i32(ints.cast::<PgList>().as_ref(), 2);
            s.is_table = list_nth_i32(ints.cast::<PgList>().as_ref(), 3) != 0;
            let mut int_it = list_iter_int(ints.cast()).skip(4);
            for (i, expr) in list_iter_ptr::<u8>(exprs.cast()).take(s.nkeys as usize).enumerate() {
                s.key[i].attno = int_it.next().unwrap_or(0);
                s.key[i].typid = int_it.next().unwrap_or(0) as u32;
                s.key[i].scale = int_it.next().unwrap_or(0);
                let ob = int_it.next().unwrap_or(0);
                s.order[i] = CSiftTournKey { desc: (ob & 1) != 0, nulls_first: ((ob >> 1) & 1) != 0 };
                s.sortop[i] = int_it.next().unwrap_or(0) as u32;
                s.collation[i] = int_it.next().unwrap_or(0) as u32;
                s.keyexpr[i] = expr.cast();
            }
            s.limit = list_nth_ptr(rest.cast::<PgList>().as_ref(), 0).cast();
            s.offset = list_nth_ptr(rest.cast::<PgList>().as_ref(), 1).cast();
            s.with_ties =
                (node_fields::constant(live(list_nth_ptr(rest.cast::<PgList>().as_ref(), 2))?)[2] & 0xff) != 0;
            s.desc = list_nth_ptr(rest.cast::<PgList>().as_ref(), 3).cast();
            let ser = list_nth_ptr(rest.cast::<PgList>().as_ref(), 4);
            s.serial_because = if !ser.is_null() { sift_pg_base::sys::pg_str_value(ser.cast()) } else { ptr::null() };
            s.skips_offset =
                (node_fields::constant(live(list_nth_ptr(rest.cast::<PgList>().as_ref(), 5))?)[2] & 0xff) != 0;
            Ok(ptr::from_mut(s))
        })
    }
}
fn topn_add_path(p: &mut TopNPlan<'_>) -> Result<(), SiftError> {
    unsafe {
        let rf = node_fields::relation(p.rel);
        let rel_rows = f64::from_bits(rf[5]);
        let (limit, k) = p.spec.estimated_counts();
        let page = if p.spec.with_ties { k.min(rel_rows) } else { limit.min((rel_rows - (k - limit)).max(0.0)) };
        let tournament = k <= (SIFT_TOURN_MAX_K as f64) && tournament_keys_ok(&p.spec);
        let total = if tournament { index_total(p, k, limit)? } else { rows_total(p, k, page)? };
        let emit = if tournament { k.min(rel_rows) } else { page };
        let norm = c_try(|| sift_agg_normal_cost(p.out.as_ptr().cast(), k))?;
        c_try(|| {
            sift_agg_arm_priced(c"topn".as_ptr(), total, norm);
            sift_agg_arm_refused_by(
                c"topn".as_ptr(),
                AGG_REFUSE_COST,
                c"the normal plan with the LIMIT reads fewer rows".as_ptr(),
            );
        })?;
        let packed = topn_spec_pack(&raw const p.spec)?;
        let priv_ = c_try(|| {
            lappend(
                lappend(lappend(ptr::null_mut(), packed.cast()), p.scan_tlist.as_ptr().cast()),
                p.quals.as_ptr().cast(),
            )
        })?;
        let sort_pk: *mut u8 = u64_p(node_fields::root(p.root)[5]);
        let mth = sift_agg_topn_path_methods.as_ptr().cast::<u8>();
        let st = sift_agg_forced(total - cpu_tuple_cost * emit);
        let tot = sift_agg_forced(total);
        c_try(|| {
            sift_agg_add_path(
                p.out.as_ptr().cast(),
                mth.cast(),
                st,
                tot,
                k.min(rel_rows),
                sort_pk.cast(),
                priv_,
                ptr::null_mut(),
            )
        })
    }
}
unsafe fn topn_under(mut p: *mut u8) -> Result<*mut u8, SiftError> {
    unsafe {
        if node_tag(PgRef::from_raw(p.cast())) == PWT_TAG_PROJECTIONPATH {
            p = u64_p(node_fields::path_data(live(p)?)[3]);
        }
        if node_tag(PgRef::from_raw(p.cast())) != PWT_TAG_CUSTOMPATH {
            return Ok(ptr::null_mut());
        }
        let mth: *const u8 = u64_p(node_fields::path_data(live(p)?)[3]);
        let grp_mth = sift_agg_group_methods();
        Ok(if ptr::eq(mth, sift_agg_topn_path_methods.as_ptr().cast::<u8>()) || ptr::eq(mth, grp_mth.cast()) {
            p
        } else {
            ptr::null_mut()
        })
    }
}
unsafe fn offset_spec(cp: *const u8, offset: *mut u8) -> Result<*mut PgList, SiftError> {
    unsafe {
        let pe = node_fields::path_data(live(cp)?);
        let mth: *const u8 = u64_p(pe[3]);
        let priv_: *const PgList = u64_p(pe[5]);

        if ptr::eq(mth, sift_agg_topn_path_methods.as_ptr().cast::<u8>()) {
            let topn = c_try(|| sift_agg_topn_spec_unpack(list_nth_ptr(priv_.cast::<PgList>().as_ref(), 0).cast()))?;
            let topn = &mut *topn;
            topn.skips_offset = true;
            return if topn.with_ties { Ok(ptr::null_mut()) } else { topn_spec_pack(topn) };
        }
        let rows =
            c_try(|| sift_agg_spec_unpack(list_nth_ptr(priv_.cast::<PgList>().as_ref(), 0).cast(), ptr::null_mut()))?;
        let rows = &mut *rows;
        rows.skip = offset.cast();
        if rows.rows { c_try(|| sift_agg_spec_pack(rows).cast()) } else { Ok(ptr::null_mut()) }
    }
}
unsafe fn push_offsets(final_rel: *mut u8) -> Result<(), SiftError> {
    unsafe {
        let plist: *const u8 = u64_p(node_fields::rel_target(live(final_rel)?)[2]);

        for path in list_iter_ptr::<u8>(plist.cast()) {
            if node_tag(PgRef::from_raw(path.cast())) != PWT_TAG_LIMITPATH {
                continue;
            }
            let le = node_fields::path_data(live(path)?);
            let sub: *mut u8 = u64_p(le[3]);
            let loff: *mut u8 = u64_p(le[4]);
            if loff.is_null() || !c_try(|| agg_node_alone(loff.cast()))? {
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
            let pushed = c_try(|| sift_plan_copy(cp.cast()))?;
            let cp_priv: *const u8 = u64_p(node_fields::path_data(live(cp)?)[5]);
            let new_priv = c_try(|| lcons(spec.cast(), list_copy_tail(cp_priv.cast(), 1)))?;
            let zero_c = c_try(|| makeConst(INT8OID, -1, 0, size_of::<i64>() as i32, 0, false, true))?;
            let args = c_try(|| lappend(lappend(ptr::null_mut(), loff.cast()), zero_c.cast()))?;
            let clamped =
                c_try(|| makeFuncExpr(PG_F_INT8SMALLER, INT8OID, args.cast(), 0, 0, PG_COERCE_EXPLICIT_CALL as u32))?;
            c_try(|| sift_plan_limit(path.cast(), pushed, new_priv, clamped.cast()))?;
        }

        Ok(())
    }
}
pub unsafe extern "C" fn sift_agg_topn_upper_paths(
    root: *mut HostPlannerInfo,
    stage: c_int,
    input_rel: *mut HostRelOptInfo,
    output_rel: *mut HostRelOptInfo,
    _extra: *mut c_void,
) {
    unsafe {
        pwt_pg_entry(|| {
            if stage == PG_UPPERREL_FINAL {
                push_offsets(output_rel.cast())?;
            }
            let mut shape: CSiftAggTopNSpec = FromZeros::new_zeroed();
            if stage != PG_UPPERREL_ORDERED
                || !c_try(|| sift_agg_base_rel_ok(root, input_rel))?
                || !shape_ok(root, &raw mut shape)?
            {
                return Ok(());
            }
            let planner = live(root)?;
            let rel = live(input_rel)?;
            let out = live(output_rel)?;
            let rtf = node_fields::root(planner);
            let irf = node_fields::relation(rel);
            let in_rows = f64::from_bits(irf[5]);
            let (limit, total) = shape.estimated_counts();
            if rtf[2] != 0
                && node_tag(PgRef::from_raw(shape.limit.cast())) == PWT_TAG_CONST
                && limit >= in_rows
                && total > (SIFT_TOURN_MAX_K as f64)
            {
                return Ok(());
            }
            c_try(|| sift_agg_stage_target(root, stage as u32, output_rel))?;
            let mut nsrc = 0i32;
            let srcs = c_try(|| sift_agg_rel_sources_alloc(root, input_rel, &raw mut nsrc))?;
            if nsrc == 0 {
                c_try(|| {
                    sift_agg_refuse(c"topn".as_ptr(), AGG_REFUSE_NO_SOURCE as i32, ptr::null(), 0.0, -1.0);
                })?;
            }
            let qf = node_fields::query_properties(live(u64_p::<u8>(rtf[0]))?);
            let nsort = list_len(u64_p::<PgList>(qf[3]).as_ref());
            for i in 0..(nsrc as usize) {
                let s = srcs.add(i);
                if !c_try(|| sift_agg_source_usable(s))?
                    || (!(*s).is_table && !c_try(|| sift_agg_rel_ordered((*s).reloid, false))?)
                {
                    continue;
                }
                let mut p = TopNPlan {
                    root: planner,
                    rel,
                    out,
                    src: &*s,
                    spec: shape,
                    inp: (&raw const (*s).input).cast::<CSiftAggInput>().read(),
                    scan_tlist: PgListRef::NIL,
                    quals: PgListRef::NIL,
                    lead: None,
                };
                p.spec.indexoid = (*s).reloid;
                p.spec.is_table = (*s).is_table;
                p.spec.rti = irf[0] as u32;
                if compile_keys(&mut p)?
                    && compile_outputs(&mut p)?
                    && compile_quals(&mut p)?
                    && (p.spec.is_table
                        || p.spec.collation[0] == 0
                        || index_walk_rows(&p, p.spec.estimated_counts().1, true)? < 0.0)
                {
                    p.spec.desc = topn_desc(root, nsort)?.cast();
                    p.spec.serial_because = rows_serial_why(planner, rel, false).map_or(ptr::null(), CStr::as_ptr);
                    topn_add_path(&mut p)?;
                }
            }
            Ok(())
        });
    }
}
