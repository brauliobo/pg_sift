use crate::pg::opt_abi;
use crate::plan::host::pg::try_pg;
use crate::plan::node::ca::{GroupTargetOp, WindowClauseOp};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::CSiftAggKey;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::{self as sys, NodeTag};

fn make_alias<'a>(name: &CStr, colnames: PgListRef<'a, sys::Node>) -> Option<PgRef<'a, sys::Alias>> {
    // SAFETY: allocates `Alias` and duplicates `name` inside caller's `try_pg` block.
    unsafe {
        let a = sys::palloc0(size_of::<sys::Alias>()).cast::<sys::Alias>();
        (*a).type_ = NodeTag::T_Alias;
        (*a).aliasname = sys::pstrdup(name.as_ptr());
        (*a).colnames = colnames.as_ptr();
        PgRef::from_raw(a)
    }
}

fn make_rtr<'a>(rtindex: c_int) -> Option<PgRef<'a, sys::RangeTblRef>> {
    // SAFETY: allocates `RangeTblRef` inside caller's `try_pg` block.
    unsafe {
        let r = sys::palloc0(size_of::<sys::RangeTblRef>()).cast::<sys::RangeTblRef>();
        (*r).type_ = NodeTag::T_RangeTblRef;
        (*r).rtindex = rtindex;
        PgRef::from_raw(r)
    }
}

fn pstrdup_fmt_index<'a>(prefix: u8, idx: i32) -> Option<PgRef<'a, c_char>> {
    let mut buf = [0u8; 24];
    buf[0] = prefix;
    let mut n = idx.unsigned_abs();
    let mut tmp = [0u8; 16];
    let mut tlen = 0usize;
    if n == 0 {
        tmp[0] = b'0';
        tlen = 1;
    } else {
        while n > 0 {
            tmp[tlen] = b'0' + (n % 10) as u8;
            n /= 10;
            tlen += 1;
        }
    }
    let mut pos = 1usize;
    if idx < 0 {
        buf[pos] = b'-';
        pos += 1;
    }
    for i in (0..tlen).rev() {
        buf[pos] = tmp[i];
        pos += 1;
    }
    buf[pos] = 0;
    // SAFETY: `buf` is a NUL-terminated ASCII C string; `pstrdup` runs inside caller's `try_pg` block.
    unsafe { PgRef::from_raw(sys::pstrdup(buf.as_ptr().cast())) }
}

