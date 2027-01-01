use crate::abi::consts;
use crate::pg::NodeOpt;
use crate::pg::planner_node;
use crate::plan::host::client::{fd_batch, fd_get, fd_ptr, node_tags, read};
use crate::plan::host::inspect;
pub use crate::plan::host::join::u2p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_pg_agg_exec::abi::win_topn;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
#[cfg(feature = "host-pg")]
pub mod catalog;
#[cfg(feature = "host-pg")]
mod planner;
#[cfg(feature = "host-pg")]
pub mod set;
pub(crate) use planner::*;
#[cfg(feature = "host-pg")]
pub mod throwing;

use crate::plan::host::fields::*;

#[inline]
pub fn pl_jc(jt: u64) -> u64 {
    match jt {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        _ => 9,
    }
}

#[inline]
pub fn pl_sc(st: u64) -> u64 {
    match st {
        0 => 0,
        1 => 1,
        2 => 2,
        4 => 3, // EXPR_SUBLINK
        n if n == u64::from(consts::ARRAY_SUBLINK) => 4,
        7 => 5, // CTE_SUBLINK
        _ => 9,
    }
}

#[inline]
pub fn pl_tag_code(n: Option<PgRef<'_, sys::Node>>) -> u64 {
    let n = n.as_ptr().cast::<PgNode>().cast_const();
    if n.is_null() {
        return 0;
    }
    sift_pg_sys::pg_rewrite_tag_code(read::node_tag(n.cast_mut()) as usize)
}

pub(crate) fn boolean(a: Option<PgRef<'_, sys::BoolExpr>>) -> [u64; 4] {
    let bop = read::bool_op(a);
    let args = read::bool_args(a).cast::<c_void>();
    [
        if bop == 0 {
            0
        } else if bop == 1 {
            1
        } else {
            2
        },
        (args) as usize as u64,
        0,
        0,
    ]
}

pub(crate) fn aggregate_options(a: Option<PgRef<'_, sys::Aggref>>) -> [u64; 4] {
    let borrowed = a;
    let a = a.as_ptr().cast::<PgNode>();
    let [at, ds, or, lvl, kd, st, va, da] = [
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_AGGREF_AGGARGTYPES),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_AGGREF_AGGDISTINCT),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_AGGREF_AGGORDER),
        read::agg_levelsup(borrowed),
        read::agg_kind(borrowed),
        read::agg_star(borrowed),
        read::agg_variadic(borrowed),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_AGGREF_AGGDIRECTARGS),
    ];
    let fl = lvl
        | (u64::from(kd != u64::from(b'n')) << 16)
        | (u64::from(st != 0) << 24)
        | (u64::from(va != 0) << 25)
        | (u64::from(da != 0) << 26)
        | ((kd & 0xFF) << 32);
    [at, ds, or, fl]
}

pub(crate) fn aggregate_position(a: Option<PgRef<'_, sys::Aggref>>) -> [u64; 4] {
    let borrowed = a;
    let a = a.as_ptr().cast::<PgNode>();
    let [da, loc, ano] = [
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_AGGREF_AGGDIRECTARGS),
        read::agg_location(borrowed),
        read::agg_no(borrowed),
    ];
    [da, loc, ano & 0xFFFF_FFFF, 0]
}

pub(crate) fn set_operation(a: Option<PgRef<'_, sys::SetOperationStmt>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let sop = fd_get(p, FD_SETOPERATIONSTMT_OP);
    let all = fd_get(p, FD_SETOPERATIONSTMT_ALL);
    let l = fd_get(p, FD_SETOPERATIONSTMT_LARG);
    let r = fd_get(p, FD_SETOPERATIONSTMT_RARG);
    let ct = fd_get(p, FD_SETOPERATIONSTMT_COLTYPES);
    [u64::from(sop == 1) | (u64::from(all != 0) << 8), l, r, ct]
}

