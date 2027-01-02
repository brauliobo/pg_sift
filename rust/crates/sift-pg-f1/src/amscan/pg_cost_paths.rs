use crate::abi::pg_req::F1A_TAG_CONST as TAG_CONST;
use crate::abi::pg_req::F1A_TAG_NULL_TEST as TAG_NULL_TEST;
use crate::abi::pg_req::F1A_TAG_OPER_EXPR as TAG_OPER_EXPR;
use crate::abi::pg_req::F1A_TAG_SAO_EXPR as TAG_SAO_EXPR;
use crate::abi::pg_req::{ParallelWorker, RootOptions};
use crate::amscan::cost_ranges::{CostInput, CostQual};
use crate::amscan::plan_view::{Attnos, PlanIndex, PlanRel, plan_index, plan_rel};
use crate::col::scope::make::sift_rs_scope_journal_managed;
use crate::common::check_host_st;
use crate::consts::{BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL};
use crate::core::store_card::SiftColZonesC;
use crate::leaf::pg;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::pg_callbacks::{list_pair, opt_cstr, palloc_cur};
use crate::root::rel_cache::leaf_cache_entry;
use crate::table::col_am::preds::sift_rs_col_handed_sel;
use crate::table::col_am::rel::sift_rs_col_plan_memo;
use core::cell::RefCell;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostPlannerInfo, HostRel, SiftErrBuf};
use sift_col_am::preds::COL_STRAT_LIKE;
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel};
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::Node;
const COL_STRAT_STARTS_WITH: i32 = 8;
const SIFT_COST_COL_US_PER_UNIT: f64 = 1.75;
const F1_CGORD_OL_WHOLE: u8 = 1;
#[derive(Copy, Clone)]
struct SetMemoEntry {
    arr: *mut u8,
    arr_sz: usize,
    keys: *mut i64,
    nkeys: c_int,
}
impl Default for SetMemoEntry {
    fn default() -> Self {
        Self { arr: ptr::null_mut(), arr_sz: 0, keys: ptr::null_mut(), nkeys: 0 }
    }
}
struct SetMemoState {
    entries: [SetMemoEntry; 4],
    used: usize,
    memo_plan: u64,
}
sift_pg_base::pg_backend_local! {
    static SET_MEMO: RefCell<SetMemoState> = RefCell::new(SetMemoState {
        entries: [SetMemoEntry::default(); 4],
        used: 0,
        memo_plan: 0,
    });
}
#[derive(Copy, Clone)]
pub(super) struct CostEnv {
    pub seq_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub enable_col_scan: bool,
    pub enable_agg: bool,
    pub col_am_oid: u32,
}
pub(super) fn cost_env() -> CostEnv {
    let r = pg::col_am_oid().unwrap_or_default();
    CostEnv {
        seq_page_cost: r.1,
        cpu_tuple_cost: r.2,
        cpu_index_tuple_cost: r.3,
        cpu_operator_cost: r.4,
        enable_col_scan: r.5,
        enable_agg: r.6,
        col_am_oid: r.7,
    }
}
pub(super) fn is_scope_journal_rel(rel: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        let rk = opt_cstr(rel, 0).map_or(core::ptr::null(), core::ffi::CStr::as_ptr);
        let rc = pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 0, i32s_2: 6, p0: rel.as_ptr()).try_run()?;
        let conn = rc.p1.cast::<c_char>();
        Ok(sift_col_am::am_orch::is_scope_journal_opts(cstr_or_empty(rk), cstr_or_empty(conn)))
    }
}
pub(super) fn scope_journal_managed(oid: u32) -> Result<bool, SiftError> {
    sift_rs_scope_journal_managed(oid)
}
pub(super) fn node_inspect<'a>(
    node: Option<sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::Node>>,
) -> pg::NodeInfo<'a> {
    sift_pg_base::pg::frame::global::result_out(pg::NodeInfo::default(), |out| {
        *out = pg::inspect_node(node)?;
        Ok(())
    })
}
/// The values of an array constant, sorted, kept for the plan that reads them.
///
/// # Safety
/// The values are not used past planning.
fn sorted_keys<'p>(const_datum: u64, et: u32) -> Result<&'p [i64], SiftError> {
    unsafe {
        let (mut plan, mut cx) = (0u64, ptr::null_mut());
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_col_plan_memo(&mut plan, &mut cx, &mut eb);
        check_host_st(st, &eb)?;
        let ra = pg::datum_get_array_type_p(const_datum, false)?;
        let arr_ptr = ra.0.cast::<u8>();
        let arr_sz = ra.2 as usize;
        if !cx.is_null() {
            let hit = SET_MEMO.with(|cell| {
                let mut st = cell.borrow_mut();
                if plan != st.memo_plan {
                    st.used = 0;
                    st.memo_plan = plan;
                }
                for i in 0..st.used {
                    let e = st.entries[i];
                    if e.arr_sz == arr_sz
                        && crate::guard::opt_slice(e.arr, arr_sz) == crate::guard::opt_slice(arr_ptr, arr_sz)
                    {
                        return Some((e.keys, e.nkeys));
                    }
                }
                None
            });
            if let Some(pair) = hit {
                return Ok(crate::guard::opt_slice(pair.0, pair.1.max(0) as usize));
            }
        }
        let rd = pg::datum_get_array_type_p(const_datum, true)?;
        let el = rd.4.cast::<usize>();
        let nl = rd.5.cast::<bool>();
        let n = rd.6.max(0) as usize;
        let alloc_cx = if !cx.is_null() { cx } else { crate::pg::mcxt_current() };
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(alloc_cx);
        let vals_res = palloc_cur(n.max(1) * size_of::<i64>(), false);
        drop(_old_mcxt);
        let vals = vals_res?.as_mut_ptr().cast::<i64>();
        let val_sl = crate::guard::opt_slice_mut(vals, n);
        let (nl_sl, el_sl) = (crate::guard::opt_slice(nl, n), crate::guard::opt_slice(el, n));
        let mut m = 0usize;
        for (&is_null, &d) in nl_sl.iter().zip(el_sl) {
            if !is_null {
                val_sl[m] = match et {
                    INT2OID => (d as i16) as i64,
                    INT4OID | DATEOID => (d as i32) as i64,
                    _ => d as i64,
                };
                m += 1;
            }
        }
        if m > 1 {
            val_sl[..m].sort_unstable();
        }
        let _ = pg::count_sorts();
        if !cx.is_null() {
            let need_save = SET_MEMO.with(|cell| cell.borrow().used < 4);
            if need_save {
                let _old2_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                let copy_res = palloc_cur(arr_sz, false);
                drop(_old2_mcxt);
                let arr_copy = copy_res?.as_mut_ptr().cast::<u8>();
                sift_pg_base::guard::copy_opt(arr_ptr, arr_copy, arr_sz);
                SET_MEMO.with(|cell| {
                    let mut st = cell.borrow_mut();
                    if st.used < 4 {
                        let idx = st.used;
                        st.entries[idx] = SetMemoEntry { arr: arr_copy, arr_sz, keys: vals, nkeys: m as i32 };
                        st.used += 1;
                    }
                });
            }
        }
        Ok(crate::guard::opt_slice(vals, m))
    }
}
/// The range, or the sorted set of values, that a clause confines a column to.
#[derive(Copy, Clone)]
struct ClauseRange<'p> {
    lo: i64,
    hi: i64,
    set: Option<&'p [i64]>,
}
fn clause_range<'p>(
    root: &HostPlannerInfo,
    opfamily: u32,
    clause: Option<PgRef<'p, Node>>,
) -> Result<Option<ClauseRange<'p>>, SiftError> {
    let ni = node_inspect(clause);
    let tag = ni.0;
    if tag != TAG_OPER_EXPR && tag != TAG_SAO_EXPR {
        return Ok(None);
    }
    let opno = ni.1;
    let (left, right) = list_pair(ni.args());
    let (strat, ctype, cval, ltype, rtype) = unsafe {
        let strat = pg::get_op_opfamily_strategy(opno, opfamily)? as i32;
        let right = pg::estimate_expression_value(root, right.as_ptr().cast::<sift_abi::PgNode>().as_ref())?;
        let ri = node_inspect(PgRef::from_raw(right.cast()));
        if ri.0 != TAG_CONST || ri.4 {
            return Ok(None);
        }
        let (ctype, cval) = (ri.1, ri.6);
        let ltype = sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::exprType(left.as_ptr().cast()))?;
        let rtype = if tag == TAG_OPER_EXPR { ctype } else { pg::get_element_type(ctype)? };
        (strat, ctype, cval, ltype, rtype)
    };
    let mut range = ClauseRange { lo: i64::MIN, hi: i64::MAX, set: None };
    let rx = pg::xtime_pair(ltype, rtype, false, 0, 0)?;
    if rx.0 {
        if tag != TAG_OPER_EXPR {
            return Ok(None);
        }
        let rxb = pg::xtime_pair(ltype, ctype, true, cval, strat)?;
        if rxb.1 != 1 {
            return Ok(None);
        }
        apply_bound(rxb.2, rxb.3, &mut range.lo, &mut range.hi);
        return Ok(Some(range));
    }
    if tag == TAG_OPER_EXPR {
        let v = match ctype {
            INT2OID => (cval as i16) as i64,
            INT4OID | DATEOID => (cval as i32) as i64,
            INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => cval as i64,
            _ => return Ok(None),
        };
        apply_bound(strat, v, &mut range.lo, &mut range.hi);
        return Ok(Some(range));
    }
    let et = pg::datum_get_array_type_p(cval, false)?.1;
    if strat != BT_EQUAL || !matches!(et, INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID) {
        return Ok(None);
    }
    range.set = Some({ sorted_keys(cval, et)? });
    Ok(Some(range))
}
fn prefix_clause(args: PgListRef<'_, Node>, strategy: i32) -> Result<bool, SiftError> {
    unsafe {
        if strategy != i32::from(COL_STRAT_LIKE) && strategy != COL_STRAT_STARTS_WITH {
            return Ok(false);
        }
        if args.len() != 2 {
            return Ok(false);
        }
        let ci = node_inspect(args.get(1));
        if ci.0 != TAG_CONST || ci.4 || ci.1 != TEXTOID {
            return Ok(false);
        }
        let rt = pg::scan_datum_get_text_pp(ci.6)?;
        let len = rt.1 as usize;
        if len == 0 {
            return Ok(false);
        }
        if strategy == COL_STRAT_STARTS_WITH {
            return Ok(true);
        }
        let b0 = *rt.0.cast::<u8>();
        Ok(b0 != b'%' && b0 != b'_' && b0 != b'\\')
    }
}
fn ios_var_columns(index: &PlanIndex<'_>, rel: &PlanRel<'_>) -> Result<c_int, SiftError> {
    let used = Attnos::read_by(rel, rel.relid)?;
    let text = index.collations.iter().zip(index.keys).filter(|(coll, key)| **coll != 0 && used.contains(**key));
    Ok(text.count() as c_int)
}
/// The selectivity of the restrictions of `path` taken together.
pub(crate) fn sift_cpg_amcost_range_sel(
    root: &HostPlannerInfo,
    path: PgRef<'_, Node>,
    clauses: &[PgRef<'_, Node>],
) -> Result<f64, SiftError> {
    unsafe {
        let info = pg::path_info(&*path.as_ptr().cast());
        let index = pg::index_info(info.index, false, false);
        let relid = pg::scan_relation_info(&*index.0, false, None).6;
        let mut list = ptr::null_mut();
        for &clause in clauses {
            list = sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::lappend(list, clause.as_ptr().cast()))?;
        }
        let root = ptr::from_ref(root).cast_mut();
        let selectivity = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::server::clauselist_selectivity(root, list.cast(), relid as i32, 0, ptr::null_mut())
        });
        crate::pg::ast::list_free(list.cast());
        selectivity
    }
}
/// What the cost of a scan of `path` is computed from.
pub(crate) fn sift_cpg_amcost_extract<'p>(
    root: &'p HostPlannerInfo,
    path: PgRef<'p, Node>,
    loop_count: f64,
) -> Result<CostInput<'p>, SiftError> {
    unsafe {
        let env = cost_env();
        let info = pg::path_info(&*path.as_ptr().cast());
        let index_node = PgRef::from_raw(info.index.as_ptr().cast::<Node>());
        let index = plan_index(index_node.ok_or_else(|| SiftError::invariant("a path without its index"))?)?;
        let rel =
            plan_rel(PgRef::from_raw(index.rel.as_ptr().cast()).ok_or_else(|| SiftError::invariant("missing rel"))?);
        let root_ptr = ptr::from_ref(root).cast_mut();
        let irel = OpenRel::<IndexRel>::open(index.oid, LockMode::ACCESS_SHARE)?;
        let mut options = pg_leaf!(RootOptions; i32s_0: 2, p0: irel.as_ptr());
        let mut out = CostInput::default();
        if is_scope_journal_rel(&irel)? || scope_journal_managed(index.oid)? {
            out.skip_stale = true;
            return Ok(out);
        }
        options.try_call()?;
        if options.b4 {
            out.skip_stale = true;
            return Ok(out);
        }
        let generic = pg::genericcostestimate(root, &mut *path.as_ptr().cast(), loop_count)?;
        let (mut num_index_tuples, mut index_sel, num_sa_scans) = generic;
        let mut handed = 0.0f64;
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_col_handed_sel(root_ptr.cast(), path.as_ptr().cast(), false, &mut handed, &mut eb);
        check_host_st(st, &eb)?;
        if index_sel > 0.0 {
            num_index_tuples *= handed / index_sel;
        }
        index_sel = handed;
        out.scale = env.cpu_operator_cost / 0.0025 / SIFT_COST_COL_US_PER_UNIT;
        out.num_index_tuples = num_index_tuples;
        out.index_selectivity = index_sel;
        out.num_sa_scans = num_sa_scans;
        out.rel_pages = rel.pages;
        out.rel_tuples = rel.tuples;
        out.index_pages = index.pages;
        out.seq_page_cost = env.seq_page_cost;
        out.cpu_tuple_cost = env.cpu_tuple_cost;
        out.cpu_index_tuple_cost = env.cpu_index_tuple_cost;
        out.nkeycolumns = index.nkeys as c_int;
        out.is_index_scan = info.scan;
        out.is_index_only = info.only;
        let scan = crate::amscan::pg::col_rel_scan_info(&irel)?;
        if info.direction != 0 && !info.keys.as_ptr().is_null() {
            let mut pair = false;
            let mut first_expr = ptr::null_mut();
            if let Some(te) = index.targets.get(0) {
                let (expr, name) = pg::resname(&*te.as_ptr().cast());
                first_expr = expr.map_or(ptr::null_mut(), |n| n.as_ptr());
                pair = name.is_some_and(|name| name.to_bytes() == b"sift_ordered_pair_scan");
            }
            let leaf = scan.first_leaf(1);
            let pagg = options.p4.cast::<SiftCPaggSpecC>();
            out.is_ordered = true;
            out.ordered_whole =
                pair || (leaf >= 0 && !pagg.is_null() && (*pagg).glayout[leaf as usize] == F1_CGORD_OL_WHOLE);
            out.ordered_groups = if pair && !info.clauses.is_empty() {
                1.0
            } else if pair {
                pg::group_count(root, first_expr.cast::<sift_abi::PgNode>().as_ref(), rel.tuples.max(1.0))?
                    .min(num_index_tuples)
            } else {
                0.0
            };
            return Ok(out);
        }
        out.first = (0..=index.nkeys).map(|att| scan.first_leaf(att)).collect();
        let (stats, zones, _, _) = leaf_cache_entry(&irel, None)?;
        out.ls = crate::guard::opt_slice(stats, options.i32s_5.max(0) as usize);
        out.z = zones.cast::<SiftColZonesC>().as_ref();
        drop(irel);
        out.ios_var_cols = if out.is_index_only { ios_var_columns(&index, &rel)? } else { 0 };
        let query = pg::query_info(root);
        if query.unplanned_parent {
            for ic in info.clauses.iter().flatten() {
                let (_, quals) = pg::indexquals(&*ic.as_ptr().cast());
                for ri in PgListRef::<Node>::from_raw(quals.cast()).iter().flatten() {
                    let (clause, ..) = pg::pseudoconstant(&*ri.as_ptr().cast());
                    let clause = clause.map_or(ptr::null_mut(), |n| n.as_ptr());
                    if pg::f1a1_exec_param_of_parent(clause.cast::<sift_abi::PgNode>().as_ref(), root)? {
                        out.rescan = 0.9 * (rel.pages * env.seq_page_cost + rel.tuples * env.cpu_tuple_cost);
                    }
                }
            }
        }
        for ic in info.clauses.iter().flatten() {
            let (col, quals) = pg::indexquals(&*ic.as_ptr().cast());
            let (leaf, opfamily) = (out.first[(col + 1) as usize], index.opfamilies[col as usize]);
            for ri in PgListRef::<Node>::from_raw(quals.cast()).iter().flatten() {
                out.quals.push(cost_qual(root, &rel, &out, ri, col, leaf, opfamily)?);
            }
        }
        Ok(out)
    }
}
/// One restriction `ri` on the column `col`.
fn cost_qual<'p>(
    root: &HostPlannerInfo,
    rel: &PlanRel<'_>,
    input: &CostInput<'p>,
    ri: PgRef<'p, Node>,
    col: c_int,
    leaf: c_int,
    opfamily: u32,
) -> Result<CostQual<'p>, SiftError> {
    unsafe {
        let (clause, ..) = pg::pseudoconstant(&*ri.as_ptr().cast());
        let clause = clause.and_then(|n| PgRef::from_raw(n.as_ptr().cast::<Node>()));
        let ci = node_inspect(clause);
        let tag = ci.0;
        let opno = if tag == TAG_OPER_EXPR || tag == TAG_SAO_EXPR { ci.1 } else { 0 };
        let is_op = tag == TAG_OPER_EXPR;
        let is_sao = tag == TAG_SAO_EXPR;
        let strategy = if opno != 0 { pg::get_op_opfamily_strategy(opno, opfamily)? as i32 } else { 0 };
        let mut q = CostQual {
            col,
            leaf,
            strategy,
            is_op,
            is_sao,
            is_nulltest: tag == TAG_NULL_TEST,
            use_or: is_sao && ci.4,
            is_prefix: is_op && prefix_clause(ci.args(), strategy)?,
            sel: pg::clause_selectivity(root, &*ri.as_ptr().cast(), rel.relid)?,
            arr_len: 1.0,
            ri: Some(ri),
            ..Default::default()
        };
        if is_sao {
            let values = ci.args().get(1).map_or(ptr::null_mut(), |n| n.as_ptr());
            q.arr_len = pg::array_length(root, values.cast::<sift_abi::PgNode>().as_ref())?;
        }
        let Some(zones) = input.z else { return Ok(q) };
        if leaf < 0
            || leaf >= zones.ncols
            || crate::guard::opt_slice(zones.lo, zones.ncols as usize)[leaf as usize].is_null()
        {
            return Ok(q);
        }
        (q.lo, q.hi) = (i64::MIN, i64::MAX);
        if let Some(range) = clause_range(root, opfamily, clause)? {
            (q.has_range, q.lo, q.hi, q.set) = (true, range.lo, range.hi, range.set);
        } else if q.is_op && ci.args().len() == 2 && q.strategy == BT_EQUAL {
            let varies = |at| node_inspect(ci.args().get(at)).0 != TAG_CONST;
            q.is_param_eq = varies(0) && varies(1);
        }
        Ok(q)
    }
}
fn apply_bound(strat: i32, v: i64, lo: &mut i64, hi: &mut i64) {
    match strat {
        BT_LESS => *hi = v.saturating_sub(1),
        BT_LESS_EQUAL => *hi = v,
        BT_EQUAL => {
            *lo = v;
            *hi = v;
        }
        BT_GREATER => *lo = v.saturating_add(1),
        BT_GREATER_EQUAL => *lo = v,
        _ => {}
    }
}