fn eq_sort_op(et: u32) -> u32 {
    let (mut lt, mut eq) = (0u32, 0u32);
    // SAFETY: `get_sort_group_operators` runs inside caller's `try_pg` block.
    unsafe {
        sys::get_sort_group_operators(
            et,
            true,
            true,
            false,
            &raw mut lt,
            &raw mut eq,
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
    eq
}

pub(crate) fn query_limit(q: PgRef<'_, sys::Query>) -> Result<u64, SiftError> {
    try_pg(|| {
        // SAFETY: `q` is a live PostgreSQL `Query` node.
        unsafe {
            let s = &*q.as_ptr();
            let mut sh = *s;
            let lim = if s.limitOption == sys::LimitOption::LIMIT_OPTION_COUNT
                && !s.limitCount.is_null()
                && !s.hasAggs
                && s.groupClause.is_null()
                && !s.sortClause.is_null()
            {
                sys::eval_const_expressions(ptr::null_mut(), s.limitCount).cast::<sys::Const>()
            } else {
                ptr::null_mut()
            };
            let k = if !lim.is_null()
                && (*lim).xpr.type_ == NodeTag::T_Const
                && !(*lim).constisnull
                && (*lim).consttype == sys::INT8OID
            {
                (*lim).constvalue as i64
            } else {
                0
            };
            sh.limitCount = ptr::null_mut();
            if !(1..=32).contains(&k)
                || !crate::plan::rewrites::flat::sift_agg_one_table(PgRef::from_raw(&raw const sh))
            {
                return 0;
            }
            let first_rte = PgListRef::<sys::RangeTblEntry>::from_raw(s.rtable).get(0);
            if first_rte.is_none_or(|r| !(*r.as_ptr()).tablesample.is_null()) {
                return 0;
            }
            let tlist = PgListRef::<sys::TargetEntry>::from_raw(s.targetList);
            let nonjunk = tlist.iter().flatten().filter(|te| !(*te.as_ptr()).resjunk).count();
            let first_sort = PgListRef::<sys::SortGroupClause>::from_raw(s.sortClause).get(0);
            let single_nonjunk_sort = k == 1
                && nonjunk == 1
                && first_sort.is_some_and(|sgc| {
                    let tle = sys::get_sortgroupclause_tle(sgc.as_ptr(), s.targetList);
                    !tle.is_null() && !(*tle).resjunk
                });
            if single_nonjunk_sort { 0 } else { k as u64 }
        }
    })
}

pub(crate) fn window_clause<'a>(op: WindowClauseOp<'a>) -> Result<(Option<PgRef<'a, sys::Node>>, u32), SiftError> {
    try_pg(|| {
        // SAFETY: `WindowClauseOp` holds live PG planner nodes for this query context.
        unsafe {
            match op {
                WindowClauseOp::Find(order, et, sref) => {
                    let eq = eq_sort_op(et);
                    let found = sys::get_sortgroupref_clause_noerr(sref, order.as_ptr());
                    (PgRef::from_raw(found.cast()), eq)
                }
                WindowClauseOp::Item(sub, te, et) => {
                    let eq = eq_sort_op(et);
                    let tlist = PgListRef::<sys::Node>::from_raw((*sub.as_ptr()).targetList);
                    let added =
                        crate::plan::bridge::ast_helpers::sift_agg_add_sort_clause(opt_abi(Some(te)), tlist, true);
                    (PgRef::from_raw(added.cast()), eq)
                }
                WindowClauseOp::Build(sub, order) => {
                    let s = sub.as_ptr();
                    let w = sys::palloc0(size_of::<sys::WindowClause>()).cast::<sys::WindowClause>();
                    (*w).type_ = NodeTag::T_WindowClause;
                    (*w).partitionClause = (*s).groupClause;
                    (*w).orderClause = order.as_ptr();
                    (*s).groupClause = ptr::null_mut();
                    (*s).sortClause = ptr::null_mut();
                    (*s).limitCount = ptr::null_mut();
                    (PgRef::from_raw(w.cast()), 0)
                }
            }
        }
    })
}

pub(crate) fn is_unique(keys: &[CSiftAggKey], relid: u32) -> Result<bool, SiftError> {
    let has_sub = try_pg(|| {
        // SAFETY: `has_subclass` reads the system catalog inside `try_pg`.
        unsafe { sys::has_subclass(relid) }
    })?;
    if has_sub {
        return Ok(false);
    }
    // SAFETY: `keys` slice is valid for `keys.len()` elements.
    Ok(unsafe { crate::ile::unique_key::sift_agg_unique_key(relid, 1, 0, keys.len() as c_int, keys.as_ptr()) })
}

pub(crate) fn subquery(
    drop_bounds: bool,
    q: PgRef<'_, sys::Query>,
    rte: PgRef<'_, sys::RangeTblEntry>,
    sub: PgRef<'_, sys::Query>,
    keep: PgListRef<'_, sys::Node>,
) -> Result<(), SiftError> {
    try_pg(|| {
        // SAFETY: `q`, `rte`, `sub`, and `keep` are live PostgreSQL planner nodes.
        unsafe {
            (*rte.as_ptr()).subquery = sub.as_ptr();
            if drop_bounds {
                let quals =
                    if keep.is_empty() { ptr::null_mut() } else { sys::make_ands_explicit(keep.as_ptr()).cast() };
                (*(*q.as_ptr()).jointree).quals = quals;
            }
        }
    })
}

pub(crate) fn set_distinct(
    q: PgRef<'_, sys::Query>,
    sort: PgListRef<'_, sys::Node>,
    npart: i32,
) -> Result<(), SiftError> {
    try_pg(|| {
        // SAFETY: `q` and `sort` are live PostgreSQL planner nodes.
        unsafe {
            let s = q.as_ptr();
            (*s).sortClause = sort.as_ptr();
            (*s).distinctClause = sys::list_copy_head((*s).sortClause, npart as c_int);
            (*s).windowClause = ptr::null_mut();
            (*s).hasWindowFuncs = false;
            (*s).hasDistinctOn = true;
        }
    })
}

pub(crate) fn row_expr<'a>(args: PgListRef<'a, sys::Node>) -> Result<PgRef<'a, sys::RowExpr>, SiftError> {
    try_pg(|| {
        // SAFETY: allocates `RowExpr` and its column names in the current PostgreSQL context.
        unsafe {
            let r = sys::palloc0(size_of::<sys::RowExpr>()).cast::<sys::RowExpr>();
            (*r).xpr.type_ = NodeTag::T_RowExpr;
            (*r).args = args.as_ptr();
            (*r).row_typeid = sys::RECORDOID;
            (*r).row_format = sys::CoercionForm::COERCE_IMPLICIT_CAST;
            (*r).location = -1;
            let n = args.len() as i32;
            let mut cols = ptr::null_mut();
            for i in 1..=n {
                cols = sys::lappend(cols, sys::makeString(pstrdup_fmt_index(b'c', i).as_ptr()).cast());
            }
            (*r).colnames = cols;
            PgRef::from_raw(r)
        }
    })?
    .ok_or_else(|| SiftError::invariant("missing row expression"))
}

