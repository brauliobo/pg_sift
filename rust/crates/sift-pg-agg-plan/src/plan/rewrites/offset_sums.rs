#![cfg(feature = "host-pg")]
use crate::pg::{NodeOpt, tagged};
use crate::plan::abi::rewrite::{CSiftAggResolver, F_SUM_INT2, agg_class, zero_col};
use crate::plan::bridge::ast_helpers::coll_det;
use crate::plan::bridge::pg::{
    copy_object, expr_kids, expr_replace_kids, expr_type_mod_coll, lappend_int, list_make1, list_make1_oid,
    make_arg_list, make_int8_const, make_null_const, make_opclause, run_pg,
};
use crate::plan::bridge::pg_ast::{NodePtr, PgCteHost};
use crate::plan::consts::{F_COUNT_ANY, PG_CATALOG_NAMESPACE};
use crate::plan::expr::compile::{sift_vn_derive_of_rs, strip_zero_interval};
use crate::plan::host::rewrite::{catalog, set};
use crate::plan::host::{rewrite as nodes, snapshot};
use crate::plan::ir::extract_grain::{date_trunc_source, date_trunc_unit};
use crate::plan::rewrites::planner::{col_to_rs, derive_from_rs, derive_pack_rs, derive_unpack_rs};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT2OID, INT8OID};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as sys;
use sift_planner::plan_rewrites::rewrite::{
    self, AggHead, ExprHost, FuncName, JoinSupport, KeyColumn, RelFacts, RewriteHost, UniqueIndex,
};
use sift_planner::plan_rewrites::rewrite_derive::{self, CaseHead, Derivation, DeriveCol, DeriveEnv, DeriveHost};

type Planner<'a> = PgRef<'a, sys::PlannerInfo>;
type Rel<'a> = PgRef<'a, sys::RelOptInfo>;

fn int8_op(nm: &[u8], l: u64, r: u64, ret: u32) -> Result<u64, SiftError> {
    let op = crate::plan::host::pg::lookup_operator(
        u64::from(INT8OID),
        u64::from(INT8OID),
        u64::from(0 != 0),
        nm.as_ptr().cast_mut().cast(),
    )? as u32;
    let e = make_opclause(op, ret, l, r, 0)?;
    set::operator_function(e, catalog::operator_info(u64::from(op))?[0]);
    Ok(e)
}
/// The node of type `T` behind a reader's handle.
fn typed<'a, T>(node: NodeOpt<'a>) -> Option<PgRef<'a, T>>
where
    PgRef<'a, sys::Node>: TypedAs<'a, T>,
{
    tagged(node).and_then(TypedAs::typed)
}

trait TypedAs<'a, T> {
    fn typed(self) -> Option<PgRef<'a, T>>;
}
macro_rules! typed_as {
    ($($ty:ident)*) => {$(
        impl<'a> TypedAs<'a, sys::$ty> for PgRef<'a, sys::Node> {
            fn typed(self) -> Option<PgRef<'a, sys::$ty>> {
                self.cast::<sys::$ty>()
            }
        }
    )*};
}
typed_as!(Aggref RelabelType CoerceViaIO CaseExpr CaseWhen BoolExpr Const OpExpr RestrictInfo SortGroupClause);

/// A node that a catalog or list call returned.
fn returned<'a>(node: *mut PgNode) -> NodeOpt<'a> {
    // SAFETY: the planner owns the node for as long as the reader borrows the query.
    unsafe { PgRef::from_raw(node) }
}

/// Whether the restrictions of `rel` imply the predicate of one of its indexes.
fn implied(predicate: PgListRef<'_, sys::Node>, rel: Rel<'_>) -> Result<bool, SiftError> {
    let clauses = crate::plan::host::pg::ast_actual_clauses(rel.baserestrictinfo().as_ptr().cast(), 0)?;
    Ok(crate::plan::host::pg::ast_implied(predicate.as_ptr().cast(), clauses, 0)? != 0)
}