pub(crate) fn set_columns(a: Option<PgRef<'_, sys::SetOperationStmt>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let tm = fd_get(p, FD_SETOPERATIONSTMT_COLTYPMODS);
    let co = fd_get(p, FD_SETOPERATIONSTMT_COLCOLLATIONS);
    let gc = fd_get(p, FD_SETOPERATIONSTMT_GROUPCLAUSES);
    [tm, co, gc, 0]
}

pub(crate) fn sort_group(a: u64) -> [u64; 4] {
    sort_group_fields(planner_node(&u2p(a).cast()))
}
pub(crate) fn sort_group_fields(p: Option<PgRef<'_, sys::SortGroupClause>>) -> [u64; 4] {
    let p = p.as_ptr().cast::<PgNode>().cast_const();
    let rf = fd_get(p, FD_SORTGROUPCLAUSE_TLESORTGROUPREF);
    let eq = fd_get(p, FD_SORTGROUPCLAUSE_EQOP);
    let so = fd_get(p, FD_SORTGROUPCLAUSE_SORTOP);
    let nf = fd_get(p, FD_SORTGROUPCLAUSE_NULLS_FIRST);
    let hb = fd_get(p, FD_SORTGROUPCLAUSE_HASHABLE);
    [rf, eq, so, u64::from(nf != 0) | (u64::from(hb != 0) << 1)]
}

pub(crate) fn cte(a: u64) -> [u64; 4] {
    let p = u2p(a).cast_const();
    let nm = fd_get(p, FD_COMMONTABLEEXPR_CTENAME);
    let q = fd_get(p, FD_COMMONTABLEEXPR_CTEQUERY);
    let mat = fd_get(p, FD_COMMONTABLEEXPR_CTEMATERIALIZED);
    let rec = fd_get(p, FD_COMMONTABLEEXPR_CTERECURSIVE);
    let rc = fd_get(p, FD_COMMONTABLEEXPR_CTEREFCOUNT);
    [
        nm,
        q,
        (if mat == 1 {
            1
        } else if mat == 2 {
            2
        } else {
            0
        }) | (u64::from(rec != 0) << 8),
        rc,
    ]
}

pub(crate) fn parameter(a: Option<PgRef<'_, sys::Param>>) -> [u64; 4] {
    let [pk, pid, pty] = [read::param_kind(a), read::param_id(a), read::param_type(a)];
    [if pk <= 2 { pk } else { 9 }, pid, pty, 0]
}

pub(crate) fn relabel(a: Option<PgRef<'_, sys::RelabelType>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    fd_batch(
        p,
        [FD_RELABELTYPE_ARG, FD_RELABELTYPE_RESULTTYPE, FD_RELABELTYPE_RESULTTYPMOD, FD_RELABELTYPE_RESULTCOLLID],
    )
}

pub(crate) fn coerce_io(a: Option<PgRef<'_, sys::CoerceViaIO>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let arg = fd_get(p, FD_COERCEVIAIO_ARG);
    let rt = fd_get(p, FD_COERCEVIAIO_RESULTTYPE);
    let rc = fd_get(p, FD_COERCEVIAIO_RESULTCOLLID);
    [arg, rt, 0, rc]
}

pub(crate) fn case_expr(a: Option<PgRef<'_, sys::CaseExpr>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let arg = fd_get(p, FD_CASEEXPR_ARG);
    let args = fd_get(p, FD_CASEEXPR_ARGS);
    let def = fd_get(p, FD_CASEEXPR_DEFRESULT);
    let ct = fd_get(p, FD_CASEEXPR_CASETYPE);
    let cc = fd_get(p, FD_CASEEXPR_CASECOLLID);
    [arg, args, def, ct | (cc << 32)]
}

pub(crate) fn case_when(a: Option<PgRef<'_, sys::CaseWhen>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let e = fd_get(p, FD_CASEWHEN_EXPR);
    let res = fd_get(p, FD_CASEWHEN_RESULT);
    [e, res, 0, 0]
}

