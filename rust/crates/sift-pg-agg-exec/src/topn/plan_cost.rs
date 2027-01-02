use crate::abi::misc::sift_agg_forced;
use crate::abi::par::{
    AGG_REFUSE_COST, AGG_REFUSE_NO_SOURCE, PG_COERCE_EXPLICIT_CALL, PG_F_INT8SMALLER, PG_UPPERREL_FINAL,
    PG_UPPERREL_ORDERED, PWT_TAG_CONST, PWT_TAG_CUSTOMPATH, PWT_TAG_LIMITPATH, PWT_TAG_PROJECTIONPATH,
    SIFT_TOURN_MAX_K,
};
use crate::abi::pg_leaves::{
    alloc_null_safe_cstr, c_try, cpu_operator_cost, cpu_tuple_cost, get_attavgwidth, get_sortgrouplist_exprs,
    get_typavgwidth, lappend, lappend_int, lcons, list_copy_tail, list_len, makeBoolConst, makeConst, makeFuncExpr,
    makeString, node_fields, node_tag, palloc0, plan_distinct, plan_rte, plan_sort_cost, plan_source_cost,
    pwt_pg_entry, sift_agg_arm_priced, sift_agg_arm_refused_by, sift_agg_refuse, sift_plan_copy, sift_plan_limit,
    sift_plan_qual_cost, u64_p,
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
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgRef};
use sift_pg_base::pg::planner::live;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{Node, Path, RelOptInfo};
use sift_vec::VEC_LEN;
fn leading_key_clustered(p: &TopNPlan<'_>) -> Result<f64, SiftError> {
    let att = i32::from(p.spec.key[0].attno);
    unsafe {
        if col_order_ok(p.spec.key[0].typid, p.spec.collation[0], true)?
            && c_try(|| sift_agg_rel_sorted_by(p.spec.indexoid, p.spec.is_table, &raw const att, 1))?
        {
            return Ok(1.0);
        }
        sift_agg_var_clustered(PgRef::from_raw(p.root.as_ptr().cast()), p.lead.map(PgRef::node), 0)
    }
}
fn keyexprs(spec: &CSiftAggTopNSpec) -> Result<PgListRef<'_, Node>, SiftError> {
    let mut l: *mut u8 = ptr::null_mut();
    unsafe {
        for k in 0..(spec.nkeys as usize) {
            if !spec.keyexpr[k].is_null() {
                l = c_try(|| lappend(l.cast(), spec.keyexpr[k]))?.cast();
            }
        }
        Ok(PgListRef::from_raw(l.cast()))
    }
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
            || p.spec.keyexpr[..p.spec.nkeys as usize].iter().any(|expr| !expr.is_null())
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
            let lead = sift_agg_base_lead_att(p.spec.indexoid, p.spec.is_table, PgRef::from_raw(p.src.ix))?;
            sift_agg_clause_prune(PgRef::from_raw(p.root.as_ptr().cast()), PgListRef::from_raw(bri.cast()), lead)?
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
        let keys_pt = c_try(|| sift_plan_qual_cost(kexprs.as_ptr().cast(), p.root.as_ptr().cast()))?;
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
fn topn_spec_pack<'a>(sp: &'a CSiftAggTopNSpec) -> Result<PgListRef<'a, Node>, SiftError> {
    unsafe {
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
        Ok(PgListRef::from_raw(c_try(|| lappend(lappend(ptr::null_mut(), l.cast()), rest.cast()))?.cast()))
    }
}
pub(super) fn sift_agg_topn_spec_unpack(l: PgListRef<'_, Node>) -> Result<&mut CSiftAggTopNSpec, SiftError> {
    unsafe {
        let ints = PgIntList::from_raw(l.get(0).map_or(ptr::null_mut(), |item| item.as_ptr().cast()));
        let rest =
            l.get(1).and_then(PgRef::list).ok_or_else(|| SiftError::invariant("missing Top-N plan expressions"))?;
        let exprs = rest.get(6).and_then(PgRef::list).unwrap_or(PgListRef::NIL);
        let mut ints = ints.iter();
        let mut next = || ints.next().ok_or_else(|| SiftError::invariant("incomplete Top-N sort key"));
        let s = &mut *palloc0(size_of::<CSiftAggTopNSpec>())?.cast::<CSiftAggTopNSpec>();
        s.indexoid = next()? as u32;
        s.rti = next()? as u32;
        s.nkeys = next()?;
        s.is_table = next()? != 0;
        for (i, expr) in exprs.iter().take(s.nkeys as usize).enumerate() {
            s.key[i].attno = next()?;
            s.key[i].typid = next()? as u32;
            s.key[i].scale = next()?;
            let ob = next()?;
            s.order[i] = CSiftTournKey { desc: (ob & 1) != 0, nulls_first: ((ob >> 1) & 1) != 0 };
            s.sortop[i] = next()? as u32;
            s.collation[i] = next()? as u32;
            s.keyexpr[i] = expr.map_or(ptr::null_mut(), |e| e.as_ptr().cast());
        }
        let flag = |at| {
            rest.get(at)
                .and_then(PgRef::cast::<sift_pg_sys::pg::Const>)
                .and_then(|c| c.value())
                .map(|v| v & 0xff != 0)
                .ok_or_else(|| SiftError::invariant("missing Top-N plan flag"))
        };
        s.limit = rest.get(0).map_or(ptr::null_mut(), |e| e.as_ptr().cast());
        s.offset = rest.get(1).map_or(ptr::null_mut(), |e| e.as_ptr().cast());
        s.with_ties = flag(2)?;
        s.desc = rest.get(3).map_or(ptr::null_mut(), |e| e.as_ptr().cast());
        s.serial_because = rest.get(4).map_or(ptr::null(), |ser| sift_pg_base::sys::pg_str_value(ser.as_ptr().cast()));
        s.skips_offset = flag(5)?;
        Ok(s)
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
        let norm = c_try(|| sift_agg_normal_cost(PgRef::from_raw(p.out.as_ptr().cast()), k))?;
        sift_agg_arm_priced("topn", total, norm)?;
        sift_agg_arm_refused_by("topn", AGG_REFUSE_COST, Some("the normal plan with the LIMIT reads fewer rows"))?;
        let packed = topn_spec_pack(&p.spec)?;
        let priv_ = c_try(|| {
            lappend(
                lappend(lappend(ptr::null_mut(), packed.as_ptr().cast()), p.scan_tlist.as_ptr().cast()),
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
fn topn_under(mut path: PgRef<'_, Path>) -> Option<PgRef<'_, Path>> {
    unsafe {
        if node_tag(PgRef::from_raw(path.as_ptr().cast())) == PWT_TAG_PROJECTIONPATH {
            path = PgRef::from_raw(u64_p(node_fields::path_data(path)[3]))?;
        }
        if node_tag(PgRef::from_raw(path.as_ptr().cast())) != PWT_TAG_CUSTOMPATH {
            return None;
        }
        let methods: *const u8 = u64_p(node_fields::path_data(path)[3]);
        (ptr::eq(methods, sift_agg_topn_path_methods.as_ptr().cast())
            || ptr::eq(methods, sift_agg_group_methods().cast()))
        .then_some(path)
    }
}
fn offset_spec<'a>(cp: PgRef<'a, Path>, offset: PgRef<'a, Node>) -> Result<PgListRef<'a, Node>, SiftError> {
    unsafe {
        let pe = node_fields::path_data(cp);
        let methods: *const u8 = u64_p(pe[3]);
        let private = PgListRef::<Node>::from_raw(u64_p(pe[5]));
        let packed = private.get(0).map_or(ptr::null_mut(), PgRef::as_ptr);
        if ptr::eq(methods, sift_agg_topn_path_methods.as_ptr().cast()) {
            let topn = sift_agg_topn_spec_unpack(PgListRef::from_raw(packed.cast()))?;
            topn.skips_offset = true;
            return if topn.with_ties { Ok(PgListRef::NIL) } else { topn_spec_pack(topn) };
        }
        let rows = &mut *c_try(|| sift_agg_spec_unpack(packed.cast(), ptr::null_mut()))?;
        rows.skip = offset.as_ptr().cast();
        if !rows.rows {
            return Ok(PgListRef::NIL);
        }
        Ok(PgListRef::from_raw(c_try(|| sift_agg_spec_pack(rows))?.cast()))
    }
}
fn push_offsets(final_rel: PgRef<'_, RelOptInfo>) -> Result<(), SiftError> {
    unsafe {
        let paths = PgListRef::<Path>::from_raw(u64_p(node_fields::rel_target(final_rel)[2]));
        for path in paths.into_iter().flatten() {
            if node_tag(PgRef::from_raw(path.as_ptr().cast())) != PWT_TAG_LIMITPATH {
                continue;
            }
            let le = node_fields::path_data(path);
            let Some(loff) = PgRef::<Node>::from_raw(u64_p(le[4])) else { continue };
            if !c_try(|| agg_node_alone(loff.as_ptr().cast()))? {
                continue;
            }
            let Some(cp) = PgRef::from_raw(u64_p(le[3])).and_then(topn_under) else { continue };
            let spec = offset_spec(cp, loff)?;
            if spec.is_empty() {
                continue;
            }
            let pushed = c_try(|| sift_plan_copy(cp.as_ptr().cast()))?;
            let cp_priv: *const u8 = u64_p(node_fields::path_data(cp)[5]);
            let new_priv = c_try(|| lcons(spec.as_ptr().cast(), list_copy_tail(cp_priv.cast(), 1)))?;
            let zero_c = c_try(|| makeConst(INT8OID, -1, 0, size_of::<i64>() as i32, 0, false, true))?;
            let args = c_try(|| lappend(lappend(ptr::null_mut(), loff.as_ptr().cast()), zero_c.cast()))?;
            let clamped =
                c_try(|| makeFuncExpr(PG_F_INT8SMALLER, INT8OID, args.cast(), 0, 0, PG_COERCE_EXPLICIT_CALL as u32))?;
            c_try(|| sift_plan_limit(path.as_ptr().cast(), pushed, new_priv, clamped.cast()))?;
        }

        Ok(())
    }
}
pub extern "C" fn sift_agg_topn_upper_paths(
    root: Option<PgRef<'_, HostPlannerInfo>>,
    stage: c_int,
    input_rel: Option<PgRef<'_, HostRelOptInfo>>,
    output_rel: Option<PgRef<'_, HostRelOptInfo>>,
    _extra: Option<PgRef<'_, c_void>>,
) {
    let (root, input_rel, output_rel) = (root.as_ptr(), input_rel.as_ptr(), output_rel.as_ptr());
    unsafe {
        pwt_pg_entry(|| {
            if stage == PG_UPPERREL_FINAL {
                push_offsets(live(output_rel)?)?;
            }
            let mut shape: CSiftAggTopNSpec = FromZeros::new_zeroed();
            if stage != PG_UPPERREL_ORDERED
                || !c_try(|| sift_agg_base_rel_ok(root, input_rel))?
                || !shape_ok(live(root)?, &mut shape)?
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
            if let (Some(r), Some(o)) = (PgRef::from_raw(root.cast()), PgRef::from_raw(output_rel.cast())) {
                c_try(|| sift_agg_stage_target(r, stage as u32, o))?;
            }
            let srcs = sift_agg_rel_sources_alloc((live(root)?, live(input_rel)?))?;
            if srcs.is_empty() {
                sift_agg_refuse("topn", AGG_REFUSE_NO_SOURCE, None, 0.0, -1.0)?;
            }
            let qf = node_fields::query_properties(live(u64_p::<u8>(rtf[0]))?);
            let nsort = list_len(u64_p::<PgList>(qf[3]).as_ref());
            for s in srcs {
                if !sift_agg_source_usable(s)?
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
                    p.spec.desc = sift_agg_topn_desc(planner, nsort)?.as_ptr().cast();
                    p.spec.serial_because = rows_serial_why(planner, rel, false).map_or(ptr::null(), CStr::as_ptr);
                    topn_add_path(&mut p)?;
                }
            }
            Ok(())
        });
    }
}