impl<'pg> ExprHost for PgCteHost<'pg> {
    fn expr_type(&self, node: NodeOpt<'pg>) -> Result<(u32, u32), SiftError> {
        let (typid, _, collation) = expr_type_mod_coll(node.node())?;
        Ok((typid, collation))
    }
    fn func_name(&self, funcid: u32) -> Result<Option<FuncName>, SiftError> {
        let (name, namespace, _) = catalog::function_info(u64::from(funcid))?;
        let name = crate::pg::u64_ptr::<c_char>(name);
        // SAFETY: the catalog lookup returns NULL or a terminated name.
        let name = (!name.is_null()).then(|| unsafe { sift_pg_base::cstr::cstr_bytes(name) });
        Ok(name.map(|name| FuncName {
            name: String::from_utf8_lossy(name).into_owned(),
            builtin: namespace as u32 == PG_CATALOG_NAMESPACE,
        }))
    }
    fn operator_func(&self, opno: u32) -> Result<u32, SiftError> {
        Ok(catalog::operator_info(u64::from(opno))?[0] as u32)
    }
    fn deterministic(&self, collation: u32) -> Result<bool, SiftError> {
        coll_det(collation)
    }
    fn relabel_arg(&self, node: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        Ok(crate::pg::opt_abi(typed::<sys::RelabelType>(node).and_then(|r| r.arg())))
    }
    fn io_coercion(&self, node: NodeOpt<'pg>) -> Result<Option<(NodeOpt<'pg>, u32, u32)>, SiftError> {
        Ok(typed::<sys::CoerceViaIO>(node).map(|c| (crate::pg::opt_abi(c.arg()), c.resulttype(), c.resultcollid())))
    }
}

impl<'pg> RewriteHost for PgCteHost<'pg> {
    type Planner = Planner<'pg>;
    type Rel = Rel<'pg>;

    fn aggregate(&self, node: NodeOpt<'pg>) -> Result<Option<AggHead<NodeOpt<'pg>>>, SiftError> {
        Ok(typed::<sys::Aggref>(node).map(|agg| {
            let distinct = agg.aggdistinct();
            AggHead {
                funcid: agg.aggfnoid(),
                args: returned(agg.args().as_ptr().cast()),
                filtered: agg.aggfilter().is_some(),
                ordered: !agg.aggorder().is_empty(),
                distinct: !distinct.is_empty(),
                distinct_eqop: distinct
                    .get(0)
                    .filter(|_| distinct.len() == 1)
                    .and_then(PgRef::cast::<sys::SortGroupClause>)
                    .map(|clause| clause.eqop()),
            }
        }))
    }
    fn strip_relabel(&self, node: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        Ok(returned(crate::plan::host::pg::ast_strip_relabel(node.node()).cast()))
    }
    fn copy(&self, node: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        Ok(returned(crate::pg::node_ptr(copy_object(node.node())?)))
    }
    fn map_children(
        &self,
        node: NodeOpt<'pg>,
        mut f: impl FnMut(NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError>,
    ) -> Result<NodeOpt<'pg>, SiftError> {
        let kids = expr_kids(node.node(), true)?;
        let mut mapped = Vec::with_capacity(kids.len());
        for kid in kids {
            mapped.push(f(returned(kid.cast()))?.node() as u64);
        }
        Ok(returned(crate::pg::node_ptr(expr_replace_kids(node.node(), &mut mapped)?)))
    }
    fn offset_sum(&self, agg: NodeOpt<'pg>, x: NodeOpt<'pg>, delta: i64) -> Result<NodeOpt<'pg>, SiftError> {
        let (agg, x) = (agg.node(), x.node());
        let sum = crate::pg::node_ptr(copy_object(agg)?);
        let cnt = crate::pg::node_ptr(copy_object(agg)?);
        set::agg_function(
            crate::pg::required_node(&sum)?,
            u64::from(F_SUM_INT2),
            nodes::aggregate(crate::pg::planner_node(&sum))[0] >> 32,
        );
        set::agg_types(
            crate::pg::required_node(&sum)?,
            list_make1_oid(INT2OID)?,
            nodes::aggregate_options(crate::pg::planner_node(&sum))[1],
        );
        let agg = crate::pg::required_node(&sum)?;
        set::agg_args(agg, make_arg_list(copy_object(x)?)?);
        set::agg_numbers(agg, (-1i64) as u64, (-1i64) as u64);
        let agg = crate::pg::required_node(&cnt)?;
        set::agg_function(agg, u64::from(F_COUNT_ANY), u64::from(INT8OID));
        set::agg_transition(agg, u64::from(INT8OID), 0);
        set::agg_types(
            crate::pg::required_node(&cnt)?,
            list_make1_oid(INT2OID)?,
            nodes::aggregate_options(crate::pg::planner_node(&cnt))[1],
        );
        let agg = crate::pg::required_node(&cnt)?;
        set::agg_args(agg, make_arg_list(copy_object(x)?)?);
        set::agg_numbers(agg, (-1i64) as u64, (-1i64) as u64);
        let w = crate::plan::host::pg::make_or_copy(12, ptr::null_mut())?;
        let cx = crate::plan::host::pg::make_or_copy(11, ptr::null_mut())?;
        let eq0 = int8_op(b"=\0", copy_object(cnt)?, make_int8_const(0)?, BOOLOID)?;
        set::when_results(crate::pg::required_node(&w)?, eq0, make_null_const(INT8OID, -1, 0)?);
        set::when_location(crate::pg::required_node(&w)?, (-1i64) as u64);
        let mul = int8_op(b"*\0", make_int8_const(delta)?, cnt as usize as u64, INT8OID)?;
        let add = int8_op(b"+\0", sum as usize as u64, mul, INT8OID)?;
        let node = crate::pg::required_node(&cx)?;
        set::case_type(node, u64::from(INT8OID), ((-1i32) as u32 as u64) << 32);
        set::case_args(node, list_make1(w)?);
        set::case_results(node, 0, add);
        Ok(returned(cx.cast()))
    }