pub(crate) fn arguments(a: Option<PgRef<'_, sys::Node>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    match node_tags(p, false).1 {
        46 => {
            let el = fd_get(p, FD_ARRAYEXPR_ELEMENTS);
            let et = fd_get(p, FD_ARRAYEXPR_ELEMENT_TYPEID);
            let md = fd_get(p, FD_ARRAYEXPR_MULTIDIMS);
            [el, et, md, 0]
        }
        51 => [fd_get(p, FD_ROWEXPR_ARGS), 0, 0, 0],
        50 => [fd_get(p, FD_COLLATEEXPR_ARG), 0, 0, 0],
        18 => [fd_get(p, FD_COALESCEEXPR_ARGS), 0, 0, 0],
        39 => [fd_get(p, FD_NULLIFEXPR_ARGS), 0, 0, 0],
        _ => [0; 4],
    }
}

pub(crate) fn comparison(a: Option<PgRef<'_, sys::Node>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    if node_tags(p, false).1 == 14 {
        fd_batch(
            p,
            [
                FD_SCALARARRAYOPEXPR_OPNO,
                FD_SCALARARRAYOPEXPR_INPUTCOLLID,
                FD_SCALARARRAYOPEXPR_ARGS,
                FD_SCALARARRAYOPEXPR_USEOR,
            ],
        )
    } else {
        let on = fd_get(p, FD_DISTINCTEXPR_OPNO);
        let ic = fd_get(p, FD_DISTINCTEXPR_INPUTCOLLID);
        let args = fd_get(p, FD_DISTINCTEXPR_ARGS);
        [on, ic, args, 0]
    }
}

pub(crate) fn row_compare(a: Option<PgRef<'_, sys::RowCompareExpr>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let rk = a.map_or(0, |n| inspect::row_kind(n));
    let opf = fd_get(p, FD_ROWCOMPAREEXPR_OPFAMILIES);
    let la = fd_get(p, FD_ROWCOMPAREEXPR_LARGS);
    let rarg = fd_get(p, FD_ROWCOMPAREEXPR_RARGS);
    [
        match rk {
            1 => 1,
            2 => 2,
            4 => 3,
            5 => 4,
            _ => 0,
        },
        opf,
        la,
        rarg,
    ]
}

pub(crate) fn row_collations(a: Option<PgRef<'_, sys::RowCompareExpr>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    [fd_get(p, FD_ROWCOMPAREEXPR_INPUTCOLLIDS), 0, 0, 0]
}

pub(crate) fn placeholder(a: Option<PgRef<'_, sys::PlaceHolderVar>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    fd_batch(
        p,
        [
            FD_PLACEHOLDERVAR_PHEXPR,
            FD_PLACEHOLDERVAR_PHRELS,
            FD_PLACEHOLDERVAR_PHNULLINGRELS,
            FD_PLACEHOLDERVAR_PHLEVELSUP,
        ],
    )
}

pub(crate) fn window_function(a: u64) -> [u64; 4] {
    let p = u2p(a).cast_const();
    let fnid = fd_get(p, FD_WINDOWFUNC_WINFNOID);
    let ty = fd_get(p, FD_WINDOWFUNC_WINTYPE);
    let wr = fd_get(p, FD_WINDOWFUNC_WINREF);
    let wa = fd_get(p, FD_WINDOWFUNC_WINAGG);
    let ws = fd_get(p, FD_WINDOWFUNC_WINSTAR);
    let args = fd_get(p, FD_WINDOWFUNC_ARGS);
    let flt = fd_get(p, FD_WINDOWFUNC_AGGFILTER);
    [fnid | (ty << 32), wr | (u64::from(wa != 0) << 32) | (u64::from(ws != 0) << 33), args, flt]
}

pub(crate) fn window_collation(a: Option<PgRef<'_, sys::WindowFunc>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let wc = fd_get(p, FD_WINDOWFUNC_WINCOLLID);
    let ic = fd_get(p, FD_WINDOWFUNC_INPUTCOLLID);
    let loc = fd_get(p, FD_WINDOWFUNC_LOCATION);
    [wc, ic, loc, 0]
}

