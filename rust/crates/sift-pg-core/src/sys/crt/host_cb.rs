use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::{ast, pg_try_call, server};
use sift_pg_base::sys::pg;

const FRAMEOPTION_DEFAULTS: c_int = 0x0422;

unsafe extern "C" {
    fn sift_pg_node_tag_code(n: *const PgNode) -> c_int;
}

#[inline]
fn try_pg<T>(f: impl FnOnce() -> T) -> Result<T, SiftError> {
    pg_try_call(f)
}

macro_rules! ast_read_fn {
    ($($name:ident($($arg:ident: $ty:ty),*) => $body:expr;)*) => {
        $(
            #[inline]
            pub fn $name($($arg: $ty),*) -> u64 {
                // SAFETY: Caller passes live PostgreSQL pointers of the expected type.
                unsafe { $body }
            }
        )*
    };
}

macro_rules! ast_try_fn {
    ($($name:ident($($arg:ident: $ty:ty),*) => $body:expr;)*) => {
        $(
            #[inline]
            pub fn $name($($arg: $ty),*) -> Result<u64, SiftError> {
                try_pg(|| unsafe { $body })
            }
        )*
    };
}

macro_rules! ast_read_node {
    ($($name:ident($n:ident) => $body:expr;)*) => {
        ast_read_fn!($($name($n: *const PgNode) => $body;)*);
    };
}

macro_rules! ast_try_node {
    ($($name:ident($n:ident) => $body:expr;)*) => {
        ast_try_fn!($($name($n: *const PgNode) => $body;)*);
    };
}

macro_rules! ast_try_id {
    ($($name:ident($id:ident) => $body:expr;)*) => {
        ast_try_fn!($($name($id: u32) => $body;)*);
    };
}

macro_rules! ast_try_id2 {
    ($($name:ident($a:ident, $b:ident) => $body:expr;)*) => {
        ast_try_fn!($($name($a: u32, $b: u32) => $body;)*);
    };
}

ast_try_node! {
    volatile(n) => {
        if n.is_null()
            || matches!(
                (*n.cast::<pg::Node>()).type_,
                pg::NodeTag::T_Var | pg::NodeTag::T_Const | pg::NodeTag::T_Param
            )
        {
            0
        } else {
            u64::from(pg::contain_volatile_functions(n.cast_mut().cast()))
        }
    };
    mutable(n) => {
        if n.is_null()
            || matches!(
                (*n.cast::<pg::Node>()).type_,
                pg::NodeTag::T_Var | pg::NodeTag::T_Const | pg::NodeTag::T_Param
            )
        {
            0
        } else {
            u64::from(pg::contain_mutable_functions(n.cast_mut().cast()))
        }
    };
}

ast_read_fn! {
    length(list: *const PgList) => if list.is_null() { 0 } else { (*list.cast::<pg::List>()).length as u64 };
    nth(list: *const PgList, index: i64) => {
        let l = &*list.cast::<pg::List>();
        sift_pg_base::guard::opt_slice(l.elements, l.length.max(0) as usize)[index as usize].ptr_value.addr() as u64
    };
    rte(node: *const PgNode, other: u32) => {
        let rt = (*node.cast::<pg::Query>()).rtable;
        if rt.is_null() || other == 0 {
            0
        } else {
            sift_pg_base::guard::opt_slice((*rt).elements, (*rt).length.max(0) as usize)[(other - 1) as usize]
                .ptr_value
                .addr() as u64
        }
    };
    has_sortref(id: u32, list: *const PgList) => u64::from(!pg::get_sortgroupref_clause_noerr(id, list.cast_mut().cast()).is_null());
}