pub(crate) fn subscript<'a>(
    expr: PgRef<'a, sys::Node>,
    cut_n: i32,
    arr_t: u32,
    et: u32,
    ec: u32,
) -> Result<PgRef<'a, sys::SubscriptingRef>, SiftError> {
    try_pg(|| {
        // SAFETY: allocates `SubscriptingRef` and integer bounds in the current PostgreSQL context.
        unsafe {
            let sr = sys::palloc0(size_of::<sys::SubscriptingRef>()).cast::<sys::SubscriptingRef>();
            (*sr).xpr.type_ = NodeTag::T_SubscriptingRef;
            (*sr).refcontainertype = arr_t;
            (*sr).refelemtype = et;
            (*sr).refrestype = arr_t;
            (*sr).reftypmod = -1;
            (*sr).refcollid = ec;
            let lo = sys::makeConst(sys::INT4OID, -1, 0, 4, 1usize, false, true);
            let hi = sys::makeConst(sys::INT4OID, -1, 0, 4, (cut_n as isize) as usize, false, true);
            (*sr).reflowerindexpr = sys::lappend(ptr::null_mut(), lo.cast());
            (*sr).refupperindexpr = sys::lappend(ptr::null_mut(), hi.cast());
            (*sr).refexpr = expr.as_ptr().cast();
            PgRef::from_raw(sr)
        }
    })?
    .ok_or_else(|| SiftError::invariant("missing subscripting ref"))
}

pub(crate) struct EntryArgs<'a> {
    pub relabel: bool,
    pub clear_or_junk: bool,
    pub make_te: bool,
    pub te: Option<PgRef<'a, sys::TargetEntry>>,
    pub expr: Option<PgRef<'a, sys::Node>>,
    pub attno: i32,
    pub var_typmod: i32,
    pub relabel_typmod: i32,
    pub varno: u32,
    pub typid: u32,
    pub collid: u32,
}

pub(crate) fn entry_op<'a>(a: EntryArgs<'a>) -> Result<PgRef<'a, sys::Node>, SiftError> {
    try_pg(|| {
        // SAFETY: builds `Var`, optional `RelabelType`, and optional `TargetEntry` in the current PG context.
        unsafe {
            let mut v = sys::makeVar(a.varno as c_int, a.attno as sys::AttrNumber, a.typid, a.var_typmod, a.collid, 0)
                .cast::<sys::Expr>();
            if a.relabel {
                v = sys::makeRelabelType(
                    v,
                    a.typid,
                    a.relabel_typmod,
                    a.collid,
                    sys::CoercionForm::COERCE_IMPLICIT_CAST,
                )
                .cast();
            }
            let res: *mut sys::Node = if let Some(te) = a.te {
                let src = &*te.as_ptr();
                let ex = a.expr.map_or(v, |e| e.as_ptr().cast());
                let out_te = sys::makeTargetEntry(ex, src.resno, src.resname, src.resjunk);
                (*out_te).ressortgroupref = if a.clear_or_junk { 0 } else { src.ressortgroupref };
                out_te.cast()
            } else if a.make_te {
                sys::makeTargetEntry(
                    a.expr.as_ptr().cast(),
                    a.attno as sys::AttrNumber,
                    ptr::null_mut(),
                    a.clear_or_junk,
                )
                .cast()
            } else {
                v.cast()
            };
            PgRef::from_raw(res)
        }
    })?
    .ok_or_else(|| SiftError::invariant("missing target entry"))
}

pub(crate) fn build_group_subquery<'a>(
    sub: PgRef<'a, sys::Query>,
    gtlist: PgListRef<'a, sys::Node>,
    arr_col: PgRef<'a, sys::Node>,
    part: PgListRef<'a, sys::Node>,
) -> Result<PgRef<'a, sys::Query>, SiftError> {
    try_pg(|| {
        // SAFETY: copies `sub` and appends the array aggregate target entry in the current PG context.
        unsafe {
            let g = sys::copyObjectImpl(sub.as_ptr().cast()).cast::<sys::Query>();
            (*g).targetList = gtlist.as_ptr();
            (*g).windowClause = ptr::null_mut();
            (*g).hasWindowFuncs = false;
            (*g).hasAggs = true;
            (*g).groupClause = sys::list_copy(part.as_ptr());
            let next_resno =
                (if (*g).targetList.is_null() { 0 } else { (*(*g).targetList).length } + 1) as sys::AttrNumber;
            let te = sys::makeTargetEntry(arr_col.as_ptr().cast(), next_resno, sys::pstrdup(c"a".as_ptr()), false);
            (*g).targetList = sys::lappend((*g).targetList, te.cast());
            PgRef::from_raw(g)
        }
    })?
    .ok_or_else(|| SiftError::invariant("missing group subquery"))
}