    fn plain_relation(&self, planner: Planner<'pg>, relid: u32) -> Result<Option<(Rel<'pg>, bool)>, SiftError> {
        let alone = planner.all_baserels().iter().count() == 1;
        Ok(planner.rel(relid).filter(|rel| rel.rtekind() == sys::RTEKind::RTE_RELATION).map(|rel| (rel, alone)))
    }
    fn relation(&self, rel: Rel<'pg>) -> Result<RelFacts<NodeOpt<'pg>>, SiftError> {
        Ok(RelFacts {
            relid: rel.relid(),
            relids: returned(rel.relids().as_ptr().cast()),
            notnull: returned(rel.notnullattnums().as_ptr().cast()),
        })
    }
    fn restrictions(&self, rel: Rel<'pg>) -> Result<Vec<(NodeOpt<'pg>, u32)>, SiftError> {
        let clauses = rel.baserestrictinfo().iter().flatten().filter_map(PgRef::cast::<sys::RestrictInfo>);
        Ok(clauses
            .map(|info| {
                let clause = info.clause();
                let collation = clause.and_then(PgRef::cast::<sys::OpExpr>).map_or(0, |op| op.inputcollid());
                (crate::pg::opt_abi(clause), collation)
            })
            .collect())
    }
    fn join_clauses(&self, rel: Rel<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let clauses = rel.joininfo().iter().flatten().filter_map(PgRef::cast::<sys::RestrictInfo>);
        Ok(clauses
            .filter(|info| {
                let outer = info.outer_relids();
                !info.is_pushed_down()
                    && outer.iter().next().is_some()
                    && outer.iter().all(|member| member as u32 != rel.relid())
            })
            .filter_map(|info| info.clause().filter(|clause| clause.cast::<sys::OpExpr>().is_some()))
            .map(|clause| crate::pg::opt_abi(Some(clause)))
            .collect())
    }
    fn unique_indexes(&self, rel: Rel<'pg>) -> Result<Vec<UniqueIndex>, SiftError> {
        let mut unique = Vec::new();
        for index in rel.indexlist().iter().flatten().filter_map(PgRef::cast::<sys::IndexOptInfo>) {
            if !index.unique() || !index.immediate() || index.hypothetical() || index.nkeycolumns() < 1 {
                continue;
            }
            let predicate = index.indpred();
            if !predicate.is_empty() && !(index.pred_ok() && implied(predicate, rel)?) {
                continue;
            }
            let (opfamilies, collations) = (index.key_opfamilies(), index.key_collations());
            let columns = index.key_columns().iter().take(index.nkeycolumns() as usize).enumerate();
            let columns = columns
                .map(|(k, attno)| KeyColumn {
                    attno,
                    opfamily: opfamilies.get(k).unwrap_or_default(),
                    collation: collations.get(k).unwrap_or_default(),
                })
                .collect();
            unique.push(UniqueIndex { columns, nulls_not_distinct: index.nullsnotdistinct() });
        }
        Ok(unique)
    }
    fn fixed_members(
        &self,
        planner: Planner<'pg>,
        opfamily: u32,
        collation: u32,
        relids: NodeOpt<'pg>,
    ) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        // SAFETY: the handle of a relation's members is a bitmap set.
        let relids = unsafe { PgSet::from_raw(relids.node().cast()) };
        let mut members = Vec::new();
        for class in planner.eq_classes().iter().flatten().filter_map(PgRef::cast::<sys::EquivalenceClass>) {
            if !class.ec_has_const()
                || class.ec_has_volatile()
                || !class.ec_opfamilies().iter().any(|family| family == opfamily)
                || (collation != 0 && class.ec_collation() != collation)
            {
                continue;
            }
            let all = class.ec_members().iter().flatten().filter_map(PgRef::cast::<sys::EquivalenceMember>);
            members.extend(
                all.filter(|member| !member.em_is_child() && member.em_relids().iter().eq(relids.iter()))
                    .map(|member| crate::pg::opt_abi(member.em_expr())),
            );
        }
        Ok(members)
    }
    fn grouped_exprs(&self, planner: Planner<'pg>) -> Result<Vec<(NodeOpt<'pg>, u32)>, SiftError> {
        let targets = planner.processed_tlist().as_ptr().cast();
        let sets = planner.parse().map(|query| query.grouping_sets()).unwrap_or_default();
        let mut grouped = Vec::new();
        let clauses = planner.processed_group_clause().iter().flatten();
        for clause in clauses.filter_map(PgRef::cast::<sys::SortGroupClause>) {
            let sortgroupref = clause.tle_sort_group_ref() as i32;
            let mut kept = true;
            for set in sets.iter() {
                let set = set.map_or(0, |set| set.as_ptr() as u64);
                kept &= crate::plan::scope::pg::list_member_int(set, sortgroupref)?;
            }
            if kept {
                let expr = crate::plan::host::pg::sort_expression(clause.as_ptr().cast(), targets)?;
                grouped.push((returned(expr.cast()), clause.eqop()));
            }
        }
        Ok(grouped)
    }
    fn column_var(
        &self,
        planner: Planner<'pg>,
        var: NodeOpt<'pg>,
        relid: u32,
        att: i16,
    ) -> Result<NodeOpt<'pg>, SiftError> {
        let table = planner.rte(relid).map_or(0, |rte| rte.relid());
        let copy = crate::pg::node_ptr(copy_object(var.node())?);
        let old_no = crate::plan::host::client::read::var_no(copy);
        set::var_source(copy as u64, old_no, i64::from(att) as u64);
        let (typid, typmod, collation) = catalog::attribute_layout(u64::from(table), i64::from(att) as u64)?;
        set::var_type(crate::pg::required_node(&copy)?, typid, (typmod & 0xFFFF_FFFF) | (collation << 32));
        Ok(returned(copy))
    }

    fn strict(&self, opno: u32) -> Result<bool, SiftError> {
        Ok(catalog::operator_info(u64::from(opno))?[1] != 0)
    }
    fn strategy(&self, opno: u32, opfamily: u32) -> Result<u64, SiftError> {
        Ok(catalog::operator_strategy(u64::from(opno), u64::from(opfamily), 0)?.0)
    }
    fn join_support(&self, opno: u32, typid: u32) -> Result<JoinSupport, SiftError> {
        let (.., mergeable, hashable) = catalog::operator_strategy(u64::from(opno), 0, u64::from(typid))?;
        Ok(JoinSupport { mergeable: mergeable != 0, hashable: hashable != 0 })
    }
}

