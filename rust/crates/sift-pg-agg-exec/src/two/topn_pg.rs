//! Two-level aggregation planner leaf helpers (`sift_two_pg_*`) ported from `postgres/exec/agg/topn.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{CTwoDisjointCell, TwoPlan};
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgBitmapset, PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_host::{SiftError, SqlState};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::error::pg_ereport;
use sift_pg_base::pg::planner::{index_nulls_not_distinct, join_type_code, strip_disable_cost};
use sift_pg_base::pg::{externs as pge, pg_try_call, server as pgs};
use sift_pg_sys::pg::{
    self, AppendRelInfo, CustomPath, Expr, Node, NodeTag, Path, PlannerInfo, RelOptInfo, RestrictInfo, Var,
};

const PVC_RECURSE_AGGREGATES: c_int = 0x0001;
const PVC_RECURSE_WINDOWFUNCS: c_int = 0x0004;
const PVC_RECURSE_PLACEHOLDERS: c_int = 0x0010;
const OUTER_VAR: i32 = 65001;
const INNER_VAR: i32 = 65000;
const TYPECACHE_EQ_OPR: c_int = 0x0001;
const BOOLOID: u32 = 16;
const INT8OID: u32 = 20;
const INT2OID: u32 = 21;
const INT4OID: u32 = 23;
const TEXTOID: u32 = 25;
const VARCHAROID: u32 = 1043;

#[repr(C)]
struct CTwoDisjointCellRaw {
    int_val: i64,
    text_ptr: *const u8,
    text_len: u32,
    typid: u32,
    kind: u8,
    bool_val: bool,
    _pad: [u8; 6],
}

#[repr(C)]
struct CTwoPlanHead {
    root: *mut PlannerInfo,
    input: *mut RelOptInfo,
    rel: *mut RelOptInfo,
    srti: u32,
}

#[repr(C)]
struct TgvDimVarCtx {
    ndims: c_int,
    offs: *mut c_int,
    outer_dim: c_int,
    rels: *mut *mut pg::Bitmapset,
    tlists: *mut *mut pg::List,
    earlier_inner: bool,
}

#[inline]
fn write_status(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { sift_pg_base::guard::write_error(err, &e) },
    }
}

#[inline]
fn list_len(l: *const pg::List) -> usize {
    if l.is_null() { 0 } else { unsafe { sift_pg_sys::pg_list_len(l.cast()).max(0) as usize } }
}

#[inline]
fn list_nth_ptr<T>(l: *const pg::List, i: usize) -> *mut T {
    unsafe { sift_pg_base::pg::list_nth::<T>(l.cast(), i).unwrap_or(ptr::null_mut()) }
}

#[inline]
fn is_dummy_rel(rel: Option<&RelOptInfo>) -> bool {
    let Some(rel) = rel.filter(|r| !r.pathlist.is_null() && list_len(r.pathlist) == 1) else { return false };
    let p = list_nth_ptr::<Node>(rel.pathlist, 0);
    unsafe {
        !p.is_null() && (*p).type_ == NodeTag::T_AppendPath && list_len((*p.cast::<pg::AppendPath>()).subpaths) == 0
    }
}

#[inline]
fn planner_rt_fetch(rti: u32, root: &PlannerInfo) -> *mut pg::RangeTblEntry {
    unsafe {
        opt_slice(root.simple_rte_array, root.simple_rel_array_size.max(0) as usize)
            .get(rti as usize)
            .copied()
            .unwrap_or(ptr::null_mut())
    }
}

#[inline]
fn simple_rel_at(root: &PlannerInfo, rti: usize) -> *mut RelOptInfo {
    unsafe {
        opt_slice(root.simple_rel_array, root.simple_rel_array_size.max(0) as usize)
            .get(rti)
            .copied()
            .unwrap_or(ptr::null_mut())
    }
}

unsafe extern "C-unwind" fn two_has_phv_w(n: *mut Node, cx: *mut c_void) -> bool {
    unsafe {
        !n.is_null()
            && ((*n).type_ == NodeTag::T_PlaceHolderVar || pg::expression_tree_walker_impl(n, Some(two_has_phv_w), cx))
    }
}

unsafe extern "C-unwind" fn two_strip_nulling_m(n: *mut Node, cx: *mut c_void) -> *mut Node {
    unsafe {
        if n.is_null() {
            return ptr::null_mut();
        }
        if (*n).type_ == NodeTag::T_RelabelType {
            return two_strip_nulling_m((*n.cast::<pg::RelabelType>()).arg.cast(), cx);
        }
        if (*n).type_ == NodeTag::T_Var {
            let v = pg::copyObjectImpl(n.cast()).cast::<Var>();
            (*v).varnullingrels = ptr::null_mut();
            return v.cast();
        }
        if (*n).type_ == NodeTag::T_PlaceHolderVar {
            let p = pg::copyObjectImpl(n.cast()).cast::<pg::PlaceHolderVar>();
            (*p).phnullingrels = ptr::null_mut();
            (*p).phexpr = two_strip_nulling_m((*p).phexpr.cast(), cx).cast();
            return p.cast();
        }
        pg::expression_tree_mutator_impl(n, Some(two_strip_nulling_m), cx)
    }
}

#[inline]
fn notclause_arg(q: Option<&Node>) -> *mut Node {
    let Some(q) = q.filter(|q| q.type_ == NodeTag::T_BoolExpr) else { return ptr::null_mut() };
    unsafe {
        let be = &*ptr::from_ref(q).cast::<pg::BoolExpr>();
        if be.boolop == pg::BoolExprType::NOT_EXPR && list_len(be.args) == 1 {
            list_nth_ptr::<Node>(be.args, 0)
        } else {
            ptr::null_mut()
        }
    }
}