ast_try_fn! {
    equal(node: *const PgNode, other: *const PgNode) => {
        if ptr::eq(node, other) {
            return 1;
        }
        if node.is_null() || other.is_null() {
            return 0;
        }
        let ta = (*node.cast::<pg::Node>()).type_;
        let tb = (*other.cast::<pg::Node>()).type_;
        if ta != tb {
            return 0;
        }
        if ta == pg::NodeTag::T_Var {
            let a = &*node.cast::<pg::Var>();
            let b = &*other.cast::<pg::Var>();
            if a.varno != b.varno
                || a.varattno != b.varattno
                || a.vartype != b.vartype
                || a.vartypmod != b.vartypmod
                || a.varcollid != b.varcollid
                || a.varlevelsup != b.varlevelsup
            {
                return 0;
            }
            if ptr::eq(a.varnullingrels, b.varnullingrels) {
                return 1;
            }
        }
        u64::from(pg::equal(node.cast(), other.cast()))
    };
    explicit(list: *const PgList) => if list.is_null() { 0 } else { pg::make_ands_explicit(list.cast_mut().cast()).addr() as u64 };
    conjunction(node: *const PgNode, other: *const PgNode) => {
        let list = server::lappend(server::lappend(ptr::null_mut(), node.cast_mut().cast()), other.cast_mut().cast());
        pg::make_andclause(list.cast()).addr() as u64
    };
    sort_expr(node: *const PgNode, list: *const PgList) => {
        pg::get_sortgroupclause_expr(node.cast_mut().cast(), list.cast_mut().cast()).addr() as u64
    };
}