pub(crate) struct UnnestProjArgs<'a> {
    pub query: PgRef<'a, sys::Query>,
    pub ordinality: bool,
    pub gnames: PgListRef<'a, sys::Node>,
    pub elem: PgRef<'a, sys::Node>,
    pub top_tlist: PgListRef<'a, sys::Node>,
    pub wc: PgRef<'a, sys::Node>,
    pub nkeys: i32,
}

pub(crate) fn build_unnest_projection<'a>(a: UnnestProjArgs<'a>) -> Result<PgRef<'a, sys::Query>, SiftError> {
    let (rtable, from_list, wc_copy) = try_pg(|| {
        // SAFETY: constructs `RangeTblEntry`s, `RangeTblFunction`, and `RangeTblRef`s in the current PG context.
        unsafe {
            let grte = sys::palloc0(size_of::<sys::RangeTblEntry>()).cast::<sys::RangeTblEntry>();
            let urte = sys::palloc0(size_of::<sys::RangeTblEntry>()).cast::<sys::RangeTblEntry>();
            let rf = sys::palloc0(size_of::<sys::RangeTblFunction>()).cast::<sys::RangeTblFunction>();
            let el = a.elem.as_ptr();
            let et = sys::exprType(el);
            let ec = sys::exprCollation(el);
            let var = sys::makeVar(1, (a.nkeys + 1) as sys::AttrNumber, sys::get_array_type(et), -1, ec, 0);
            let fn_args = sys::lappend(ptr::null_mut(), var.cast());
            let fn_expr =
                sys::makeFuncExpr(sys::F_UNNEST_ANYARRAY, et, fn_args, ec, ec, sys::CoercionForm::COERCE_EXPLICIT_CALL);
            (*fn_expr).funcretset = true;
            (*grte).type_ = NodeTag::T_RangeTblEntry;
            (*grte).rtekind = sys::RTEKind::RTE_SUBQUERY;
            (*grte).subquery = a.query.as_ptr();
            (*grte).inFromCl = true;
            let gcols = sys::lappend(a.gnames.as_ptr(), sys::makeString(sys::pstrdup(c"a".as_ptr())).cast());
            (*grte).eref = make_alias(c"g", PgListRef::from_raw(gcols)).as_ptr();
            (*rf).type_ = NodeTag::T_RangeTblFunction;
            (*rf).funcexpr = fn_expr.cast();
            let is_row = (*el).type_ == NodeTag::T_RowExpr;
            let elem_args =
                if is_row { (*el.cast::<sys::RowExpr>()).args } else { sys::lappend(ptr::null_mut(), el.cast()) };
            let mut f = 1i32;
            for arg in PgListRef::<sys::Node>::from_raw(elem_args).iter().flatten() {
                let ap = arg.as_ptr();
                (*rf).funccolcount += 1;
                (*rf).funccolnames =
                    sys::lappend((*rf).funccolnames, sys::makeString(pstrdup_fmt_index(b'c', f).as_ptr()).cast());
                f += 1;
                (*rf).funccoltypes = sys::lappend_oid((*rf).funccoltypes, sys::exprType(ap));
                let tm = if is_row { sys::exprTypmod(ap) } else { -1 };
                (*rf).funccoltypmods = sys::lappend_int((*rf).funccoltypmods, tm);
                (*rf).funccolcollations = sys::lappend_oid((*rf).funccolcollations, sys::exprCollation(ap));
            }
            (*urte).type_ = NodeTag::T_RangeTblEntry;
            (*urte).rtekind = sys::RTEKind::RTE_FUNCTION;
            (*urte).functions = sys::lappend(ptr::null_mut(), rf.cast());
            (*urte).funcordinality = a.ordinality;
            (*urte).lateral = true;
            (*urte).inFromCl = true;
            let ucols = if a.ordinality {
                sys::lappend(sys::list_copy((*rf).funccolnames), sys::makeString(sys::pstrdup(c"rn".as_ptr())).cast())
            } else {
                sys::list_copy((*rf).funccolnames)
            };
            (*urte).eref = make_alias(c"u", PgListRef::from_raw(ucols)).as_ptr();
            let rtable = sys::lappend(sys::lappend(ptr::null_mut(), grte.cast()), urte.cast());
            let from =
                sys::lappend(sys::lappend(ptr::null_mut(), make_rtr(1).as_ptr().cast()), make_rtr(2).as_ptr().cast());
            let wc_copy = if a.ordinality {
                ptr::null_mut()
            } else {
                sys::lappend(ptr::null_mut(), sys::copyObjectImpl(a.wc.as_ptr().cast()))
            };
            (PgListRef::<sys::Node>::from_raw(rtable), opt_abi(PgRef::<sys::List>::from_raw(from)), wc_copy)
        }
    })?;
    let top = crate::plan::bridge::ast_helpers::make_query_impl(rtable, 0, from_list, 0, PgListRef::NIL)?;
    // SAFETY: `top` is a freshly created `Query` node; all list pointers are PG-allocated.
    unsafe {
        let q = top.as_ptr();
        (*q).targetList = a.top_tlist.as_ptr();
        (*q).windowClause = wc_copy;
        (*q).hasWindowFuncs = !a.ordinality;
        PgRef::from_raw(q)
    }
    .ok_or_else(|| SiftError::invariant("missing unnest projection"))
}

