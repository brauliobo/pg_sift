use super::backend;
use super::backend::query;
use super::range::{
    range_join_clause_vars, range_join_dim_range_consts, range_join_list_vals, range_join_strip_var,
};
use super::{
    PB_TAG_QUERY as TAG_QUERY, PB_TAG_RTE as TAG_RTE, WalkCtrl, list_len, list_nth, list_nth_int,
    list_nth_oid, node_tag, pg_equal, walk_query_tree,
};
use crate::hooks::sift_rs_win_validate_rolling_frame;
use crate::hooks::{SiftRsWinParseFrameArgs, sift_rs_win_parse_frame, sift_rs_win_prefix_func_ok};
use crate::hooks::{
    sift_rs_scope_spec_pack_extra, sift_rs_scope_spec_pack_prim,
    sift_rs_scope_spec_unpack_extra_body, sift_rs_scope_spec_unpack_extra_counts,
    sift_rs_scope_spec_unpack_prim_body, sift_rs_scope_spec_unpack_prim_hdr,
};
use crate::plan::consts::{
    PG_CATALOG_NAMESPACE, QTW_EXAMINE_RTES_BEFORE, RELKIND_PARTITIONED_TABLE,
    RTE_RELATION_WORD as RTE_RELATION,
};
use crate::plan::consts::{TAG_CONST, TAG_OPEXPR, TAG_WINDOWFUNC};
use crate::plan::host::exec::bridge;
use crate::plan::host::pg;
use crate::plan::join::pg::u64_p;
use crate::plan::scope::pg_leaf::PgOnlyHost;
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::agg::{SVEC_DATUM, SVEC_F64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW};
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::exec_unnest_leaf::CSiftAggWindowSpec;
use sift_pg_agg_abi::exec_window::CSiftWinVal;
use sift_pg_agg_exec::win::stream_abi;
use sift_vec::scope_plan::rewrite_keyrels::{ScopeKeys, ScopeRewrite, run_scope_rewrite};
use std::collections::HashSet;
const USECS_PER_DAY_F: f64 = 86_400_000_000.0;
const FRAMEOPTION_ROWS: i32 = 0x00004;
use crate::plan::consts::RELKIND_RELATION_WORD as RELKIND_RELATION;
fn period_const_day(c: *const sift_abi::PgNode) -> Option<f64> {
    if c.is_null() || node_tag(c) != TAG_CONST {
        return None;
    }
    let ci = query::const_info(c.cast_mut());
    if ci.is_null != 0 {
        return None;
    }
    match ci.typid as u32 {
        DATEOID => Some(ci.integer as f64),
        TIMESTAMPOID | TIMESTAMPTZOID => Some((ci.integer as f64 / USECS_PER_DAY_F).floor()),
        _ => None,
    }
}
fn invoke_period_cb(
    cb: *mut sift_abi::PgNode,
    ctx: *mut sift_abi::PgNode,
    lo: f64,
    hi: f64,
) -> Result<f64, SiftError> {
    let mut ca = backend::win_scope::range_win::CombineValues::default();
    ca.state = cb;
    ca.function = ctx;
    ca.left = lo;
    ca.right = hi;
    ca.execute()?;
    Ok(ca.left)
}
pub(crate) struct RangeJoinPeriodsRsArgs {
    pub(crate) root: *mut sift_abi::HostPlannerInfo,
    pub(crate) rel: *mut sift_abi::HostRelOptInfo,
    pub(crate) spec: *mut sift_abi::PgNode,
    pub(crate) att_out: *mut sift_abi::PgNode,
    pub(crate) cb: *mut sift_abi::PgNode,
    pub(crate) ctx: *mut sift_abi::PgNode,
    pub(crate) wd_out: *mut sift_abi::PgNode,
    pub(crate) cs_out: *mut sift_abi::PgNode,
}
pub(super) fn range_join_periods_rs(
    RangeJoinPeriodsRsArgs {
        root,
        rel,
        spec,
        att_out,
        cb,
        ctx,
        wd_out,
        cs_out,
    }: RangeJoinPeriodsRsArgs,
) -> Result<bool, SiftError> {
    unsafe {
        if root.is_null() || rel.is_null() || spec.is_null() {
            return Ok(false);
        }
        let sp = &*spec.cast::<CSiftAggSpec>();
        if sp.ext.is_null() {
            return Ok(false);
        }
        let ext = &*sp.ext;
        let ndims = ext.ndims;
        if ndims <= 0 {
            return Ok(false);
        }
        let ri = query::rel_info(rel.cast());
        let relid = ri.relid as u32;
        let rli = query::rel_lists(rel.cast());
        let joininfo = rli.joins;
        let pi = query::planner_info(root);
        let nrels = pi.array_size as u32;
        let (mut window_days, mut cb_sum) = (0.0f64, 0.0f64);
        let mut found_att = 0i16;
        for d in 0..(ndims as usize) {
            let xd = &ext.dim[d];
            if xd.mode != 5 || xd.fsrc[0] != 0 || xd.kx[0] != 0 {
                continue; // only SAGG_J_RANGE_SMALL (= 5)
            }
            let mut lo_var: *const sift_abi::PgNode = ptr::null();
            let mut hi_var: *const sift_abi::PgNode = ptr::null();
            let mut pair_att = 0i16;
            let (mut lo_strict, mut hi_strict) = (false, false);
            for j in 0..list_len(joininfo) {
                let rii = query::restrict_info(list_nth(joininfo, j));
                let cl = rii.clause;
                if node_tag(cl) != TAG_OPEXPR {
                    continue;
                }
                let oi = query::tail::op_func_info(cl);
                if list_len(oi.args) != 2 {
                    continue;
                }
                if let Some((col, other)) = range_join_clause_vars(cl.cast_const().cast(), relid) {
                    if let Some(ranges) = range_join_dim_range_consts(root, other)? {
                        let cvi = query::var_info(col.cast_mut());
                        for k in 0..list_len(ranges) {
                            let mut dv = backend::win_scope::range_win::DateRange {
                                expression: list_nth(ranges, k),
                                ..Default::default()
                            };
                            dv.execute()?;
                            if dv.valid != 0 && dv.high >= dv.low {
                                window_days += dv.high - dv.low + 1.0;
                                cb_sum += invoke_period_cb(cb, ctx, dv.low, dv.high)?;
                                found_att = cvi.attno as i16;
                            }
                        }
                    }
                    continue;
                }
                let col = range_join_strip_var(list_nth(oi.args, 0));
                let other = range_join_strip_var(list_nth(oi.args, 1));
                if col.is_null() || other.is_null() {
                    continue;
                }
                let cvi = query::var_info(col.cast_mut());
                let ovi = query::var_info(other.cast_mut());
                if cvi.varno as u32 != relid || ovi.varno as u32 == relid || ovi.attno <= 0 {
                    continue;
                }
                let mut st = backend::win_scope::range_win::CompareType::default();
                st.operator = oi.op_or_result_type;
                st.type_id = cvi.typid;
                st.execute()?;
                match st.strategy {
                    4 | 5 => {
                        lo_var = other;
                        lo_strict = st.strategy == 5;
                        pair_att = cvi.attno as i16;
                    }
                    1 | 2 => {
                        hi_var = other;
                        hi_strict = st.strategy == 1;
                        pair_att = cvi.attno as i16;
                    }
                    _ => {}
                }
            }
            if !lo_var.is_null() && !hi_var.is_null() {
                let lvi = query::var_info(lo_var.cast_mut());
                let hvi = query::var_info(hi_var.cast_mut());
                let vn = lvi.varno as u32;
                if vn == hvi.varno as u32 && vn > 0 && vn < nrels {
                    let rta = query::planner_rt(root, vn as u64);
                    if let (Some(los), Some(his)) = (
                        range_join_list_vals(root, rta.cast(), lvi.attno as i32, false)?,
                        range_join_list_vals(root, rta.cast(), hvi.attno as i32, false)?,
                    ) {
                        let nl = list_len(los);
                        if nl > 0 && nl == list_len(his) {
                            for i in 0..nl {
                                let (Some(mut lo), Some(mut hi)) = (
                                    period_const_day(list_nth(los, i)),
                                    period_const_day(list_nth(his, i)),
                                ) else {
                                    continue;
                                };
                                if lo_strict {
                                    lo += 1.0;
                                }
                                if hi_strict {
                                    hi -= 1.0;
                                }
                                if hi >= lo {
                                    window_days += hi - lo + 1.0;
                                    cb_sum += invoke_period_cb(cb, ctx, lo, hi)?;
                                    found_att = pair_att;
                                }
                            }
                        }
                    }
                }
            }
        }
        if window_days <= 0.0 || found_att <= 0 {
            return Ok(false);
        }
        *att_out.cast::<i16>() = found_att;
        *wd_out.cast::<f64>() = window_days;
        *cs_out.cast::<f64>() = cb_sum;
        Ok(true)
    }
}
fn win_frame_off_const(n: *const sift_abi::PgNode) -> Option<i64> {
    if n.is_null() || node_tag(n) != TAG_CONST {
        return None;
    }
    let ci = query::const_info(n.cast_mut());
    if ci.is_null != 0 || (ci.typid as u32 != INT8OID && ci.typid as u32 != INT4OID) {
        None
    } else {
        Some(ci.integer)
    }
}
pub(super) fn win_frame_rs(
    wc: *const sift_abi::PgNode,
    range_out: *mut c_int,
    has_frame_out: *mut bool,
    fr_out: *mut sift_abi::PgNode,
) -> bool {
    let wi = query::node_fields::window(wc.cast_mut());
    let (opts, start_off, end_off) = (wi.options as c_int, wi.start, wi.end);
    let s = win_frame_off_const(start_off);
    let e = win_frame_off_const(end_off);
    unsafe {
        sift_rs_win_parse_frame(SiftRsWinParseFrameArgs {
            opts,
            has_start_node: !start_off.is_null(),
            start_const_ok: s.is_some(),
            start_const_val: s.unwrap_or(0),
            has_end_node: !end_off.is_null(),
            end_const_ok: e.is_some(),
            end_const_val: e.unwrap_or(0),
            range_out,
            has_frame_out,
            fr_out: fr_out.cast(),
        })
    }
}
pub(super) fn win_rolling_frame_rs(
    wc: *const sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let limit = query::window_offset() as i32;
    let mut range: c_int = 0;
    let mut custom = false;
    let mut fr = [0u64; 8];
    if !win_frame_rs(wc, &raw mut range, &raw mut custom, fr.as_mut_ptr().cast()) {
        return Ok(false);
    }
    let (mut fstart, mut fend) = (0i32, 0i32);
    if custom {
        if !unsafe {
            sift_rs_win_validate_rolling_frame(
                fr.as_ptr().cast(),
                limit,
                &raw mut fstart,
                &raw mut fend,
            )
        } {
            return Ok(false);
        }
    }
    let mut wr = backend::win_scope::range_win::SetFrame::default();
    wr.flags = u64::from(custom);
    wr.spec = out;
    [wr.start, wr.end, wr.offset] = [i64::from(range), i64::from(fstart), i64::from(fend)];
    wr.execute()?;
    Ok(true)
}
fn win_clause_prefix_of(
    pref: *const sift_abi::PgNode,
    full: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let np = list_len(pref);
    if np > list_len(full) {
        return Ok(false);
    }
    for i in 0..np {
        if !pg_equal(list_nth(pref, i), list_nth(full, i))? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(super) fn win_compat_order_rs(
    wcs: *const PgList,
    target_exprs: *const PgList,
    best_out: *mut *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let n = list_len(wcs.cast());
    let mut best = list_nth(wcs.cast(), 0);
    let get_wc = |w: *mut sift_abi::PgNode| {
        let wi = query::node_fields::window(w);
        (
            wi.options as i32,
            wi.order,
            wi.partition,
            wi.reference as u32,
        ) // (frameOptions, orderClause, partitionClause, winref)
    };
    let mut best_ord_len = list_len(get_wc(best).1);
    for i in 1..n {
        let wc = list_nth(wcs.cast(), i);
        let olen = list_len(get_wc(wc).1);
        if olen > best_ord_len {
            best = wc;
            best_ord_len = olen;
        }
    }
    let (_, best_ord, best_part, _) = get_wc(best);
    for i in 0..n {
        let wc = list_nth(wcs.cast(), i);
        let (fopts, ord, part, winref) = get_wc(wc);
        if !pg_equal(part, best_part)? || !win_clause_prefix_of(ord, best_ord)? {
            return Ok(false);
        }
        if list_len(ord) < best_ord_len {
            let rows_frame = (fopts & FRAMEOPTION_ROWS) != 0;
            if ord.is_null() {
                return Ok(false);
            }
            let ex = backend::run::window_vars(target_exprs.cast_mut().cast())?;
            let wfs = ex;
            for j in 0..list_len(wfs) {
                let e = list_nth(wfs, j);
                if node_tag(e) != TAG_WINDOWFUNC {
                    continue;
                }
                let wfi = query::node_fields::window_function(e);
                if wfi.reference as u32 != winref {
                    continue;
                }
                let ns = pg::function_info(wfi.function)?.namespace as u32;
                let name = if ns == PG_CATALOG_NAMESPACE {
                    pg::function_info(wfi.function)?
                        .name
                        .cast::<core::ffi::c_char>()
                } else {
                    ptr::null_mut()
                };
                if !unsafe { sift_rs_win_prefix_func_ok(name, rows_frame) } {
                    return Ok(false);
                }
            }
        }
    }
    unsafe { *best_out = best };
    Ok(true)
}
fn scope_i32_to_list(v: &[i32]) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut l: *mut sift_abi::PgNode = ptr::null_mut();
    for &x in v {
        l = pg::append_int(l, x as i64)?;
    }
    Ok(l)
}
fn scope_list_to_i32(il: *const sift_abi::PgNode) -> Vec<i32> {
    let n = list_len(il) as usize;
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        v.push(list_nth_int(il.cast(), i as i32));
    }
    v
}
pub(super) fn scope_spec_pack_rs(
    s: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let np = sift_rs_scope_spec_pack_prim(s.cast(), ptr::null_mut(), 0) as usize;
        let mut pv = vec![0i32; np];
        if np > 0 {
            sift_rs_scope_spec_pack_prim(s.cast(), pv.as_mut_ptr(), np as c_int);
        }
        let ints = scope_i32_to_list(&pv)?;
        let ne = sift_rs_scope_spec_pack_extra(s.cast(), ptr::null_mut(), 0) as usize;
        let eints = if ne > 0 {
            let mut ev = vec![0i32; ne];
            sift_rs_scope_spec_pack_extra(s.cast(), ev.as_mut_ptr(), ne as c_int);
            scope_i32_to_list(&ev)?
        } else {
            ptr::null_mut()
        };
        let mut pa = backend::win_scope::range_win::Periods {
            spec: s.cast_mut(),
            keys: ints,
            extra: eints,
        };
        pa.execute()?;
        Ok(pa.spec)
    }
}
pub fn scope_spec_unpack_rs(
    packed: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let v = scope_list_to_i32(list_nth(packed, 0));
        let mut counts: [c_int; 3] = [0; 3];
        let mut pa = backend::win_scope::range_win::NewSpec {
            keys: packed.cast_mut().cast(),
        };
        pa.execute()?;
        let s = pa.keys;
        let err = sift_rs_scope_spec_unpack_prim_hdr(
            v.as_ptr(),
            v.len() as c_int,
            s.cast(),
            counts.as_mut_ptr(),
        );
        if !err.is_null() {
            return Err(SiftError::invalid(
                super::cstr_opt(err)
                    .unwrap_or("scope spec unpack error")
                    .to_string(),
            ));
        }
        if list_len(packed) >= 5 && !list_nth(packed, 4).is_null() {
            let extra = list_nth(packed, 4);
            let quals = list_nth(extra, 1);
            let ev = scope_list_to_i32(list_nth(extra, 0));
            let mut ec: [c_int; 5] = [0; 5];
            let mut nper = backend::win_scope::range_win::SetPeriods {
                spec: s.cast(),
                extra,
                ..Default::default()
            };
            nper.execute()?;
            let qlen = list_len(quals);
            let eerr = sift_rs_scope_spec_unpack_extra_counts(
                ev.as_ptr(),
                ev.len() as c_int,
                qlen,
                nper.count as c_int,
                ec.as_mut_ptr(),
            );
            if !eerr.is_null() {
                return Err(SiftError::invalid(
                    super::cstr_opt(eerr)
                        .unwrap_or("scope spec extra unpack error")
                        .to_string(),
                ));
            }
            let [keys, dimensions, intervals, joins, groups] =
                bridge::allocate_groups(s.cast(), ec.as_ptr().cast_mut().cast())?;
            sift_rs_scope_spec_unpack_extra_body(
                ev.as_ptr(),
                ev.len() as c_int,
                qlen,
                s.cast(),
                keys.cast(),
                dimensions.cast(),
                intervals.cast(),
                joins.cast(),
                groups.cast(),
            );
            if ec[1] > 0 {
                let mut sq = backend::win_scope::range_win::WindowDimensionQuals::default();
                sq.spec = s.cast();
                sq.quals = quals;
                sq.count = ec[1] as i64;
                sq.execute()?;
            }
        }
        let [columns, strategies, calls] =
            bridge::allocate_columns(s.cast(), counts.as_ptr().cast_mut().cast())?;
        sift_rs_scope_spec_unpack_prim_body(
            v.as_ptr(),
            v.len() as c_int,
            columns.cast(),
            strategies.cast(),
            calls.cast(),
        );
        Ok(s.cast())
    }
}
pub fn scope_read_indexes_rs(
    heap: *mut sift_abi::HostRel,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cat = query::catalog_oids();
    if cat.col_am == 0 && cat.scope_am == 0 {
        return Ok(ptr::null_mut());
    }
    let mut a = backend::win_scope::range_win::FindIndexes::default();
    a.relation = heap.cast();
    a.first_am = cat.col_am;
    a.second_am = cat.scope_am;
    a.execute()?;
    Ok(a.relation)
}
pub fn scope_rewrite_rs(q: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    run_scope_rewrite(&PgOnlyHost, q.cast())
}
fn scope_rw_see_table(
    relid: u32,
    seen: &mut HashSet<u32>,
    keys: &mut ScopeKeys,
) -> Result<(), SiftError> {
    if !seen.insert(relid) {
        return Ok(());
    }
    let mut oa = backend::win_scope::range_win::RangeRelation::default();
    oa.oid = relid as u64;
    oa.execute()?;
    let n = oa.count as usize;
    let buf = oa.relation.cast::<u64>();
    for i in 0..n {
        let (lr, vr, lk) = unsafe {
            (
                *buf.add(i * 3) as u32,
                *buf.add(i * 3 + 1) as u32,
                *buf.add(i * 3 + 2) as i32,
            )
        };
        keys.columns.push((lr, lk));
        keys.relations.insert(lr);
        if vr != 0 {
            keys.relations.insert(vr);
        }
    }
    Ok(())
}
fn scope_rw_tables(
    n: *mut sift_abi::PgNode,
    visit: &mut impl FnMut(*mut sift_abi::PgNode) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    walk_query_tree(n, QTW_EXAMINE_RTES_BEFORE, &mut |node, tag| {
        if tag != TAG_RTE {
            return Ok(WalkCtrl::Recurse);
        }
        Ok(if visit(node)? {
            WalkCtrl::Stop
        } else {
            WalkCtrl::Skip
        })
    })
}
fn scope_rw_table(
    n: *mut sift_abi::PgNode,
    seen: &mut HashSet<u32>,
    keys: &mut ScopeKeys,
) -> Result<bool, SiftError> {
    let rti = query::rte_info(n);
    if rti.kind == RTE_RELATION && rti.relkind == RELKIND_RELATION {
        scope_rw_see_table(rti.relid as u32, seen, keys)?;
    } else if rti.kind == RTE_RELATION && rti.relkind == RELKIND_PARTITIONED_TABLE {
        let fa = backend::sift_range::inheritors(rti.relid)?;
        for i in 0..list_len(fa) {
            let leaf = list_nth_oid(fa.cast(), i);
            if pg::relation_kind(leaf as u64)? == RELKIND_RELATION {
                scope_rw_see_table(leaf, seen, keys)?;
            }
        }
    }
    Ok(false)
}
impl ScopeRewrite for PgOnlyHost {
    fn collect_scopes(&self, root: *mut PgNode) -> Result<ScopeKeys, SiftError> {
        let mut seen = HashSet::new();
        let mut keys = ScopeKeys::default();
        scope_rw_tables(root.cast(), &mut |n| {
            scope_rw_table(n, &mut seen, &mut keys)
        })?;
        Ok(keys)
    }
    fn queries(&self, root: *mut PgNode) -> Result<Vec<*mut PgNode>, SiftError> {
        let mut queries = Vec::new();
        walk_query_tree(root.cast(), 0, &mut |node, tag| {
            if tag == TAG_QUERY {
                queries.push(node.cast());
            }
            Ok(WalkCtrl::Recurse)
        })?;
        Ok(queries)
    }
    fn reads_relations(&self, query: u64, relations: &HashSet<u32>) -> Result<bool, SiftError> {
        scope_rw_tables(query as *mut _, &mut |n| {
            let rte = query::rte_info(n);
            Ok(rte.kind == RTE_RELATION && relations.contains(&(rte.relid as u32)))
        })
    }
    fn make_in(&self, clause: u64, target: u64) -> Result<u64, SiftError> {
        let mut request = backend::win_scope::range_win::WindowTarget {
            scan: clause as *mut _,
            target: target as *mut _,
        };
        request.execute()?;
        Ok(u64_p(request.scan))
    }
    fn make_array_test(&self, clause: u64, var: u64) -> Result<u64, SiftError> {
        let mut request = backend::win_scope::range_win::WindowExpr {
            inner: clause as *mut _,
            expression: var as *mut _,
        };
        request.execute()?;
        Ok(u64_p(request.inner))
    }
    fn set_quals(&self, jointree: u64, quals: u64) {
        query::node_fields::set_quals(jointree as *mut _, quals as *mut _);
    }
}
pub(super) fn win_datum_rs(
    s_p: *const sift_abi::PgNode,
    f: i32,
    v_p: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    unsafe {
        let s = &*s_p.cast::<CSiftAggWindowSpec>();
        let fu = f as usize;
        let (fs, v) = (&*s.win.funcs.add(fu), *v_p.cast::<CSiftWinVal>());
        use sift_pg_agg_exec::consts::SWIN_AVG;
        use sift_pg_agg_exec::consts::SWIN_FIRST_VALUE;
        use sift_pg_agg_exec::consts::SWIN_LAG;
        use sift_pg_agg_exec::consts::SWIN_LEAD;
        use sift_pg_agg_exec::consts::SWIN_MAX;
        use sift_pg_agg_exec::consts::SWIN_MIN;
        use sift_pg_agg_exec::consts::SWIN_SUM;
        use stream_abi::SWIN_CUME_DIST;
        use stream_abi::SWIN_LAST_VALUE;
        use stream_abi::SWIN_NTH_VALUE;
        use stream_abi::SWIN_NTILE;
        use stream_abi::SWIN_PERCENT_RANK;
        match fs.kind {
            SWIN_NTILE => Ok((v.as_i64() as i32) as u32 as u64),
            SWIN_PERCENT_RANK | SWIN_CUME_DIST => Ok(v.raw[0]),
            SWIN_SUM => {
                if fs.arg_type == SVEC_F64 {
                    return Ok(v.raw[0]);
                }
                let res_ty = *s.res_typid.add(fu);
                let lo = v.raw[0];
                let hi = v.raw[1] as i64;
                if res_ty == NUMERICOID {
                    let mut da = backend::win_scope::range_win::ScaledNumeric::default();
                    da.datum = lo;
                    da.scale = hi;
                    da.precision = 0;
                    da.execute()?;
                    return Ok(da.value);
                }
                let sign_ext = if (lo as i64) < 0 { -1i64 } else { 0i64 };
                if hi != sign_ext {
                    let mut da = backend::win_scope::range_win::Overflow::default();
                    da.execute()?;
                }
                Ok(lo)
            }
            SWIN_AVG => {
                if fs.arg_type == SVEC_F64 {
                    return Ok(v.raw[0]);
                }
                let lo = v.raw[0];
                let hi_w = v.raw[1];
                let coef_hi = (hi_w as u32 as i32) as i64;
                let scale = ((hi_w >> 32) as u32 as i32) as i64;
                let mut da = backend::win_scope::range_win::ScaledNumeric::default();
                da.datum = lo;
                da.scale = coef_hi;
                da.precision = scale;
                da.execute()?;
                Ok(da.value)
            }
            SWIN_MIN | SWIN_MAX | SWIN_LAG | SWIN_LEAD | SWIN_FIRST_VALUE | SWIN_LAST_VALUE
            | SWIN_NTH_VALUE => {
                let arg_ty = *s.arg_typid.add(fu);
                let arg_sc = (*s.arg_scale.add(fu)) as i64;
                if fs.arg_type == SVEC_STRVIEW || fs.arg_type == SVEC_DATUM {
                    let mut da = backend::win_scope::range_win::DatumLayout::default();
                    da.datum = v.raw[0];
                    da.type_id = if fs.arg_type == SVEC_STRVIEW {
                        0
                    } else {
                        arg_ty as u64
                    };
                    da.execute()?;
                    return Ok(da.layout);
                }
                if fs.arg_type == SVEC_NUM64 || fs.arg_type == SVEC_NUM128 {
                    let lo = v.raw[0];
                    let hi = if fs.arg_type == SVEC_NUM64 {
                        if (lo as i64) < 0 { -1i64 } else { 0i64 }
                    } else {
                        v.raw[1] as i64
                    };
                    let mut da = backend::win_scope::range_win::ScaledNumeric::default();
                    da.datum = lo;
                    da.scale = hi;
                    da.precision = arg_sc;
                    da.execute()?;
                    return Ok(da.value);
                }
                if arg_ty == FLOAT8OID {
                    return Ok(v.raw[0]);
                }
                if arg_ty == FLOAT4OID {
                    return Ok((v.as_f64() as f32).to_bits() as u64);
                }
                let mut da = backend::win_scope::range_win::IntDatum::default();
                da.type_id = arg_ty as u64;
                da.value = v.as_i64();
                da.execute()?;
                Ok(da.datum)
            }
            _ => Ok(v.raw[0]),
        }
    }
}
pub(super) fn export_datebin_raise(s: u32) -> Result<(), SiftError> {
    let mut da = backend::win_scope::range_win::CheckDateBin::default();
    da.stride = u64::from(s);
    da.execute()
}
pub(super) fn export_numavg_datum(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let mut da = backend::win_scope::range_win::AverageNumeric {
        aggregate: a,
        ..Default::default()
    };
    da.execute()?;
    Ok(da.datum)
}