ast_read_node! {
    strip(n) => ast::strip_relabel(n.cast_mut().cast()).addr() as u64;
    tag(n) => sift_pg_node_tag_code(n) as u64;
    var_info(n) => {
        let v = &*n.cast::<pg::Var>();
        let empty = v.varnullingrels.is_null() || (*v.varnullingrels).nwords == 0;
        u64::from(v.varno as u16)
            | (u64::from(v.varattno as u16) << 16)
            | (u64::from(v.varlevelsup as u16) << 32)
            | (u64::from(empty) << 48)
    };
    var_type(n) => u64::from((*n.cast::<pg::Var>()).vartype);
    var_collation(n) => u64::from((*n.cast::<pg::Var>()).varcollid);
    const_info(n) => {
        let c = &*n.cast::<pg::Const>();
        u64::from(c.consttype) | (u64::from(c.constisnull) << 32)
    };
    const_int(n) => {
        let c = &*n.cast::<pg::Const>();
        (if c.consttype == pg::INT2OID {
            c.constvalue as i16 as i64
        } else if c.consttype == pg::INT4OID {
            c.constvalue as i32 as i64
        } else {
            c.constvalue as i64
        }) as u64
    };
    operator(n) => {
        let o = &*n.cast::<pg::OpExpr>();
        u64::from(o.opno) | (u64::from(o.opfuncid) << 32)
    };
    op_args(n) => (*n.cast::<pg::OpExpr>()).args.addr() as u64;
    op_collation(n) => u64::from((*n.cast::<pg::OpExpr>()).inputcollid);
    function(n) => {
        let f = &*n.cast::<pg::FuncExpr>();
        u64::from(f.funcid) | (u64::from(f.funcretset) << 32)
    };
    func_args(n) => (*n.cast::<pg::FuncExpr>()).args.addr() as u64;
    func_collation(n) => u64::from((*n.cast::<pg::FuncExpr>()).inputcollid);
    result_type(n) => u64::from((*n.cast::<pg::FuncExpr>()).funcresulttype);
    bool_kind(n) => u64::from((*n.cast::<pg::BoolExpr>()).boolop.0);
    bool_args(n) => (*n.cast::<pg::BoolExpr>()).args.addr() as u64;
    null_test(n) => {
        let nt = &*n.cast::<pg::NullTest>();
        u64::from(nt.nulltesttype.0) | (u64::from(nt.argisrow) << 8)
    };
    null_arg(n) => (*n.cast::<pg::NullTest>()).arg.addr() as u64;
    agg_info(n) => {
        let a = &*n.cast::<pg::Aggref>();
        u64::from(a.aggfnoid) | (u64::from(a.aggtype) << 32)
    };
    agg_args(n) => (*n.cast::<pg::Aggref>()).args.addr() as u64;
    agg_filter(n) => (*n.cast::<pg::Aggref>()).aggfilter.addr() as u64;
    agg_flags(n) => {
        let a = &*n.cast::<pg::Aggref>();
        u64::from(a.aggkind as u8)
            | (u64::from(a.aggstar) << 8)
            | (u64::from(a.aggvariadic) << 9)
            | (u64::from(!a.aggorder.is_null()) << 10)
            | (u64::from(!a.aggdistinct.is_null()) << 11)
    };
    case_arg(n) => (*n.cast::<pg::CaseExpr>()).arg.addr() as u64;
    case_arms(n) => (*n.cast::<pg::CaseExpr>()).args.addr() as u64;
    case_default(n) => (*n.cast::<pg::CaseExpr>()).defresult.addr() as u64;
    case_type(n) => {
        let c = &*n.cast::<pg::CaseExpr>();
        u64::from(c.casetype) | (u64::from(c.casecollid) << 32)
    };
    when_expr(n) => (*n.cast::<pg::CaseWhen>()).expr.addr() as u64;
    when_result(n) => (*n.cast::<pg::CaseWhen>()).result.addr() as u64;
    target_expr(n) => (*n.cast::<pg::TargetEntry>()).expr.addr() as u64;
    target_info(n) => {
        let t = &*n.cast::<pg::TargetEntry>();
        u64::from(t.resjunk) | (u64::from(t.ressortgroupref) << 1) | (u64::from(t.resno as u16) << 33)
    };
    param(n) => {
        let p = &*n.cast::<pg::Param>();
        u64::from(p.paramkind.0) | (u64::from(p.paramid as u16) << 8) | (u64::from(p.paramtype) << 32)
    };
    link_type(n) => u64::from((*n.cast::<pg::SubLink>()).subLinkType.0);
    subselect(n) => (*n.cast::<pg::SubLink>()).subselect.addr() as u64;
    link_test(n) => (*n.cast::<pg::SubLink>()).testexpr.addr() as u64;
    rtable(n) => (*n.cast::<pg::Query>()).rtable.addr() as u64;
    targets(n) => (*n.cast::<pg::Query>()).targetList.addr() as u64;
    fromlist(n) => {
        let jt = (*n.cast::<pg::Query>()).jointree;
        if jt.is_null() { 0 } else { (*jt).fromlist.addr() as u64 }
    };
    quals(n) => {
        let jt = (*n.cast::<pg::Query>()).jointree;
        if jt.is_null() { 0 } else { (*jt).quals.addr() as u64 }
    };
    windows(n) => (*n.cast::<pg::Query>()).windowClause.addr() as u64;
    distinct(n) => (*n.cast::<pg::Query>()).distinctClause.addr() as u64;
    sort(n) => (*n.cast::<pg::Query>()).sortClause.addr() as u64;
    groups(n) => (*n.cast::<pg::Query>()).groupClause.addr() as u64;
    limit(n) => (*n.cast::<pg::Query>()).limitCount.addr() as u64;
    query_flags(n) => {
        let q = &*n.cast::<pg::Query>();
        u64::from(q.commandType == pg::CmdType::CMD_SELECT)
            | (u64::from(!q.jointree.is_null()) << 1)
            | (u64::from(q.hasWindowFuncs) << 2)
            | (u64::from(q.hasAggs) << 3)
            | (u64::from(q.hasSubLinks) << 4)
            | (u64::from(!q.rowMarks.is_null()) << 5)
            | (u64::from(q.hasDistinctOn) << 6)
            | (u64::from(q.hasTargetSRFs) << 7)
            | (u64::from(q.limitOption == pg::LimitOption::LIMIT_OPTION_WITH_TIES) << 8)
            | (u64::from(!q.setOperations.is_null()) << 9)
            | (u64::from(!q.groupingSets.is_null()) << 10)
            | (u64::from(q.hasRecursive) << 11)
            | (u64::from(!q.cteList.is_null()) << 12)
            | (u64::from(!q.limitOffset.is_null()) << 13)
            | (u64::from(!q.havingQual.is_null()) << 14)
            | (u64::from(q.hasForUpdate) << 15)
    };
    relid(n) => u64::from((*n.cast::<pg::RangeTblEntry>()).relid);
    subquery(n) => (*n.cast::<pg::RangeTblEntry>()).subquery.addr() as u64;
    rtindex(n) => (*n.cast::<pg::RangeTblRef>()).rtindex as u32 as u64;
    join_type(n) => u64::from((*n.cast::<pg::JoinExpr>()).jointype.0);
    join_left(n) => (*n.cast::<pg::JoinExpr>()).larg.addr() as u64;
    join_right(n) => (*n.cast::<pg::JoinExpr>()).rarg.addr() as u64;
    partition(n) => (*n.cast::<pg::WindowClause>()).partitionClause.addr() as u64;
    order(n) => (*n.cast::<pg::WindowClause>()).orderClause.addr() as u64;
    frame(n) => {
        let w = &*n.cast::<pg::WindowClause>();
        u64::from(w.winref) | (u64::from(w.frameOptions == FRAMEOPTION_DEFAULTS) << 32)
    };
    sortref(n) => u64::from((*n.cast::<pg::SortGroupClause>()).tleSortGroupRef);
    window(n) => {
        let w = &*n.cast::<pg::WindowFunc>();
        u64::from(w.winfnoid) | (u64::from(!w.aggfilter.is_null()) << 32) | (u64::from(w.winref) << 33)
    };
    window_args(n) => (*n.cast::<pg::WindowFunc>()).args.addr() as u64;
    coalesce_args(n) => (*n.cast::<pg::CoalesceExpr>()).args.addr() as u64;
    coalesce_type(n) => u64::from((*n.cast::<pg::CoalesceExpr>()).coalescetype);
    scalar_op(n) => {
        let s = &*n.cast::<pg::ScalarArrayOpExpr>();
        u64::from(s.opno) | (u64::from(s.useOr) << 32)
    };
    scalar_args(n) => (*n.cast::<pg::ScalarArrayOpExpr>()).args.addr() as u64;
    scalar_collation(n) => u64::from((*n.cast::<pg::ScalarArrayOpExpr>()).inputcollid);
}