impl<'pg, 'r> DeriveHost<&'r CSiftAggResolver> for PgCteHost<'pg> {
    type Column = CSiftAggCol;

    fn environment(&self, resolver: &'r CSiftAggResolver) -> Result<DeriveEnv, SiftError> {
        let encoding = snapshot::planner_constants().encoding;
        let limits = snapshot::expression_limits();
        let utf8 = encoding & (1 << 16) != 0;
        Ok(DeriveEnv {
            arithmetic: resolver.arith_ok,
            utf8,
            countable_characters: utf8 || (encoding >> 24) & 0xff == 1,
            max_case: limits.case_conds as usize,
            max_tokens: limits.arith_tokens as usize,
            max_stack: limits.arith_stack as i32,
        })
    }
    fn column(&self, resolver: &'r CSiftAggResolver, e: NodeOpt<'pg>) -> Result<Option<CSiftAggCol>, SiftError> {
        let mut col = zero_col();
        let read = crate::plan::host::pg::resolve_column(
            core::ptr::from_ref(resolver).cast_mut().cast(),
            e.node(),
            false,
            (&raw mut col).cast(),
        )?;
        Ok(read.then_some(col))
    }
    fn describe(&self, column: &CSiftAggCol) -> DeriveCol {
        col_to_rs(column)
    }
    fn text_bytes(&self, node: NodeOpt<'pg>) -> Result<Vec<u8>, SiftError> {
        let (data, len) =
            catalog::packed_bytes(nodes::constant(crate::pg::tagged(node).and_then(|node| node.cast()))[3])?;
        // SAFETY: the packed text has `len` readable bytes.
        Ok(unsafe { crate::guard::opt_slice(crate::plan::bridge::rewrite::u2p::<u8>(data), len as usize) }.to_vec())
    }
    fn type_class(&self, typid: u32) -> Result<u32, SiftError> {
        Ok(agg_class(typid))
    }
    fn type_base(&self, typid: u32) -> Result<u32, SiftError> {
        Ok(catalog::type_base(u64::from(typid))?.0 as u32)
    }
    fn case_fields(&self, node: NodeOpt<'pg>) -> Result<Option<CaseHead<NodeOpt<'pg>>>, SiftError> {
        Ok(typed::<sys::CaseExpr>(node).map(|case| CaseHead {
            has_arg: case.arg().is_some(),
            whens: returned(case.args().as_ptr().cast()),
            fallback: crate::pg::opt_abi(case.defresult()),
        }))
    }
    fn when_fields(&self, node: NodeOpt<'pg>) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
        Ok(typed::<sys::CaseWhen>(node)
            .map_or((None, None), |when| (crate::pg::opt_abi(when.expr()), crate::pg::opt_abi(when.result()))))
    }
    fn and_args(&self, node: NodeOpt<'pg>) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        Ok(typed::<sys::BoolExpr>(node)
            .filter(|expr| expr.boolop() == sys::BoolExprType::AND_EXPR)
            .map(|expr| returned(expr.args().as_ptr().cast())))
    }
    fn date_trunc_unit(&self, unit: NodeOpt<'pg>) -> Result<Option<i64>, SiftError> {
        date_trunc_unit(tagged(unit))
    }
    fn date_trunc_source(&self, e: NodeOpt<'pg>) -> Result<Option<(NodeOpt<'pg>, i64)>, SiftError> {
        let stripped = strip_zero_interval(e.node())?;
        // SAFETY: stripping returns a part of the expression.
        let source = date_trunc_source(unsafe { PgRef::from_raw(stripped.cast()) })?;
        Ok(source.map(|(node, stride)| (returned(node.cast_mut()), stride)))
    }
}