pub(crate) fn window_clause(a: u64) -> [u64; 4] {
    let p = u2p(a).cast_const();
    let wr = fd_get(p, FD_WINDOWCLAUSE_WINREF);
    let fo = fd_get(p, FD_WINDOWCLAUSE_FRAMEOPTIONS);
    let pc = fd_get(p, FD_WINDOWCLAUSE_PARTITIONCLAUSE);
    let oc = fd_get(p, FD_WINDOWCLAUSE_ORDERCLAUSE);
    let so = fd_ptr(p, FD_WINDOWCLAUSE_STARTOFFSET);
    let eo = fd_ptr(p, FD_WINDOWCLAUSE_ENDOFFSET);
    [wr | ((fo & 0xFFFF_FFFF) << 32), pc, oc, u64::from(!so.is_null()) | (u64::from(!eo.is_null()) << 1)]
}

pub(crate) fn window_offsets(a: Option<PgRef<'_, sys::WindowClause>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let so = fd_get(p, FD_WINDOWCLAUSE_STARTOFFSET);
    let eo = fd_get(p, FD_WINDOWCLAUSE_ENDOFFSET);
    [so, eo, 0, 0]
}

pub(crate) fn interval(a: *mut PgNode) -> [u64; 4] {
    let p = a.cast_const();
    let interval = inspect::interval(p.cast_mut());
    [interval.infinite, interval.month, interval.day, interval.time]
}

pub(crate) fn subplan(a: Option<PgRef<'_, sys::SubPlan>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let st = fd_get(p, FD_SUBPLAN_SUBLINKTYPE);
    let pid = fd_get(p, FD_SUBPLAN_PLAN_ID);
    let nm = fd_get(p, FD_SUBPLAN_PLAN_NAME);
    let uh = fd_get(p, FD_SUBPLAN_USEHASHTABLE);
    [pl_sc(st), pid, nm, uh]
}

pub(crate) fn subplan_inputs(a: u64) -> [u64; 4] {
    let p = u2p(a).cast_const();
    fd_batch(p, [FD_SUBPLAN_TESTEXPR, FD_SUBPLAN_ARGS, FD_SUBPLAN_SETPARAM, FD_SUBPLAN_STARTUP_COST])
}

pub(crate) fn subplan_cost(a: Option<PgRef<'_, sys::SubPlan>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    [fd_get(p, FD_SUBPLAN_PER_CALL_COST), 0, 0, 0]
}

pub(crate) fn special_join(a: u64) -> [u64; 4] {
    let p = u2p(a).cast_const();
    let oj = fd_get(p, FD_SPECIALJOININFO_OJRELID);
    let jt = fd_get(p, FD_SPECIALJOININFO_JOINTYPE);
    let ml = fd_get(p, FD_SPECIALJOININFO_MIN_LEFTHAND);
    let mr = fd_get(p, FD_SPECIALJOININFO_MIN_RIGHTHAND);
    [oj | (pl_jc(jt) << 32), ml, mr, 0]
}

pub(crate) fn restriction(a: u64) -> [u64; 4] {
    let p = u2p(a).cast_const();
    let cl = fd_get(p, FD_RESTRICTINFO_CLAUSE);
    let pc = fd_get(p, FD_RESTRICTINFO_PSEUDOCONSTANT);
    let pd = fd_get(p, FD_RESTRICTINFO_IS_PUSHED_DOWN);
    let sl = fd_get(p, FD_RESTRICTINFO_SECURITY_LEVEL);
    let orel = fd_get(p, FD_RESTRICTINFO_OUTER_RELIDS);
    let crel = fd_get(p, FD_RESTRICTINFO_CLAUSE_RELIDS);
    [cl, u64::from(pc != 0) | (u64::from(pd != 0) << 1) | (sl << 8), orel, crel]
}

pub(crate) fn grouping_function(a: Option<PgRef<'_, sys::GroupingFunc>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let rf = fd_get(p, FD_GROUPINGFUNC_REFS);
    let lv = fd_get(p, FD_GROUPINGFUNC_AGGLEVELSUP);
    [rf, lv, 0, 0]
}