ast_try_node! {
    copy(n) => if n.is_null() { 0 } else { pg::copyObjectImpl(n.cast()).addr() as u64 };
    expr_type(n) => {
        if n.is_null() {
            return u64::from(pg::exprType(n.cast()));
        }
        match (*n.cast::<pg::Node>()).type_ {
            pg::NodeTag::T_Var => u64::from((*n.cast::<pg::Var>()).vartype),
            pg::NodeTag::T_Const => u64::from((*n.cast::<pg::Const>()).consttype),
            pg::NodeTag::T_Param => u64::from((*n.cast::<pg::Param>()).paramtype),
            pg::NodeTag::T_Aggref => u64::from((*n.cast::<pg::Aggref>()).aggtype),
            pg::NodeTag::T_FuncExpr => u64::from((*n.cast::<pg::FuncExpr>()).funcresulttype),
            pg::NodeTag::T_OpExpr => u64::from((*n.cast::<pg::OpExpr>()).opresulttype),
            pg::NodeTag::T_RelabelType => u64::from((*n.cast::<pg::RelabelType>()).resulttype),
            pg::NodeTag::T_BoolExpr
            | pg::NodeTag::T_ScalarArrayOpExpr
            | pg::NodeTag::T_NullTest
            | pg::NodeTag::T_BooleanTest => u64::from(pg::BOOLOID),
            _ => u64::from(pg::exprType(n.cast())),
        }
    };
    typmod(n) => {
        if n.is_null() {
            return (-1i64) as u64;
        }
        let m = match (*n.cast::<pg::Node>()).type_ {
            pg::NodeTag::T_Var => (*n.cast::<pg::Var>()).vartypmod,
            pg::NodeTag::T_Const => (*n.cast::<pg::Const>()).consttypmod,
            pg::NodeTag::T_Param => (*n.cast::<pg::Param>()).paramtypmod,
            pg::NodeTag::T_RelabelType => (*n.cast::<pg::RelabelType>()).resulttypmod,
            _ => pg::exprTypmod(n.cast()),
        };
        i64::from(m) as u64
    };
    collation(n) => {
        if n.is_null() {
            return 0;
        }
        let c = match (*n.cast::<pg::Node>()).type_ {
            pg::NodeTag::T_Var => (*n.cast::<pg::Var>()).varcollid,
            pg::NodeTag::T_Const => (*n.cast::<pg::Const>()).constcollid,
            pg::NodeTag::T_Param => (*n.cast::<pg::Param>()).paramcollid,
            pg::NodeTag::T_OpExpr => (*n.cast::<pg::OpExpr>()).opcollid,
            pg::NodeTag::T_FuncExpr => (*n.cast::<pg::FuncExpr>()).funccollid,
            pg::NodeTag::T_RelabelType => (*n.cast::<pg::RelabelType>()).resultcollid,
            _ => pg::exprCollation(n.cast()),
        };
        u64::from(c)
    };
    implicit(n) => if n.is_null() { 0 } else { pg::make_ands_implicit(n.cast_mut().cast()).addr() as u64 };
    clauses(n) => {
        if n.is_null() {
            0
        } else if (*n.cast::<pg::Node>()).type_ == pg::NodeTag::T_BoolExpr
            && (*n.cast::<pg::BoolExpr>()).boolop == pg::BoolExprType::AND_EXPR
        {
            (*n.cast::<pg::BoolExpr>()).args.addr() as u64
        } else {
            server::lappend(ptr::null_mut(), n.cast_mut().cast()).addr() as u64
        }
    };
    subplans(n) => {
        if n.is_null()
            || matches!(
                (*n.cast::<pg::Node>()).type_,
                pg::NodeTag::T_Var | pg::NodeTag::T_Const | pg::NodeTag::T_Param
            )
        {
            0
        } else {
            u64::from(pg::contain_subplans(n.cast_mut().cast()))
        }
    };
    opcode(n) => {
        let o = &*n.cast::<pg::OpExpr>();
        u64::from(if o.opfuncid != 0 { o.opfuncid } else { pg::get_opcode(o.opno) })
    };
    rte_flags(n) => {
        let r = &*n.cast::<pg::RangeTblEntry>();
        let base = u64::from(r.rtekind.0)
            | (u64::from(r.relkind as u8) << 8)
            | (u64::from(r.inh) << 16)
            | (u64::from(!r.securityQuals.is_null()) << 17)
            | (u64::from(!r.tablesample.is_null()) << 18)
            | (u64::from(r.lateral) << 19);
        if !r.inh || r.relid == 0 {
            base
        } else {
            base | (u64::from(pg::has_subclass(r.relid)) << 20)
        }
    };
}