fn has_offset_sum_cand(n_r: Option<PgRef<'_, sys::Node>>) -> Result<bool, SiftError> {
    let Some(n_r) = n_r else {
        return Ok(false);
    };
    if let Some(agg) = n_r.cast::<sys::Aggref>()
        && agg.aggfilter().is_none()
        && agg.aggorder().is_empty()
        && agg.aggdistinct().is_empty()
        && agg.args().len() == 1
        && agg
            .args()
            .of::<sys::TargetEntry>()
            .next()
            .and_then(|t| t.expr())
            .is_some_and(|e| e.cast::<sys::OpExpr>().is_some())
    {
        return Ok(true);
    }
    for k in super::children(n_r, false, None)? {
        if has_offset_sum_cand(k)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn collapse_offset_sums_impl(expr: Option<PgRef<'_, sys::Node>>) -> Result<*mut PgNode, SiftError> {
    if !has_offset_sum_cand(expr)? {
        return Ok(expr.map_or(ptr::null_mut(), |v| v.as_ptr().cast()));
    }
    Ok(rewrite::collapse_offset_sums(&PgCteHost::default(), crate::pg::opt_abi(expr))?.node())
}
pub fn count_counts_rows_impl(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    agg: PgRef<'_, sys::Aggref>,
) -> Result<bool, SiftError> {
    rewrite::count_counts_rows(&PgCteHost::default(), root, crate::pg::opt_abi(Some(agg)))
}
pub fn distinct_key_of_row_impl(
    agg: PgRef<'_, sys::Aggref>,
    rel: PgRef<'_, sys::RelOptInfo>,
) -> Result<bool, SiftError> {
    rewrite::distinct_key_of_row(&PgCteHost::default(), crate::pg::opt_abi(Some(agg)), rel)
}
pub fn count_present_vars_impl<'a>(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    agg: PgRef<'a, sys::Aggref>,
) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    let Some(root) = root else { return Ok(PgListRef::NIL) };
    let vars = rewrite::count_present_vars(&PgCteHost::default(), root, crate::pg::opt_abi(Some(agg)))?;
    // SAFETY: the rewrite returns a variable list in the aggregate's planner context.
    Ok(unsafe { PgListRef::from_raw(vars.node().cast()) })
}
pub fn affine_of_impl<'a>(e: PgRef<'a, sys::Node>) -> Result<(Option<PgRef<'a, sys::Node>>, i64, u32), SiftError> {
    let affine = rewrite::affine_of(&PgCteHost::default(), crate::pg::opt_abi(Some(e)))?;
    Ok(affine.map_or((None, 0, 0), |(var, delta, typid)| (tagged(var), delta, typid)))
}
pub fn date_trunc_bin_impl(
    rs: &CSiftAggResolver,
    e: PgRef<'_, sys::Node>,
    src: &mut CSiftAggCol,
) -> Result<(bool, i64, bool), SiftError> {
    let bin = rewrite_derive::date_trunc_bin(&PgCteHost::default(), rs, crate::pg::opt_abi(Some(e)))?;
    Ok(bin.map_or((false, 0, false), |bin| {
        *src = CSiftAggCol { typid: bin.typid, ..bin.column };
        (true, bin.stride, bin.date_source)
    }))
}
pub fn sift_agg_derive_of(
    rs: &CSiftAggResolver,
    e: Option<PgRef<'_, sys::Node>>,
    key: bool,
    mut d: Option<&mut CSiftAggDerive>,
) -> Result<Option<u32>, SiftError> {
    if let Some(dst) = d.as_deref_mut() {
        *dst = FromZeros::new_zeroed();
    }
    Ok(match rewrite_derive::derive_of(&PgCteHost::default(), rs, crate::pg::opt_abi(e), key)? {
        Derivation::Entry(entry, typid) => {
            if let Some(dst) = d {
                derive_from_rs(dst, &entry);
            }
            Some(typid)
        }
        Derivation::Numbered(typid) => match (d, e) {
            (Some(dst), Some(e)) => sift_vn_derive_of_rs(rs, e, dst)?.then_some(typid),
            _ => None,
        },
        Derivation::None => None,
    })
}
pub unsafe extern "C" fn sift_agg_derive_pack(ints: *mut c_void, s: *const CSiftAggSpec) -> *mut c_void {
    unsafe {
        run_pg(ints, || {
            let Some(sp) = s.as_ref() else {
                return Ok(ints);
            };
            let encoded = derive_pack_rs(sp)?;
            let mut l = ints;
            for v in encoded {
                l = lappend_int(l.cast(), v)?.cast();
            }
            Ok(l)
        })
    }
}
pub unsafe extern "C" fn sift_agg_derive_unpack(s: *mut CSiftAggSpec, ints: *const c_void, at: c_int) {
    unsafe {
        run_pg((), || {
            let Some(sp) = s.as_mut() else {
                return Ok(());
            };
            let buf: Vec<i32> = sift_pg_base::pg::ast::list_iter_int(ints.cast()).skip(at.max(0) as usize).collect();
            derive_unpack_rs(sp, &buf)
        });
    }
}