pub(crate) fn json_expr(a: Option<PgRef<'_, sys::JsonExpr>>) -> [*mut PgNode; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let fe = fd_ptr(p, FD_JSONEXPR_FORMATTED_EXPR);
    let ps = fd_ptr(p, FD_JSONEXPR_PATH_SPEC);
    let pv = fd_ptr(p, FD_JSONEXPR_PASSING_VALUES);
    [fe, ps, pv, ptr::null_mut()]
}

pub(crate) fn json_defaults(a: Option<PgRef<'_, sys::JsonExpr>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let oe = fd_ptr(p, FD_JSONEXPR_ON_EMPTY);
    let oer = fd_ptr(p, FD_JSONEXPR_ON_ERROR);
    [
        u64::from(!oe.is_null()),
        if !oe.is_null() { fd_get(oe, FD_JSONBEHAVIOR_EXPR) } else { 0 },
        u64::from(!oer.is_null()),
        if !oer.is_null() { fd_get(oer, FD_JSONBEHAVIOR_EXPR) } else { 0 },
    ]
}

pub(crate) fn range_function(a: Option<PgRef<'_, sys::RangeTblFunction>>) -> [*mut PgNode; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    [fd_ptr(p, FD_RANGETBLFUNCTION_FUNCEXPR), ptr::null_mut(), ptr::null_mut(), ptr::null_mut()]
}