ast_try_id! {
    base_type(id) => {
        if matches!(
            id,
            pg::BOOLOID
                | pg::INT8OID
                | pg::INT2OID
                | pg::INT4OID
                | pg::TEXTOID
                | pg::OIDOID
                | pg::FLOAT4OID
                | pg::FLOAT8OID
                | pg::VARCHAROID
                | pg::BPCHAROID
                | pg::BYTEAOID
                | pg::NAMEOID
                | pg::DATEOID
                | pg::TIMESTAMPOID
                | pg::TIMESTAMPTZOID
                | pg::INTERVALOID
                | pg::NUMERICOID
                | pg::UUIDOID
                | pg::JSONBOID
        ) {
            u64::from(id)
        } else {
            u64::from(pg::getBaseType(id))
        }
    };
    builtin(id) => u64::from(pg::get_func_namespace(id) == pg::PG_CATALOG_NAMESPACE as u32);
    aggregate_name(id) => {
        if pg::get_func_namespace(id) != pg::PG_CATALOG_NAMESPACE as u32 {
            return 0;
        }
        let name = pg::get_func_name(id);
        if name.is_null() {
            return 0;
        }
        match CStr::from_ptr(name).to_bytes() {
            b"sum" => 1,
            b"count" => 2,
            b"min" => 3,
            b"max" => 4,
            b"avg" => 5,
            _ => 0,
        }
    };
    arithmetic(id) => {
        if pg::get_func_namespace(pg::get_opcode(id)) != pg::PG_CATALOG_NAMESPACE as u32 {
            return 0;
        }
        let name = pg::get_opname(id);
        if name.is_null() {
            return 0;
        }
        match CStr::from_ptr(name).to_bytes() {
            b"+" => 1,
            b"-" => 2,
            b"*" => 3,
            _ => 0,
        }
    };
    strict(id) => u64::from(pg::op_strict(id));
    typlen(id) => i64::from(pg::get_typlen(id)) as u64;
    array_type(id) => u64::from(pg::get_array_type(id));
    type_flags(id) => u64::from(pg::get_element_type(id) != 0) | (u64::from(pg::type_is_rowtype(id)) << 1);
    byte_equal(id) => u64::from(id != 0 && pg::get_collation_isdeterministic(id));
    element_type(id) => u64::from(pg::get_element_type(id));
    commutator(id) => u64::from(pg::get_commutator(id));
    negator(id) => u64::from(pg::get_negator(id));
    deterministic(id) => u64::from(id != 0 && pg::get_collation_isdeterministic(id));
}