fn two_expr_all_side0_c(t: &CTwoPlanHead, e: *mut Node) -> bool {
    unsafe {
        let vars = pg::pull_var_clause(e, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
        (0..list_len(vars)).all(|i| {
            let v = list_nth_ptr::<Var>(vars, i);
            (*v).varlevelsup == 0 && (*v).varattno > 0 && (*v).varno == t.srti as i32
        })
    }
}

unsafe extern "C-unwind" fn two_phvs_m(n: *mut Node, cx: *mut c_void) -> *mut Node {
    unsafe {
        if n.is_null() {
            return ptr::null_mut();
        }
        let t = &*cx.cast::<CTwoPlanHead>();
        if (*n).type_ == NodeTag::T_PlaceHolderVar {
            let p = n.cast::<pg::PlaceHolderVar>();
            if !pg::bms_overlap((*p).phnullingrels, (*t.root).outer_join_rels)
                || (crate::host::agg_node_null_on_null(PgRef::from_raw((*p).phexpr.cast()))
                    && two_expr_all_side0_c(t, (*p).phexpr.cast()))
            {
                return two_phvs_m((*p).phexpr.cast(), cx);
            }
        }
        pg::expression_tree_mutator_impl(n, Some(two_phvs_m), cx)
    }
}

unsafe extern "C-unwind" fn tgv_dim_vars_m(n: *mut Node, cx: *mut c_void) -> *mut Node {
    unsafe {
        if n.is_null() {
            return ptr::null_mut();
        }
        let ctx = &*cx.cast::<TgvDimVarCtx>();
        if (*n).type_ == NodeTag::T_Var {
            let vn = &*n.cast::<Var>();
            if vn.varlevelsup == 0 && vn.varattno > 0 {
                let nd = ctx.ndims.max(0) as usize;
                let (rels, tlists, offs) =
                    (opt_slice(ctx.rels, nd), opt_slice(ctx.tlists, nd), opt_slice(ctx.offs, nd));
                for d in 0..ctx.ndims {
                    let du = d as usize;
                    if !pge::bms_is_member(vn.varno as c_int, rels[du].cast()) {
                        continue;
                    }
                    let tl = tlists[du];
                    for j in 0..list_len(tl) {
                        let te = list_nth_ptr::<pg::TargetEntry>(tl, j);
                        let mut e: *const Node = (*te).expr.cast();
                        while !e.is_null() && (*e).type_ == NodeTag::T_PlaceHolderVar {
                            e = (*e.cast::<pg::PlaceHolderVar>()).phexpr.cast();
                        }
                        if !e.is_null() && (*e).type_ == NodeTag::T_Var {
                            let ev = &*e.cast::<Var>();
                            if ev.varno == vn.varno && ev.varattno == vn.varattno {
                                let nv = if ctx.outer_dim < 0 || d == ctx.outer_dim {
                                    OUTER_VAR
                                } else if ctx.earlier_inner && d < ctx.outer_dim {
                                    INNER_VAR
                                } else {
                                    0
                                };
                                if nv != 0 {
                                    let v = pg::copyObjectImpl(n.cast()).cast::<Var>();
                                    (*v).varno = nv;
                                    let off = if d == ctx.outer_dim { 0 } else { offs[du] };
                                    (*v).varattno = (off + c_int::from((*te).resno)) as i16;
                                    (*v).varnullingrels = ptr::null_mut();
                                    return v.cast();
                                }
                            }
                        }
                    }
                }
            }
        }
        pg::expression_tree_mutator_impl(n, Some(tgv_dim_vars_m), cx)
    }
}

fn tgv_row_col(mut e: *mut Node) -> *const Var {
    unsafe {
        while !e.is_null()
            && ((*e).type_ == NodeTag::T_RelabelType
                || ((*e).type_ == NodeTag::T_PlaceHolderVar
                    && (*e.cast::<pg::PlaceHolderVar>()).phnullingrels.is_null()))
        {
            e = if (*e).type_ == NodeTag::T_RelabelType {
                (*e.cast::<pg::RelabelType>()).arg.cast()
            } else {
                (*e.cast::<pg::PlaceHolderVar>()).phexpr.cast()
            };
        }
        if !e.is_null() && (*e).type_ == NodeTag::T_Var {
            let v = &*e.cast::<Var>();
            if v.varlevelsup == 0 && v.varattno > 0 && v.varnullingrels.is_null() {
                return e.cast();
            }
        }
        ptr::null()
    }
}

fn tgv_var_notnull(rel: &RelOptInfo, v: &Var) -> bool {
    unsafe {
        if pge::bms_is_member(c_int::from(v.varattno), rel.notnullattnums.cast()) {
            return true;
        }
        let nn = pg::palloc0(core::mem::size_of::<pg::NullTest>()).cast::<pg::NullTest>();
        (*nn).xpr.type_ = NodeTag::T_NullTest;
        (*nn).arg = ptr::from_ref(v).cast_mut().cast();
        (*nn).nulltesttype = pg::NullTestType::IS_NOT_NULL;
        let pred = pgs::lappend(ptr::null_mut(), nn.cast());
        pg::predicate_implied_by(pred.cast(), rel.baserestrictinfo, false)
    }
}

fn tgv_qlist(q: *mut Node) -> *mut pg::List {
    unsafe {
        if q.is_null() {
            ptr::null_mut()
        } else if (*q).type_ == NodeTag::T_List {
            pgs::list_copy(q.cast()).cast()
        } else {
            pgs::list_copy(pg::make_ands_implicit(q.cast()).cast()).cast()
        }
    }
}

fn tgv_collect_uncond(jt: Option<&Node>, out: &mut *mut pg::List) {
    let Some(jt) = jt.filter(|n| n.type_ != NodeTag::T_RangeTblRef) else { return };
    unsafe {
        if jt.type_ == NodeTag::T_FromExpr {
            let fe = &*ptr::from_ref(jt).cast::<pg::FromExpr>();
            *out = pgs::list_concat((*out).cast(), tgv_qlist(fe.quals).cast()).cast();
            for i in 0..list_len(fe.fromlist) {
                tgv_collect_uncond(list_nth_ptr::<Node>(fe.fromlist, i).as_ref(), out);
            }
        } else if jt.type_ == NodeTag::T_JoinExpr {
            let je = &*ptr::from_ref(jt).cast::<pg::JoinExpr>();
            if je.jointype == pg::JoinType::JOIN_INNER {
                *out = pgs::list_concat((*out).cast(), tgv_qlist(je.quals).cast()).cast();
                tgv_collect_uncond(je.larg.as_ref(), out);
                tgv_collect_uncond(je.rarg.as_ref(), out);
            } else if je.jointype == pg::JoinType::JOIN_LEFT {
                tgv_collect_uncond(je.larg.as_ref(), out);
            }
        }
    }
}

fn tgv_qual_nn(mut q: *const Node, norm: *const Node) -> bool {
    unsafe {
        while !q.is_null() && (*q).type_ == NodeTag::T_RelabelType {
            q = (*q.cast::<pg::RelabelType>()).arg.cast();
        }
        let Some(qr) = q.as_ref() else { return false };
        if qr.type_ == NodeTag::T_NullTest {
            let nt = &*q.cast::<pg::NullTest>();
            return !nt.argisrow
                && nt.nulltesttype == pg::NullTestType::IS_NOT_NULL
                && pg::equal(two_strip_nulling_m(nt.arg.cast(), ptr::null_mut()).cast(), norm.cast());
        }
        let not_arg = notclause_arg(Some(qr));
        if !not_arg.is_null() {
            let mut inner: *const Node = not_arg;
            while !inner.is_null() && (*inner).type_ == NodeTag::T_RelabelType {
                inner = (*inner.cast::<pg::RelabelType>()).arg.cast();
            }
            if !inner.is_null() && (*inner).type_ == NodeTag::T_NullTest {
                let nt = &*inner.cast::<pg::NullTest>();
                return !nt.argisrow
                    && nt.nulltesttype == pg::NullTestType::IS_NULL
                    && pg::equal(two_strip_nulling_m(nt.arg.cast(), ptr::null_mut()).cast(), norm.cast());
            }
            return false;
        }
        if qr.type_ == NodeTag::T_OpExpr && pg::op_strict((*q.cast::<pg::OpExpr>()).opno) {
            let args = (*q.cast::<pg::OpExpr>()).args;
            for i in 0..list_len(args) {
                let arg = list_nth_ptr::<Node>(args, i);
                if pg::equal(two_strip_nulling_m(arg, ptr::null_mut()).cast(), norm.cast()) {
                    return true;
                }
            }
        }
        if qr.type_ == NodeTag::T_ScalarArrayOpExpr {
            let sa = &*q.cast::<pg::ScalarArrayOpExpr>();
            if sa.useOr && list_len(sa.args) == 2 && pg::op_strict(sa.opno) {
                let first = list_nth_ptr::<Node>(sa.args, 0);
                return pg::equal(two_strip_nulling_m(first, ptr::null_mut()).cast(), norm.cast());
            }
        }
        false
    }
}

fn tgv_expr_nn(sub: &mut PlannerInfo, e: *mut Node) -> bool {
    unsafe {
        if e.is_null() || pg::contain_volatile_functions(e) || pg::contain_subplans(e) {
            return false;
        }
        let mut s: *const Node = e;
        while !s.is_null() && (*s).type_ == NodeTag::T_RelabelType {
            s = (*s.cast::<pg::RelabelType>()).arg.cast();
        }
        if s.is_null() {
            return false;
        }
        if (*s).type_ == NodeTag::T_Const {
            return !(*s.cast::<pg::Const>()).constisnull;
        }
        if (*s).type_ == NodeTag::T_Var {
            let v = &*s.cast::<Var>();
            if v.varlevelsup == 0 && v.varattno > 0 && v.varnullingrels.is_null() && v.varno >= 1 {
                if let Some(r) = simple_rel_at(sub, v.varno as usize).as_ref()
                    && r.reloptkind == pg::RelOptKind::RELOPT_BASEREL
                    && tgv_var_notnull(r, v)
                {
                    return true;
                }
            }
        }
        let mut quals: *mut pg::List = ptr::null_mut();
        tgv_collect_uncond((*sub.parse).jointree.cast::<Node>().as_ref(), &mut quals);
        quals = pgs::list_concat(quals.cast(), tgv_qlist((*sub.parse).havingQual).cast()).cast();
        if quals.is_null() {
            return false;
        }
        let norm = two_strip_nulling_m(pg::eval_const_expressions(sub, e), ptr::null_mut());
        for i in 0..list_len(quals) {
            let q = list_nth_ptr::<Node>(quals, i);
            let cjs = tgv_qlist(pg::eval_const_expressions(sub, q));
            for j in 0..list_len(cjs) {
                if tgv_qual_nn(list_nth_ptr::<Node>(cjs, j), norm) {
                    return true;
                }
            }
        }
        false
    }
}

pub(crate) fn sift_two_pg_strip(arg0: *mut PgNode, arg1: *mut *mut PgNode, err: *mut SiftErrBuf) -> SiftStatus {
    write_status(unsafe { pg_try_call(|| *arg1 = two_strip_nulling_m(arg0.cast(), ptr::null_mut()).cast()) }, err)
}

pub(crate) fn sift_two_pg_placeholder(
    flag0: *mut bool,
    flag1: *mut bool,
    arg0: *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let n = arg0.cast::<Node>();
                *flag0 = two_has_phv_w(n, ptr::null_mut());
                *flag1 = !pg::contain_agg_clause(n)
                    && !pg::contain_subplans(n)
                    && !crate::host::agg_node_has_exec_param(arg0)
                    && !pg::contain_volatile_functions(n)
                    && !pg::contain_window_function(n);
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_independent(flag0: *mut bool, arg0: *mut PgNode, err: *mut SiftErrBuf) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let n = arg0.cast::<Node>();
                *flag0 = !two_has_phv_w(n, ptr::null_mut())
                    && crate::host::agg_node_alone(arg0)
                    && !pg::contain_agg_clause(n)
                    && !pg::contain_window_function(n);
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_hashable(flag0: *mut bool, value0: u64, value1: u64, err: *mut SiftErrBuf) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let mut rhs_eq: pg::Oid = pg::InvalidOid;
                *flag0 = pg::get_compatible_hash_operators(value0 as u32, ptr::null_mut(), &raw mut rhs_eq)
                    && rhs_eq == (*pg::lookup_type_cache(value1 as u32, TYPECACHE_EQ_OPR)).eq_opr;
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_join(
    flag0: *mut bool,
    flag1: *mut bool,
    arg0: *mut RestrictInfo,
    arg1: *mut *mut c_void,
    arg2: *mut *mut c_void,
    value0: *mut u64,
    value1: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let c: *mut Node = (*arg0).clause.cast();
                let not_arg = notclause_arg(c.as_ref());
                let ns = !not_arg.is_null() && (*not_arg).type_ == NodeTag::T_DistinctExpr;
                let oe: *const pg::OpExpr = if ns {
                    not_arg.cast()
                } else if !c.is_null() && (*c).type_ == NodeTag::T_OpExpr {
                    c.cast()
                } else {
                    ptr::null()
                };
                let ok = !oe.is_null()
                    && list_len((*oe).args) == 2
                    && crate::host::agg_node_alone(c.cast())
                    && pg::op_hashjoinable((*oe).opno, pg::exprType(list_nth_ptr::<Node>((*oe).args, 0)));
                *flag0 = ok;
                if ok {
                    *flag1 = ns;
                    *value0 = u64::from((*oe).opno);
                    *value1 = u64::from((*oe).inputcollid);
                    *arg1 = list_nth_ptr::<c_void>((*oe).args, 0);
                    *arg2 = list_nth_ptr::<c_void>((*oe).args, 1);
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_path(
    flag0: *mut bool,
    flag1: *mut bool,
    index1: *mut i64,
    arg0: *mut Path,
    arg1: *mut HostRelOptInfo,
    arg2: *mut *mut c_void,
    arg3: *mut *mut c_void,
    arg4: *mut *mut c_void,
    value0: *mut u64,
) -> SiftStatus {
    unsafe {
        let mut p: *const Path = arg0;
        let trel: *const RelOptInfo = arg1.cast();
        while !p.is_null() && (*p).type_ == NodeTag::T_ProjectionPath {
            p = (*p.cast::<pg::ProjectionPath>()).subpath;
        }
        if (*p).parent == trel.cast_mut() {
            *index1 = 1;
        } else if matches!(
            (*p).type_,
            NodeTag::T_CustomPath | NodeTag::T_NestPath | NodeTag::T_MergePath | NodeTag::T_HashPath
        ) {
            let mut jt_raw: c_int = 0;
            let mut rl: *mut c_void = ptr::null_mut();
            let (jt, o, inner): (pg::JoinType, *const Path, *const Path) = if (*p).type_ == NodeTag::T_CustomPath {
                if !crate::host::sift_agg_join_path_info(
                    sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()),
                    Some(&mut jt_raw),
                    Some(&mut rl),
                ) {
                    return SiftStatus::Ok;
                }
                let cp = &*p.cast::<CustomPath>();
                (
                    pg::JoinType(jt_raw as u32),
                    list_nth_ptr::<Path>(cp.custom_paths, 0),
                    list_nth_ptr::<Path>(cp.custom_paths, 1),
                )
            } else {
                let jp = &*p.cast::<pg::JoinPath>();
                rl = jp.joinrestrictinfo.cast();
                (jp.jointype, jp.outerjoinpath, jp.innerjoinpath)
            };
            *index1 = 2;
            *arg2 = o.cast_mut().cast();
            *arg3 = inner.cast_mut().cast();
            *arg4 = rl;
            *flag0 = pg::bms_is_subset((*trel).relids, (*(*o).parent).relids);
            *flag1 = pg::bms_is_subset((*trel).relids, (*(*inner).parent).relids);
            *value0 = join_type_code(jt);
        }
    }
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_unique(
    flag0: *mut bool,
    flag1: *mut bool,
    arg0: *mut Path,
    arg1: *mut Path,
    arg2: *mut HostRelOptInfo,
    arg3: *mut *mut c_void,
) -> SiftStatus {
    unsafe {
        let mut dp: *const Path = arg0;
        let mut ap: *const Path = arg1;
        *arg3 = (*dp).parent.cast();
        while !dp.is_null() {
            dp = match (*dp).type_ {
                NodeTag::T_ProjectionPath => (*dp.cast::<pg::ProjectionPath>()).subpath,
                NodeTag::T_MaterialPath => (*dp.cast::<pg::MaterialPath>()).subpath,
                NodeTag::T_SortPath => (*dp.cast::<pg::SortPath>()).subpath,
                _ => break,
            };
        }
        while !ap.is_null() && (*ap).type_ == NodeTag::T_ProjectionPath {
            ap = (*ap.cast::<pg::ProjectionPath>()).subpath;
        }
        *flag0 = !dp.is_null() && (*dp).type_ == NodeTag::T_UniquePath;
        *flag1 = (*ap).parent == arg2.cast();
    }
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_groups(
    arg0: *mut HostPlannerInfo,
    arg1: *mut *mut PgList,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let sub = arg0.cast::<PlannerInfo>();
                let q = &*(*sub).parse;
                let mut grps: *mut pg::List = ptr::null_mut();
                let mut best: *mut pg::List = ptr::null_mut();
                for i in 0..list_len(q.groupClause) {
                    let sgc = list_nth_ptr::<pg::SortGroupClause>(q.groupClause, i);
                    grps = pgs::lappend(grps.cast(), pg::get_sortgroupclause_expr(sgc, q.targetList).cast()).cast();
                }
                for rel in opt_slice((*sub).simple_rel_array, (*sub).simple_rel_array_size.max(0) as usize)
                    .iter()
                    .skip(1)
                    .copied()
                {
                    if rel.is_null() || (*rel).reloptkind != pg::RelOptKind::RELOPT_BASEREL {
                        continue;
                    }
                    for j in 0..list_len((*rel).indexlist) {
                        let ix = &*list_nth_ptr::<pg::IndexOptInfo>((*rel).indexlist, j);
                        if !ix.unique || !ix.immediate || ix.hypothetical || (!ix.indpred.is_null() && !ix.predOK) {
                            continue;
                        }
                        let nnd = index_nulls_not_distinct(ix);
                        let mut id: *mut pg::List = ptr::null_mut();
                        let nkeys = ix.nkeycolumns.max(0) as usize;
                        let ikeys = opt_slice(ix.indexkeys, nkeys);
                        let icolls = opt_slice(ix.indexcollations, nkeys);
                        for k in 0..nkeys {
                            let att = ikeys[k];
                            if att <= 0 {
                                id = ptr::null_mut();
                                break;
                            }
                            let mut key: *mut Node = ptr::null_mut();
                            for g in 0..list_len(grps) {
                                let e = list_nth_ptr::<Node>(grps, g);
                                let v = tgv_row_col(e);
                                if !v.is_null()
                                    && (*v).varno == (*rel).relid as i32
                                    && (*v).varattno == att as i16
                                    && (*v).varcollid == icolls[k]
                                {
                                    key = e;
                                    break;
                                }
                            }
                            if key.is_null() || (!nnd && !tgv_var_notnull(&*rel, &*tgv_row_col(key))) {
                                id = ptr::null_mut();
                                break;
                            }
                            id = pgs::lappend(id.cast(), key.cast()).cast();
                        }
                        if !id.is_null() && (best.is_null() || list_len(id) < list_len(best)) {
                            best = id;
                        }
                    }
                }
                *arg1 = best.cast();
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_literal(
    arg0: *mut HostPlannerInfo,
    arg1: *mut PgNode,
    arg2: *mut CTwoDisjointCell,
    arg3: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let mut sn: *const Node = arg1.cast();
                let cell = &mut *arg2.cast::<CTwoDisjointCellRaw>();
                *cell = CTwoDisjointCellRaw {
                    int_val: 0,
                    text_ptr: ptr::null(),
                    text_len: 0,
                    typid: 0,
                    kind: 0,
                    bool_val: false,
                    _pad: [0; 6],
                };
                while !sn.is_null() && (*sn).type_ == NodeTag::T_RelabelType {
                    sn = (*sn.cast::<pg::RelabelType>()).arg.cast();
                }
                if !sn.is_null() && (*sn).type_ == NodeTag::T_Const {
                    let c = &*sn.cast::<pg::Const>();
                    cell.typid = c.consttype;
                    if c.constisnull {
                        cell.kind = 1;
                    } else if matches!(c.consttype, INT2OID | INT4OID | INT8OID) {
                        cell.kind = 3;
                        cell.int_val = match c.consttype {
                            INT2OID => i64::from(c.constvalue as i16),
                            INT4OID => i64::from(c.constvalue as i32),
                            _ => c.constvalue as i64,
                        };
                    } else if c.consttype == BOOLOID {
                        cell.kind = 4;
                        cell.bool_val = c.constvalue != 0;
                    } else if matches!(c.consttype, TEXTOID | VARCHAROID) {
                        let orig = c.constvalue as *mut pg::varlena;
                        let x = pg::pg_detoast_datum_packed(orig);
                        let xb = x.cast::<u8>();
                        let b0 = opt_slice(xb, 1)[0];
                        let (hdr, total) = if (b0 & 0x01) != 0 {
                            (1usize, usize::from(b0 >> 1))
                        } else {
                            let h = opt_slice(xb, 4);
                            (4usize, (u32::from_ne_bytes([h[0], h[1], h[2], h[3]]) >> 2) as usize)
                        };
                        let payload = &opt_slice(xb, total.max(hdr))[hdr..];
                        cell.kind = 5;
                        cell.text_ptr = payload.as_ptr();
                        cell.text_len = payload.len() as u32;
                        if x != orig {
                            *arg3 = x.cast();
                        }
                    }
                } else if tgv_expr_nn(&mut *arg0.cast::<PlannerInfo>(), arg1.cast()) {
                    cell.kind = 2;
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_subquery(
    flag0: *mut bool,
    flag1: *mut bool,
    arg0: *mut HostRelOptInfo,
    arg1: *mut *mut HostPlannerInfo,
    arg2: *mut *mut Path,
    value0: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let rel = arg0.cast::<RelOptInfo>();
                let ok = !(*rel).subroot.is_null() && !is_dummy_rel(rel.as_ref()) && (*rel).lateral_relids.is_null();
                *flag0 = ok;
                if ok {
                    let subroot = (*rel).subroot;
                    let q = &*(*subroot).parse;
                    let oz = !q.limitOffset.is_null()
                        && (*q.limitOffset).type_ == NodeTag::T_Const
                        && !(*q.limitOffset.cast::<pg::Const>()).constisnull
                        && (*q.limitOffset.cast::<pg::Const>()).constvalue as i64 == 0;
                    *arg1 = subroot.cast();
                    *value0 = u64::from(!q.groupClause.is_null())
                        | (u64::from(q.hasAggs) << 1)
                        | (u64::from(!q.groupingSets.is_null()) << 2)
                        | (u64::from(!q.distinctClause.is_null()) << 3)
                        | (u64::from(q.hasWindowFuncs) << 4)
                        | (u64::from(q.hasTargetSRFs) << 5)
                        | (u64::from(!q.setOperations.is_null()) << 6)
                        | (u64::from(!q.limitCount.is_null()) << 7)
                        | (u64::from(oz) << 8)
                        | (u64::from(!q.sortClause.is_null()) << 9);
                    let final_rel =
                        pg::fetch_upper_rel(subroot, pg::UpperRelationKind::UPPERREL_FINAL, ptr::null_mut());
                    let mut bs: *mut Path = ptr::null_mut();
                    let mut ba: *mut Path = ptr::null_mut();
                    for i in 0..list_len((*final_rel).pathlist) {
                        let p = list_nth_ptr::<Path>((*final_rel).pathlist, i);
                        if !(*p).param_info.is_null() || (*p).parallel_aware {
                            continue;
                        }
                        let mut w: *const Path = p;
                        while !w.is_null() {
                            w = match (*w).type_ {
                                NodeTag::T_ProjectionPath => (*w.cast::<pg::ProjectionPath>()).subpath,
                                NodeTag::T_LimitPath => (*w.cast::<pg::LimitPath>()).subpath,
                                NodeTag::T_SortPath => (*w.cast::<pg::SortPath>()).subpath,
                                NodeTag::T_IncrementalSortPath => (*w.cast::<pg::IncrementalSortPath>()).spath.subpath,
                                _ => break,
                            };
                        }
                        if !w.is_null()
                            && (*w).type_ == NodeTag::T_CustomPath
                            && (*w.cast::<CustomPath>()).methods.cast::<c_void>()
                                == crate::host::sift_agg_group_methods()
                        {
                            if bs.is_null() || (*p).total_cost < (*bs).total_cost {
                                bs = p;
                            }
                        } else if ba.is_null() || (*p).total_cost < (*ba).total_cost {
                            ba = p;
                        }
                    }
                    *arg2 = if !bs.is_null() { bs } else { ba };
                    *flag1 = !bs.is_null();
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_append(
    flag0: *mut bool,
    flag1: *mut bool,
    flag2: *mut bool,
    index1: i64,
    arg0: *mut HostPlannerInfo,
    arg1: *mut AppendRelInfo,
    arg2: *mut PgList,
    arg3: *mut *mut HostRelOptInfo,
    arg4: *mut *mut PgList,
    value0: u64,
    value1: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let r = arg0.cast::<PlannerInfo>();
                let ai = &*arg1;
                let pvars = arg2.cast::<pg::List>();
                let mut cv: *mut pg::List = ptr::null_mut();
                *flag0 = ai.parent_relid == value0 as u32;
                if *flag0 {
                    let in_bounds = !(*r).simple_rel_array.is_null()
                        && ai.child_relid >= 1
                        && (ai.child_relid as c_int) < (*r).simple_rel_array_size;
                    let cr = if in_bounds { planner_rt_fetch(ai.child_relid, &*r) } else { ptr::null_mut() };
                    let ch = if in_bounds { simple_rel_at(&*r, ai.child_relid as usize) } else { ptr::null_mut() };
                    let mut ok = in_bounds
                        && (*cr).rtekind == pg::RTEKind::RTE_SUBQUERY
                        && !ch.is_null()
                        && !is_dummy_rel(ch.as_ref())
                        && (*ch).lateral_relids.is_null();
                    let tv_len = list_len(ai.translated_vars);
                    if ok && pvars.is_null() {
                        ok = tv_len >= index1.max(0) as usize;
                        for c in 1..=(index1 as usize) {
                            if !ok {
                                break;
                            }
                            let tv = list_nth_ptr::<Node>(ai.translated_vars, c - 1);
                            ok = !tv.is_null()
                                && (*tv).type_ == NodeTag::T_Var
                                && (*tv.cast::<Var>()).varno == ai.child_relid as i32
                                && (*tv.cast::<Var>()).varattno > 0;
                            cv = pgs::lappend(cv.cast(), tv.cast()).cast();
                        }
                    } else if ok {
                        for i in 0..list_len(pvars) {
                            let pv = list_nth_ptr::<Var>(pvars, i);
                            let att = (*pv).varattno;
                            let tv = if att >= 1 && (att as usize) <= tv_len {
                                list_nth_ptr::<Node>(ai.translated_vars, (att - 1) as usize)
                            } else {
                                ptr::null_mut()
                            };
                            if tv.is_null()
                                || (*tv).type_ != NodeTag::T_Var
                                || (*tv.cast::<Var>()).varno != ai.child_relid as i32
                                || (*tv.cast::<Var>()).varattno <= 0
                            {
                                ok = false;
                                break;
                            }
                            cv = pgs::lappend(cv.cast(), tv.cast()).cast();
                        }
                    }
                    *flag1 = ok;
                    *flag2 = ok && (*cr).inh;
                    *value1 = u64::from(ai.child_relid);
                    *arg3 = ch.cast();
                    *arg4 = cv.cast();
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_columns(
    flag0: *mut bool,
    index1: *mut i64,
    arg0: *mut HostPlannerInfo,
    arg1: *mut HostRelOptInfo,
    arg2: *mut *mut PgList,
    value0: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let rte = planner_rt_fetch(value0 as u32, &*arg0.cast::<PlannerInfo>());
                let nc = list_len((*(*rte).eref).colnames);
                *index1 = nc as i64;
                *flag0 = (*rte).inh;
                if !(*rte).inh {
                    let tl = (*(*(*arg1.cast::<RelOptInfo>()).subroot).parse).targetList;
                    let mut vs: *mut pg::List = ptr::null_mut();
                    for c in 1..=nc {
                        let te = pg::get_tle_by_resno(tl, c as i16);
                        let expr: *mut Node = (*te).expr.cast();
                        let v = pg::makeVar(
                            value0 as i32,
                            c as i16,
                            pg::exprType(expr),
                            pg::exprTypmod(expr),
                            pg::exprCollation(expr),
                            0,
                        );
                        vs = pgs::lappend(vs.cast(), v.cast()).cast();
                    }
                    *arg2 = vs.cast();
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_scan(
    arg0: *mut *mut c_void,
    arg1: *mut PgList,
    arg2: *mut PgList,
    arg3: *mut c_void,
    arg4: *mut c_void,
    arg5: *mut PgList,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let best = (*arg0).cast::<CustomPath>();
                let cs = pg::palloc0(core::mem::size_of::<pg::CustomScan>()).cast::<pg::CustomScan>();
                (*cs).scan.plan.type_ = NodeTag::T_CustomScan;
                let rest = arg5.cast::<pg::List>();
                let bpriv = (*best).custom_private;
                if list_len(bpriv) < 3 {
                    pg_ereport(pg::ERROR, SqlState::new(b"XX000"), "incomplete two-level path", None);
                    return;
                }
                (*cs).scan.plan.targetlist = arg1.cast();
                (*cs).flags = (*best).flags;
                (*cs).custom_scan_tlist = list_nth_ptr::<pg::List>(bpriv, 1);
                (*cs).custom_plans = arg2.cast();
                let mut priv_l: *mut PgList = ptr::null_mut();
                for item in [
                    list_nth_ptr::<c_void>(bpriv, 0),
                    arg3,
                    list_nth_ptr::<c_void>(rest, 0),
                    list_nth_ptr::<c_void>(rest, 1),
                    arg4,
                    list_nth_ptr::<c_void>(rest, 3),
                    list_nth_ptr::<c_void>(rest, 4),
                    list_nth_ptr::<c_void>(rest, 5),
                    list_nth_ptr::<c_void>(rest, 6),
                ] {
                    priv_l = pgs::lappend(priv_l, item);
                }
                (*cs).custom_private = priv_l.cast();
                (*cs).scan.plan.qual = list_nth_ptr::<pg::List>(bpriv, 2);
                (*cs).methods = crate::abi::host_shims::sift_agg_two_plan_methods_ptr().cast();
                *arg0 = (&raw mut (*cs).scan.plan).cast();
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_dim_vars(
    flag0: bool,
    index1: i64,
    index2: i64,
    arg0: *mut PgNode,
    arg1: *mut PgBitmapset,
    arg2: *mut PgList,
    arg3: *mut i32,
    arg4: *mut *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let mut ctx = TgvDimVarCtx {
                    ndims: index1 as c_int,
                    offs: arg3,
                    outer_dim: index2 as c_int,
                    rels: arg1.cast(),
                    tlists: arg2.cast(),
                    earlier_inner: flag0,
                };
                *arg4 = tgv_dim_vars_m(arg0.cast(), (&raw mut ctx).cast()).cast();
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_notnull(
    flag0: *mut bool,
    arg0: *mut HostPlannerInfo,
    arg1: *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let sub = arg0.cast::<PlannerInfo>();
                let v = tgv_row_col(arg1.cast());
                *flag0 = false;
                if let Some(vr) = v.as_ref()
                    && vr.varno >= 1
                    && let Some(rel) = simple_rel_at(&*sub, vr.varno as usize).as_ref()
                {
                    *flag0 = rel.reloptkind == pg::RelOptKind::RELOPT_BASEREL && tgv_var_notnull(rel, vr);
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_base_rel(
    flag0: *mut bool,
    index1: i64,
    arg0: *mut HostPlannerInfo,
    arg1: *mut *mut HostRelOptInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let r = arg0.cast::<PlannerInfo>();
                let rel = pge::find_base_rel(r, index1 as c_int);
                let rte = planner_rt_fetch(index1 as u32, &*r);
                *arg1 = rel.cast();
                *flag0 = (*rel).reloptkind == pg::RelOptKind::RELOPT_BASEREL
                    && (*rte).rtekind == pg::RTEKind::RTE_SUBQUERY
                    && (*rel).lateral_relids.is_null()
                    && !is_dummy_rel(rel.as_ref())
                    && ((*rte).inh
                        || (!(*rte).subquery.is_null()
                            && ((*(*rte).subquery).hasAggs || !(*(*rte).subquery).groupClause.is_null())));
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_relkind(
    flag0: *mut bool,
    index1: *mut i64,
    arg0: *mut HostPlannerInfo,
    arg1: *mut HostRelOptInfo,
    arg2: *mut *mut c_void,
) -> SiftStatus {
    unsafe {
        let rel = arg1.cast::<RelOptInfo>();
        let kind = if (*rel).reloptkind == pg::RelOptKind::RELOPT_BASEREL {
            1
        } else if (*rel).reloptkind == pg::RelOptKind::RELOPT_JOINREL {
            2
        } else {
            0
        };
        *index1 = kind;
        if kind == 1 {
            let rte = planner_rt_fetch((*rel).relid, &*arg0.cast::<PlannerInfo>());
            *flag0 = (*rte).rtekind == pg::RTEKind::RTE_SUBQUERY
                && (*rel).lateral_relids.is_null()
                && !is_dummy_rel(rel.as_ref());
        } else if kind == 2 {
            *arg2 = crate::host::sift_agg_plan_base_relids(arg0, arg1);
        }
    }
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_parallel(
    flag0: *mut bool,
    arg0: *mut HostPlannerInfo,
    arg1: *mut PgNode,
    arg2: *mut PgNode,
    arg3: *mut HostRelOptInfo,
    arg4: *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let root = arg0.cast::<PlannerInfo>();
                *flag0 = (*(*root).glob).parallelModeOK
                    && pg::is_parallel_safe(root, arg1.cast())
                    && pg::is_parallel_safe(root, arg2.cast())
                    && pg::is_parallel_safe(root, (*(*arg3.cast::<RelOptInfo>()).reltarget).exprs.cast())
                    && pg::is_parallel_safe(root, arg4.cast());
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_safe(
    flag0: *mut bool,
    arg0: *mut HostPlannerInfo,
    arg1: *mut c_void,
    arg2: *mut c_void,
    arg3: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let mut l = pgs::lappend(ptr::null_mut(), arg1);
                l = pgs::lappend(l, arg2);
                l = pgs::lappend(l, arg3);
                *flag0 = pg::is_parallel_safe(arg0.cast(), l.cast());
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_replace(
    arg0: *mut PgNode,
    arg1: *mut TwoPlan,
    arg2: *mut *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(unsafe { pg_try_call(|| *arg2 = two_phvs_m(arg0.cast(), arg1.cast()).cast()) }, err)
}

pub(crate) fn sift_two_pg_tle(
    arg0: *mut HostPlannerInfo,
    arg1: *mut Var,
    arg2: *mut *mut Expr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let te = pg::get_tle_by_resno((*(*arg0.cast::<PlannerInfo>()).parse).targetList, (*arg1).varattno);
                *arg2 = if te.is_null() { ptr::null_mut() } else { (*te).expr };
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_append_list(arg0: *mut HostPlannerInfo, arg1: *mut *mut c_void) -> SiftStatus {
    unsafe { *arg1 = (*arg0.cast::<PlannerInfo>()).append_rel_list.cast() };
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_dim(
    index1: i64,
    arg0: *mut *mut PgList,
    arg1: *mut c_void,
    arg2: *mut c_void,
    arg3: *mut c_void,
    arg4: *mut c_void,
    arg5: *mut c_void,
    value0: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let mut inner = pgs::lappend(ptr::null_mut(), arg3);
                inner = pgs::lappend(inner, arg4);
                inner = pgs::lappend(inner, arg5);
                inner = pgs::lappend(inner, value0 as usize as *mut c_void);
                let mut outer = pgs::lappend(ptr::null_mut(), pg::makeInteger(index1 as c_int).cast());
                outer = pgs::lappend(outer, (*arg0).cast());
                outer = pgs::lappend(outer, arg1);
                outer = pgs::lappend(outer, arg2);
                outer = pgs::lappend(outer, inner.cast());
                *arg0 = outer;
            })
        },
        err,
    )
}

pub(crate) fn sift_two_pg_costs(flag0: *mut bool, cost0: *mut f64, cost1: *mut f64, arg0: *mut Path) -> SiftStatus {
    unsafe {
        let p = &*arg0;
        *cost0 = strip_disable_cost(p.total_cost);
        *cost1 = p.rows;
        *flag0 = p.parallel_safe;
    }
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_eligible(
    flag0: *mut bool,
    arg0: *mut HostPlannerInfo,
    arg1: *mut HostRelOptInfo,
    arg3: *mut c_void,
    arg4: *mut *mut c_void,
) -> SiftStatus {
    unsafe {
        *flag0 = (*(*arg0.cast::<PlannerInfo>()).parse).hasAggs && !is_dummy_rel(arg1.cast::<RelOptInfo>().as_ref());
        *arg4 =
            if arg3.is_null() { ptr::null_mut() } else { (*arg3.cast::<pg::GroupPathExtraData>()).havingQual.cast() };
    }
    SiftStatus::Ok
}

pub(crate) fn sift_two_pg_private(
    arg0: *mut HostPlannerInfo,
    arg1: *mut CustomPath,
    arg2: *mut *mut PgList,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                crate::host::sift_agg_arm_used(
                    (*arg0.cast::<PlannerInfo>()).query_level as c_int,
                    c"two_level".as_ptr().cast_mut(),
                );
                *arg2 = (*arg1).custom_private.cast();
            })
        },
        err,
    )
}