pub(crate) fn group_target<'a>(
    op: GroupTargetOp<'a>,
) -> Result<(Option<PgRef<'a, sys::Node>>, Option<PgRef<'a, sys::Node>>), SiftError> {
    try_pg(|| {
        // SAFETY: `GroupTargetOp` carries live PostgreSQL planner nodes matching each variant.
        unsafe {
            match op {
                GroupTargetOp::Key(sub, sgc, resno) => {
                    let src = sys::get_sortgroupclause_tle(sgc.as_ptr().cast(), (*sub.as_ptr()).targetList);
                    let te = sys::copyObjectImpl(src.cast()).cast::<sys::TargetEntry>();
                    (*te).resno = resno as sys::AttrNumber;
                    (*te).resjunk = false;
                    (*te).resname = pstrdup_fmt_index(b'k', resno).as_ptr();
                    let name_node = sys::makeString((*te).resname);
                    (PgRef::from_raw(te.cast()), PgRef::from_raw(name_node.cast()))
                }
                GroupTargetOp::Order(sub, sgc, copy, resno, ridx) => {
                    let src = sys::get_sortgroupclause_tle(sgc.as_ptr().cast(), (*sub.as_ptr()).targetList);
                    let te = sys::copyObjectImpl(src.cast()).cast::<sys::TargetEntry>();
                    (*te).resno = resno as sys::AttrNumber;
                    (*te).resjunk = true;
                    (*te).ressortgroupref = ridx;
                    (*copy.as_ptr()).tleSortGroupRef = ridx;
                    (PgRef::from_raw(te.cast()), None)
                }
                GroupTargetOp::ArgList(e) => {
                    let copied = sys::copyObjectImpl(e.as_ptr().cast()).cast::<sys::Expr>();
                    let te = sys::makeTargetEntry(copied, 1, ptr::null_mut(), false);
                    let list = sys::lappend(ptr::null_mut(), te.cast());
                    (PgRef::from_raw(list.cast()), None)
                }
                GroupTargetOp::MarkCut(aggref, cut_n, cut_kind) => {
                    crate::plan::pb::misc::sift_agg_cut_mark(
                        PgRef::from_raw(aggref.as_ptr().cast()),
                        crate::plan::pb::misc::CSiftCut { kind: cut_kind, n: cut_n },
                    );
                    (None, None)
                }
            }
        }
    })
}

pub(crate) fn unwrap_te(te: PgRef<'_, sys::TargetEntry>) -> Result<(), SiftError> {
    try_pg(|| {
        // SAFETY: `te.expr` is a `WindowFunc` whose first argument is a live `Expr`.
        unsafe {
            let te_p = te.as_ptr();
            let wf = (*te_p).expr.cast::<sys::WindowFunc>();
            let Some(first) = PgListRef::<sys::Node>::from_raw((*wf).args).get(0) else {
                return;
            };
            let val = first.as_ptr().cast::<sys::Expr>();
            let typmod = sys::exprTypmod((*te_p).expr.cast());
            let coll = sys::exprCollation((*te_p).expr.cast());
            (*te_p).expr = if sys::exprTypmod(val.cast()) == typmod && sys::exprCollation(val.cast()) == coll {
                val
            } else {
                sys::makeRelabelType(
                    val,
                    sys::exprType((*te_p).expr.cast()),
                    typmod,
                    coll,
                    sys::CoercionForm::COERCE_IMPLICIT_CAST,
                )
                .cast()
            };
        }
    })
}