#[inline]
pub fn type_class(id: u32) -> Result<u64, SiftError> {
    Ok(match id {
        pg::INT2OID | pg::INT4OID | pg::DATEOID => 1,
        pg::INT8OID | pg::TIMESTAMPOID | pg::TIMESTAMPTZOID | pg::NUMERICOID => 2,
        pg::FLOAT4OID | pg::FLOAT8OID => 3,
        pg::BOOLOID => 4,
        pg::TEXTOID | pg::VARCHAROID => 5,
        _ => 0,
    })
}

ast_try_id2! {
    mergeable(id, other) => u64::from(pg::op_mergejoinable(id, other));
    strategy(id, other) => u64::from(pg::get_op_opfamily_strategy(id, other) as u32);
}

#[inline]
pub fn pg_node_list(nodes: &[u64], conjunction: bool) -> Result<u64, SiftError> {
    if nodes.is_empty() {
        return Ok(0);
    }
    // SAFETY: `nodes` holds valid PostgreSQL node pointers; `lappend` and `make_ands_explicit` run in a single `PG_TRY`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mut list: *mut sift_pg_base::sys::pg::List = core::ptr::null_mut();
            for &node in nodes {
                list = sift_pg_base::sys::pg::lappend(list, core::ptr::with_exposed_provenance_mut(node as usize));
            }
            if conjunction && !list.is_null() {
                sift_pg_base::sys::pg::make_ands_explicit(list).addr() as u64
            } else {
                list.addr() as u64
            }
        })
    }
}

#[derive(Debug)]
pub struct PgChildrenIter {
    stack: [u64; 16],
    heap: Vec<u64>,
    len: usize,
    idx: usize,
}
impl Iterator for PgChildrenIter {
    type Item = u64;
    #[inline]
    fn next(&mut self) -> Option<u64> {
        if self.idx >= self.len {
            return None;
        }
        let item = if self.heap.is_empty() { self.stack[self.idx] } else { self.heap[self.idx] };
        self.idx += 1;
        Some(item)
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len - self.idx;
        (rem, Some(rem))
    }
}
impl ExactSizeIterator for PgChildrenIter {}

#[inline]
pub fn pg_children_iter(node: u64, kind: i32, flags: i32, skip_const_list: bool) -> Result<PgChildrenIter, SiftError> {
    let mut stack = [0u64; 16];
    if node == 0 {
        return Ok(PgChildrenIter { stack, heap: Vec::new(), len: 0, idx: 0 });
    }
    let total = pg_children_into(node, kind, flags, skip_const_list, &mut stack)?;
    let mut heap = Vec::new();
    if total > stack.len() {
        heap.resize(total, 0);
        pg_children_into(node, kind, flags, skip_const_list, &mut heap)?;
    }
    Ok(PgChildrenIter { stack, heap, len: total, idx: 0 })
}
pub fn pg_children(node: u64, kind: i32, flags: i32, skip_const_list: bool) -> Result<Vec<u64>, SiftError> {
    with_pg_children(node, kind, flags, skip_const_list, |items| Ok(items.to_vec()))
}
pub fn with_pg_children<T>(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
    visit: impl FnOnce(&[u64]) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    if node == 0 {
        return visit(&[]);
    }
    let mut stack = [0u64; 32];
    let total = pg_children_into(node, kind, flags, skip_const_list, &mut stack)?;
    if total <= stack.len() {
        return visit(&stack[..total]);
    }
    let mut buf = vec![0u64; total];
    pg_children_into(node, kind, flags, skip_const_list, &mut buf)?;
    visit(&buf)
}
pub fn pg_children_into(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
    buf: &mut [u64],
) -> Result<usize, SiftError> {
    sift_pg_base::pg::tree::pg_children_into(node, kind, flags, skip_const_list, buf)
}