pub(crate) fn alternative_plans(a: NodeOpt<'_>) -> PgListRef<'_, PgNode> {
    let plans = fd_ptr(a.as_ptr(), FD_ALTERNATIVESUBPLAN_SUBPLANS);
    // SAFETY: the alternative subplan owns this list of subplans.
    unsafe { PgListRef::from_raw(plans.cast()) }
}

pub(crate) fn string_value(a: Option<PgRef<'_, sys::String>>) -> [*mut PgNode; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    [inspect::string_value(p.cast_mut()), ptr::null_mut(), ptr::null_mut(), ptr::null_mut()]
}

pub(crate) fn group_having(extra: PgRef<'_, PgNode>) -> Option<PgRef<'_, sift_pg_sys::Node>> {
    let qual = fd_ptr(extra.as_ptr().cast(), FD_GROUPPATHEXTRADATA_HAVINGQUAL);
    // SAFETY: the HAVING clause lives with the grouping inputs.
    unsafe { PgRef::from_raw(qual.cast()) }
}

pub(crate) fn equivalence_class(a: u64) -> [u64; 4] {
    let p = u2p(a).cast_const();
    let hc = fd_get(p, FD_EQUIVALENCECLASS_EC_HAS_CONST);
    let hv = fd_get(p, FD_EQUIVALENCECLASS_EC_HAS_VOLATILE);
    let opf = fd_get(p, FD_EQUIVALENCECLASS_EC_OPFAMILIES);
    let co = fd_get(p, FD_EQUIVALENCECLASS_EC_COLLATION);
    let ms = fd_get(p, FD_EQUIVALENCECLASS_EC_MEMBERS);
    [u64::from(hc != 0) | (u64::from(hv != 0) << 1), opf, co, ms]
}

pub(crate) fn member(a: Option<PgRef<'_, sys::EquivalenceMember>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    fd_batch(
        p,
        [
            FD_EQUIVALENCEMEMBER_EM_EXPR,
            FD_EQUIVALENCEMEMBER_EM_DATATYPE,
            FD_EQUIVALENCEMEMBER_EM_IS_CHILD,
            FD_EQUIVALENCEMEMBER_EM_RELIDS,
        ],
    )
}

pub(crate) fn pathkey(a: Option<PgRef<'_, sys::PathKey>>) -> [u64; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let opf = fd_get(p, FD_PATHKEY_PK_OPFAMILY);
    let nf = fd_get(p, FD_PATHKEY_PK_NULLS_FIRST);
    let ec = fd_ptr(p, FD_PATHKEY_PK_ECLASS);
    let co = fd_get(ec, FD_EQUIVALENCECLASS_EC_COLLATION);
    let ms = fd_get(ec, FD_EQUIVALENCECLASS_EC_MEMBERS);
    [opf | (u64::from(nf != 0) << 32), co, ms, (ec) as usize as u64]
}

pub(crate) fn append_relation(a: *mut PgNode) -> [u64; 4] {
    let p = a.cast_const();
    let pr = fd_get(p, FD_APPENDRELINFO_PARENT_RELID);
    let cr = fd_get(p, FD_APPENDRELINFO_CHILD_RELID);
    let tv = fd_get(p, FD_APPENDRELINFO_TRANSLATED_VARS);
    [pr, cr, tv, 0]
}

pub(crate) fn index(node: Option<PgRef<'_, sys::IndexOptInfo>>) -> [u64; 4] {
    let node = node.as_ptr().cast::<sift_abi::HostIndexOptInfo>().cast_const();
    let p = node.cast();
    let oid = fd_get(p, FD_INDEXOPTINFO_INDEXOID);
    let am = fd_get(p, FD_INDEXOPTINFO_RELAM);
    let nc = fd_get(p, FD_INDEXOPTINFO_NCOLUMNS);
    let nkc = fd_get(p, FD_INDEXOPTINFO_NKEYCOLUMNS);
    let po = fd_get(p, FD_INDEXOPTINFO_PREDOK);
    let uq = fd_get(p, FD_INDEXOPTINFO_UNIQUE);
    let im = fd_get(p, FD_INDEXOPTINFO_IMMEDIATE);
    let hy = fd_get(p, FD_INDEXOPTINFO_HYPOTHETICAL);
    let sa = fd_get(p, FD_INDEXOPTINFO_AMSEARCHARRAY);
    let ip = fd_get(p, FD_INDEXOPTINFO_INDEXPRS);
    let pd = fd_get(p, FD_INDEXOPTINFO_INDPRED);
    [
        oid | (am << 32),
        (nc & 0xFFFF)
            | ((nkc & 0xFFFF) << 16)
            | (u64::from(po != 0) << 32)
            | (u64::from(uq != 0) << 33)
            | (u64::from(im != 0) << 34)
            | (u64::from(hy != 0) << 35)
            | (u64::from(sa != 0) << 36),
        ip,
        pd,
    ]
}

pub(crate) fn plan(node: Option<PgRef<'_, sys::Plan>>) -> [u64; 4] {
    let node = node.as_ptr().cast::<sift_pg_sys::Plan>().cast_const();
    let p = node.cast();
    fd_batch(p, [FD_PLAN_LEFTTREE, FD_PLAN_RIGHTTREE, FD_PLAN_QUAL, FD_PLAN_EXTPARAM])
}

pub(crate) fn scan(node: Option<PgRef<'_, sys::Plan>>) -> [u64; 4] {
    let node = node.as_ptr().cast::<sift_pg_sys::Plan>().cast_const();
    let p = node.cast();
    let (_, _, pt, _, _) = node_tags(p, false);
    let rid = fd_get(p, FD_SCAN_SCANRELID);
    let ch = match pt {
        20 => fd_get(p, FD_CUSTOMSCAN_CUSTOM_PLANS),
        21 => fd_get(p, FD_APPEND_APPENDPLANS),
        22 => fd_get(p, FD_MERGEAPPEND_MERGEPLANS),
        _ => 0,
    };
    let sq = if pt == 7 { fd_get(p, FD_SUBQUERYSCAN_SUBPLAN) } else { 0 };
    [rid, ch, sq, 0]
}

pub(crate) fn planned_statement(a: Option<PgRef<'_, sys::PlannedStmt>>) -> [*mut PgList; 4] {
    let p = a.as_ptr().cast::<PgNode>().cast_const();
    let pt = crate::pg::node_ptr(fd_get(p, FD_PLANNEDSTMT_PLANTREE));
    let sp = crate::pg::node_ptr(fd_get(p, FD_PLANNEDSTMT_SUBPLANS));
    let rt = crate::pg::node_ptr(fd_get(p, FD_PLANNEDSTMT_RTABLE));
    [pt.cast::<PgList>(), sp.cast::<PgList>(), rt.cast::<PgList>(), ptr::null_mut::<PgList>()]
}

pub(crate) fn table(a: NodeOpt<'_>) -> [u64; 4] {
    let p = a.as_ptr().cast_const();
    let rel = inspect::relation_info(p);
    [rel.natts, rel.generated, rel.options, rel.size]
}

pub(crate) fn store_ops(node: *const win_topn::CSiftStoreOps) -> [u64; 4] {
    let p = node.cast();
    fd_batch(p, [FD_SIFTSTOREOPS_ZONE, FD_SIFTSTOREOPS_ORDER, FD_SIFTSTOREOPS_JSONB, FD_SIFTSTOREOPS_SCOPE])
}

pub(crate) fn features(node: *const win_topn::CSiftStoreOps) -> [u64; 4] {
    let features = inspect::features(node.cast());
    [features.zone, features.order, features.json & 0x1F, features.scope & 3]
}

pub(crate) fn schema(a: *mut PgNode) -> [u64; 4] {
    let p = a.cast_const();
    let nc = fd_get(p, FD_SIFTCOLSCHEMA_NCOLS);
    let cn = fd_get(p, FD_SIFTCOLSCHEMA_CONNECTED);
    let cs = fd_get(p, FD_SIFTCOLSCHEMA_COLS);
    [nc, cn, cs, 0]
}

pub(crate) fn column_relation(p: *const PgNode) -> [u64; 4] {
    let sc = fd_get(p, FD_SIFTCOLREL_SCHEMA);
    let na = fd_get(p, FD_SIFTCOLREL_NATTS);
    [sc, na, 0, 0]
}

pub(crate) fn range_prune(a: NodeOpt<'_>) -> [u64; 4] {
    let p = a.as_ptr().cast_const();
    [fd_get(p, FD_SIFTAGGAGGPRICE_RANGE_PRUNE), 0, 0, 0]
}

pub(crate) fn scope_route(a: *mut PgNode) -> [u64; 4] {
    let p = a.cast_const();
    let nx = fd_get(p, FD_SIFTAGGSCOPEROUTE_NEXT);
    let ky = fd_get(p, FD_SIFTAGGSCOPEROUTE_KEYS);
    let sm = fd_get(p, FD_SIFTAGGSCOPEROUTE_SUMMARY_OID);
    [nx, ky, sm, 0]
}

pub(crate) fn relation_source(a: NodeOpt<'_>) -> [u64; 4] {
    let p = a.as_ptr().cast_const();
    fd_batch(
        p,
        [
            FD_SIFTAGGRELSOURCE_RELOID,
            FD_SIFTAGGRELSOURCE_IS_TABLE,
            FD_SIFTAGGRELSOURCE_IX,
            FD_SIFTAGGRELSOURCE_PART_ATT,
        ],
    )
}
pub(crate) fn var(a: Option<PgRef<'_, sys::Var>>) -> [u64; 4] {
    let a = a.as_ptr().cast::<PgNode>();
    [
        read::var_no(a),
        read::var_attno(a),
        read::var_levelsup(a) | (read::var_type(a) << 32),
        read::var_collid(a) | (u64::from(!read::var_nulling(a).is_null()) << 32),
    ]
}
pub(crate) fn var_source(a: Option<PgRef<'_, sys::Var>>) -> [u64; 4] {
    let borrowed = a;
    let a = a.as_ptr().cast::<PgNode>();
    [
        read::var_typmod(a),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_VAR_VARNULLINGRELS),
        read::var_nosyn(borrowed),
        read::var_location(borrowed),
    ]
}
pub(crate) fn constant(a: Option<PgRef<'_, sys::Const>>) -> [u64; 4] {
    [
        read::const_type(a),
        read::const_typmod(a),
        read::const_collid(a)
            | (read::const_isnull(a) << 32)
            | (read::const_byval(a) << 33)
            | ((read::const_len(a) & 0xffff) << 40),
        read::const_value(a),
    ]
}
pub(crate) fn operator(a: Option<PgRef<'_, sys::OpExpr>>) -> [u64; 4] {
    let a = a.as_ptr().cast::<PgNode>();
    [
        read::op_no(a),
        read::op_funcid(a),
        read::op_resulttype(a) | (read::op_inputcollid(a) << 32),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_OPEXPR_ARGS),
    ]
}
pub(crate) fn function(a: Option<PgRef<'_, sys::FuncExpr>>) -> [u64; 4] {
    let borrowed = a;
    let a = a.as_ptr().cast::<PgNode>();
    [
        read::func_id(borrowed),
        read::func_resulttype(borrowed),
        read::func_inputcollid(borrowed),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_FUNCEXPR_ARGS),
    ]
}
pub(crate) fn boolean_test(a: Option<PgRef<'_, sys::BooleanTest>>) -> [u64; 4] {
    let borrowed = a;
    let a = a.as_ptr().cast::<PgNode>();
    [
        read::boolean_test(borrowed),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_BOOLEANTEST_ARG),
        0,
        0,
    ]
}
pub(crate) fn null_test(a: Option<PgRef<'_, sys::NullTest>>) -> [u64; 4] {
    let borrowed = a;
    let a = a.as_ptr().cast::<PgNode>();
    [
        u64::from(read::null_test(borrowed) != 0),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_NULLTEST_ARG),
        read::null_row(borrowed),
        0,
    ]
}
pub(crate) fn sublink(a: Option<PgRef<'_, sys::SubLink>>) -> [u64; 4] {
    let borrowed = a;
    let a = a.as_ptr().cast::<PgNode>();
    [
        pl_sc(read::sublink_type(borrowed)),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_SUBLINK_TESTEXPR),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_SUBLINK_SUBSELECT),
        read::sublink_location(borrowed),
    ]
}
pub(crate) fn aggregate(a: Option<PgRef<'_, sys::Aggref>>) -> [u64; 4] {
    let borrowed = a;
    let a = a.as_ptr().cast::<PgNode>();
    [
        read::agg_fnoid(borrowed) | (read::agg_type(borrowed) << 32),
        read::agg_collid(borrowed) | (read::agg_inputcollid(borrowed) << 32),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_AGGREF_ARGS),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_AGGREF_AGGFILTER),
    ]
}
pub(crate) fn join(a: Option<PgRef<'_, sys::JoinExpr>>) -> [u64; 4] {
    let borrowed = a;
    let a = a.as_ptr().cast::<PgNode>();
    [
        pl_jc(read::join_type(borrowed)) | (read::join_index(borrowed) << 32),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_JOINEXPR_LARG),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_JOINEXPR_RARG),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_JOINEXPR_QUALS),
    ]
}
pub(crate) fn from(a: Option<PgRef<'_, sys::FromExpr>>) -> [u64; 4] {
    let a = a.as_ptr().cast::<PgNode>();
    [
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_FROMEXPR_FROMLIST),
        crate::plan::host::client::fd_get(a, crate::plan::host::fields::FD_FROMEXPR_QUALS),
        0,
        0,
    ]
}
pub(crate) fn target_entry(a: u64) -> [u64; 4] {
    [
        crate::plan::host::client::fd_get(crate::pg::node_ptr(a), crate::plan::host::fields::FD_TARGETENTRY_EXPR),
        read::tle_resno(planner_node(&crate::pg::node_ptr(a))),
        read::tle_sortgroupref(planner_node(&crate::pg::node_ptr(a)))
            | (read::tle_resjunk(planner_node(&crate::pg::node_ptr(a))) << 32),
        crate::plan::host::client::fd_get(crate::pg::node_ptr(a), crate::plan::host::fields::FD_TARGETENTRY_RESNAME),
    ]
}
