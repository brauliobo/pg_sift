/*
 * agg/join/dim_guard.c - guarded-first raising dimension analysis (agg/join/pairs.h): proves when every retained PG path of out executes a raising singleton dimension in full once its quiet emptying guard dimensions are non-empty.
 */
#include "postgres.h"

#include "access/nbtree.h"
#include "access/transam.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_opfamily.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rangetypes.h"
#include "utils/syscache.h"
#include "utils/typcache.h"

#include "agg/call_raises.h"
#include "agg/exists_plan.h"
#include "agg/join/pairs.h"
#include "agg/jsonb_check.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/join.h"
#include "agg/safety.h"
#include "agg/star/star.h"
#include "core/catalog.h"
#include "core/compat.h"
#include "miscadmin.h"

static Path *
whole_input(Path *p)
{
	return sift_agg_join_whole_input(p);
}

static bool
scan_path(const Path *p)
{
	return IsA(p, Path) || IsA(p, IndexPath) || IsA(p, BitmapHeapPath) || IsA(p, TidPath) || IsA(p, TidRangePath) || IsA(p, SubqueryScanPath) || IsA(p, ForeignPath) ||
		IsA(p, GroupResultPath) || IsA(p, MinMaxAggPath) || (IsA(p, CustomPath) && ((const CustomPath *) p)->custom_paths == NIL);
}

static Relids
rels_of(const Path *p)
{
	return sift_agg_join_rels_of(p);
}

static bool
keeps_side(JoinType jt, bool outer)
{
	return sift_agg_join_keeps_side(jt, outer);
}

static bool
hash_outer_first(const HashPath *h)
{
	return sift_agg_join_hash_outer_first(h);
}

static bool
merge_sorts_outer(const MergePath *m)
{
	return sift_agg_join_merge_sorts_outer(m);
}

List *
sift_agg_join_guard_paths(PlannerInfo *root, RelOptInfo *out)
{
	Path	   *total = NULL,
			   *startup = NULL,
			   *part = NULL;
	List	   *sorted = NIL;
	double		fraction = root->tuple_fraction;

	foreach_ptr(Path, p, out->pathlist)
		if (!sift_agg_join_has_custom_path(p))
		{
			if (total == NULL || compare_path_costs(p, total, TOTAL_COST) < 0)
				total = p;
			if (startup == NULL || compare_path_costs(p, startup, STARTUP_COST) < 0)
				startup = p;
			if (p->pathkeys != NIL)
				sorted = lappend(sorted, p);
		}
	if (total == NULL)
		return NIL;
	if (root->parse->limitCount == NULL && fraction <= 0.0)
	{
		if (enable_sort && sorted != NIL)
		{
			Path		sort;
			List	   *keep = NIL;

			sift_cost_internal_sort(&sort, root, total->total_cost, total->rows,
									total->pathtarget != NULL ? total->pathtarget->width : 0,
									0.0, work_mem, -1.0);
			foreach_ptr(Path, p, sorted)
			{
				const bool	more_disabled =
#if PG_VERSION_NUM >= 180000
					p->disabled_nodes > total->disabled_nodes;
#else
					sift_path_disabled(p) && !sift_path_disabled(total);
#endif
				const bool	less_disabled =
#if PG_VERSION_NUM >= 180000
					p->disabled_nodes < total->disabled_nodes;
#else
					!sift_path_disabled(p) && sift_path_disabled(total);
#endif

				if (!more_disabled && (less_disabled || p->total_cost <= sort.total_cost))
					keep = lappend(keep, p);
			}
			list_free(sorted);
			sorted = keep;
		}
		return lcons(total, sorted);
	}
	if (fraction >= 1.0 && total->rows > 0)
		fraction = Min(fraction / total->rows, 1.0);
	foreach_ptr(Path, p, out->pathlist)
		if (!sift_agg_join_has_custom_path(p) && (part == NULL || compare_fractional_path_costs(p, part, fraction) < 0))
			part = p;
	return list_concat(list_make3(total, startup, part), sorted);
}

static const Node *
strip_relabel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

static bool
const_non_null(Node *n)
{
	Node	   *folded;

	if (n == NULL)
		return false;
	if (IsA(n, Const))
		return !((const Const *) n)->constisnull;
	if (contain_var_clause(n) || contain_volatile_functions(n) || !sift_cte_fold_consts(n, &folded))
		return false;
	return IsA(folded, Const) && !((const Const *) folded)->constisnull;
}

static bool
row_non_null(const List *row)
{
	if (row == NIL)
		return false;
	foreach_ptr(Node, cell, row)
		if (!const_non_null(cell))
			return false;
	return true;
}

static bool
values_non_empty(const List *values_lists, bool need_any_row)
{
	if (values_lists == NIL)
		return false;
	if (need_any_row)
		return true;
	foreach_ptr(List, row, values_lists)
		if (row_non_null(row))
			return true;
	return false;
}

typedef struct ValuesSrc
{
	Index		rti;
	const Query *queries[8];
	int			nqueries;
	const List *values_lists;
} ValuesSrc;

static bool
query_values_src(const Query *q, bool need_any_row, ValuesSrc *src)
{
	const RangeTblEntry *vrte;

	if (src->nqueries >= 8 || q == NULL || q->commandType != CMD_SELECT || q->setOperations != NULL || q->limitCount != NULL ||
		q->limitOffset != NULL || q->havingQual != NULL || q->hasAggs || q->hasTargetSRFs || q->groupClause != NIL ||
		q->distinctClause != NIL || q->hasSubLinks || q->rowMarks != NIL || q->hasModifyingCTE ||
		q->jointree == NULL || q->jointree->quals != NULL || list_length(q->jointree->fromlist) != 1 ||
		!IsA(linitial(q->jointree->fromlist), RangeTblRef))
		return false;
	if (!need_any_row)
		foreach_node(TargetEntry, te, q->targetList)
			if (!IsA(te->expr, Var) && !const_non_null((Node *) te->expr))
				return false;
	src->queries[src->nqueries++] = q;
	vrte = rt_fetch(linitial_node(RangeTblRef, q->jointree->fromlist)->rtindex, q->rtable);
	if (vrte->securityQuals != NIL || vrte->lateral)
		return false;
	if (vrte->rtekind == RTE_SUBQUERY)
		return query_values_src(vrte->subquery, need_any_row, src);
	if (vrte->rtekind != RTE_VALUES)
		return false;
	src->values_lists = vrte->values_lists;
	return values_non_empty(src->values_lists, need_any_row);
}

static bool
values_src_of(PlannerInfo *root, Relids rels, bool need_any_row, ValuesSrc *src)
{
	Index		rti;
	const RelOptInfo *rel;
	const RangeTblEntry *rte;

	if (bms_membership(rels) != BMS_SINGLETON)
		return false;
	rti = bms_singleton_member(rels);
	rel = rti < root->simple_rel_array_size ? root->simple_rel_array[rti] : NULL;
	if (rel == NULL || rel->baserestrictinfo != NIL)
		return false;
	rte = planner_rt_fetch(rti, root);
	*src = (ValuesSrc) {.rti = rti};
	if (rte->rtekind == RTE_VALUES)
	{
		src->values_lists = rte->values_lists;
		return values_non_empty(src->values_lists, need_any_row);
	}
	if (rte->rtekind == RTE_SUBQUERY)
		return query_values_src(rel->subroot != NULL ? rel->subroot->parse : rte->subquery, need_any_row, src);
	if (rte->rtekind == RTE_CTE && !rte->self_reference)
	{
		PlannerInfo *cr = root;

		for (uint32 up = 0; up < rte->ctelevelsup && cr != NULL; up++)
			cr = cr->parent_root;
		if (cr == NULL)
			return false;
		foreach_node(CommonTableExpr, cte, cr->parse->cteList)
			if (strcmp(cte->ctename, rte->ctename) == 0)
				return IsA(cte->ctequery, Query) && query_values_src((const Query *) cte->ctequery, need_any_row, src);
	}
	return false;
}

static bool
series_out_non_null(const Node *n)
{
	n = strip_relabel(n);
	if (n != NULL && (IsA(n, Var) || const_non_null(unconstify(Node *, n))))
		return true;
	if (n != NULL && IsA(n, FuncExpr) && list_length(((const FuncExpr *) n)->args) == 1)
	{
		const Oid	fid = ((const FuncExpr *) n)->funcid;

		if (fid == F_TIMESTAMPTZ_DATE || fid == F_TIMESTAMP_DATE ||
			fid == F_DATE_TIMESTAMPTZ || fid == F_DATE_TIMESTAMP)
		{
			const Node *a = strip_relabel(linitial(((const FuncExpr *) n)->args));

			return a != NULL && (IsA(a, Var) || const_non_null(unconstify(Node *, a)));
		}
	}
	return 0;
}

/* True if rels is an unfiltered VALUES list (or CTE/subquery over one) or non-empty generate_series guaranteed to produce >= 1 row (with non-NULL join keys when !need_any_row). */
bool
sift_agg_dim_provably_non_empty(PlannerInfo *root, Relids rels, bool need_any_row)
{
	ValuesSrc	src = {0};
	bool		ok = values_src_of(root, rels, need_any_row, &src);

	if (!ok && !need_any_row && src.nqueries == 0)
		values_src_of(root, rels, true, &src);
	if (!ok && src.nqueries > 0)
	{
		const Query *q = src.queries[src.nqueries - 1];

		ok = sift_cte_series_nonempty(q, NIL) &&
			(need_any_row || (list_length(q->targetList) == 1 &&
							  !linitial_node(TargetEntry, q->targetList)->resjunk &&
							  series_out_non_null((const Node *) linitial_node(TargetEntry, q->targetList)->expr)));
	}
	if (!ok && bms_membership(rels) == BMS_SINGLETON)
	{
		const Index rti = bms_singleton_member(rels);
		const RelOptInfo *rel = rti < root->simple_rel_array_size ? root->simple_rel_array[rti] : NULL;
		const RangeTblEntry *rte = rel != NULL ? planner_rt_fetch(rti, root) : NULL;

		ok = rel != NULL && rel->baserestrictinfo == NIL && rte->rtekind == RTE_FUNCTION &&
			!rte->lateral && rte->securityQuals == NIL && list_length(rte->functions) == 1 &&
			sift_cte_func_series_nonempty(linitial_node(RangeTblFunction, rte->functions));
	}
	return ok;
}

bool
sift_agg_dim_expr_non_null(PlannerInfo *root, const Node *expr, Relids dim_rels)
{
	const Node *s = strip_relabel(expr);

	if (s == NULL)
		return false;
	if (IsA(s, Const))
		return !((const Const *) s)->constisnull;
	if (IsA(s, Var))
	{
		const Var  *v = (const Var *) s;

		return v->varlevelsup == 0 && v->varattno > 0 && bms_is_empty(v->varnullingrels) &&
			bms_is_member(v->varno, dim_rels);
	}
	if (IsA(s, ArrayExpr))
		return true;
	if (IsA(s, FuncExpr))
	{
		const FuncExpr *f = (const FuncExpr *) s;

		if ((f->funcid == F_TIMESTAMPTZ_DATE || f->funcid == F_TIMESTAMP_DATE ||
			 f->funcid == F_DATE_TIMESTAMPTZ || f->funcid == F_DATE_TIMESTAMP) &&
			list_length(f->args) == 1)
			return sift_agg_dim_expr_non_null(root, linitial(f->args), dim_rels);
		return !f->funcvariadic &&
			(f->funcid == F_JSONB_BUILD_ARRAY_ANY || f->funcid == F_JSON_BUILD_ARRAY_ANY ||
			 f->funcid == F_JSONB_BUILD_OBJECT_ANY || f->funcid == F_JSON_BUILD_OBJECT_ANY ||
			 (OidIsValid(sift_catalog()->json_build_object_func) &&
			  f->funcid == sift_catalog()->json_build_object_func));
	}
	return false;
}

bool
sift_agg_join_eq_builtin_nonraising(PlannerInfo *root, const RestrictInfo *ri, const OpExpr *op)
{
	Node	   *l = linitial(op->args), *r = lsecond(op->args);
	const Oid	lt = exprType(l), rt = exprType(r), fn = get_opcode(op->opno);
	Oid			lhash = InvalidOid, rhash = InvalidOid;

	if (op->opno >= FirstNormalObjectId || !OidIsValid(fn) || fn >= FirstNormalObjectId ||
		agg_planned_support_call_may_raise(root, fn, op->args, BOOLOID, op->inputcollid) ||
		agg_type_user_compared(lt) || agg_type_user_compared(rt))
		return false;
	if (OidIsValid(ri->hashjoinoperator))
	{
		const Oid	hfn = get_opcode(ri->hashjoinoperator);

		if (ri->hashjoinoperator >= FirstNormalObjectId || !OidIsValid(hfn) || hfn >= FirstNormalObjectId ||
			agg_planned_support_call_may_raise(root, hfn, op->args, BOOLOID, op->inputcollid) ||
			!get_op_hash_functions(ri->hashjoinoperator, &lhash, &rhash) ||
			lhash >= FirstNormalObjectId || rhash >= FirstNormalObjectId ||
			agg_planned_support_call_may_raise(root, lhash, list_make1(l), INT4OID, op->inputcollid) ||
			agg_planned_support_call_may_raise(root, rhash, list_make1(r), INT4OID, op->inputcollid))
			return false;
	}
	foreach_oid(opf, ri->mergeopfamilies)
		if (opf >= FirstNormalObjectId || agg_btree_pair_user_proc(opf, lt, rt) ||
			agg_btree_pair_user_proc(opf, lt, lt) || agg_btree_pair_user_proc(opf, rt, rt))
			return false;
	return true;
}

static Node *
resolve_values_col(const ValuesSrc *src, const List *row, AttrNumber attno)
{
	for (int i = 0; i < src->nqueries; i++)
	{
		const TargetEntry *te = get_tle_by_resno(src->queries[i]->targetList, attno);

		if (te == NULL || te->resjunk)
			return NULL;
		if (!IsA(te->expr, Var))
			return (Node *) te->expr;
		attno = ((const Var *) te->expr)->varattno;
	}
	return attno >= 1 && attno <= list_length(row) ? (Node *) list_nth(row, attno - 1) : NULL;
}

typedef struct SubstValuesCx
{
	const ValuesSrc *src;
	const List *row;
	bool		ok;
} SubstValuesCx;

static Node *
subst_values_vars_mutator(Node *n, SubstValuesCx *cx)
{
	if (n == NULL || !cx->ok)
		return NULL;
	if (IsA(n, Query) || IsA(n, SubLink) || IsA(n, SubPlan) || IsA(n, Param))
	{
		cx->ok = false;
		return NULL;
	}
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		Node	   *val = v->varno == cx->src->rti && v->varlevelsup == 0 ?
			resolve_values_col(cx->src, cx->row, v->varattno) : NULL;

		if (val == NULL)
		{
			cx->ok = false;
			return NULL;
		}
		return copyObject(val);
	}
	return expression_tree_mutator(n, subst_values_vars_mutator, cx);
}

static bool
fold_row_const(const ValuesSrc *src, const List *row, const Node *expr, Const **out)
{
	SubstValuesCx cx = {.src = src,.row = row,.ok = true};
	Node	   *sub = subst_values_vars_mutator(unconstify(Node *, expr), &cx);
	Node	   *folded;

	if (!cx.ok || sub == NULL || contain_var_clause(sub) || contain_volatile_functions(sub) ||
		!sift_cte_fold_consts(sub, &folded) || !IsA(folded, Const) || ((const Const *) folded)->constisnull)
		return false;
	*out = (Const *) folded;
	return true;
}

static bool
const_range_non_empty(const Const *c)
{
	TypeCacheEntry *tc;
	RangeBound	lower,
				upper;
	bool		empty = false;
	int64		lo,
				hi;

	if (c == NULL || c->constisnull || !type_is_range(c->consttype))
		return false;
	if (c->consttype != TSRANGEOID && c->consttype != TSTZRANGEOID &&
		c->consttype != DATERANGEOID && c->consttype != INT4RANGEOID && c->consttype != INT8RANGEOID)
		return !RangeIsEmpty(DatumGetRangeTypeP(c->constvalue));
	tc = lookup_type_cache(c->consttype, TYPECACHE_RANGE_INFO);
	range_deserialize(tc, DatumGetRangeTypeP(c->constvalue), &lower, &upper, &empty);
	if (empty)
		return false;
	if (c->consttype == DATERANGEOID)
	{
		lo = lower.infinite ? PG_INT64_MIN : (int64) DatumGetDateADT(lower.val);
		hi = upper.infinite ? PG_INT64_MAX : (int64) DatumGetDateADT(upper.val);
	}
	else if (c->consttype == INT4RANGEOID)
	{
		lo = lower.infinite ? PG_INT64_MIN : (int64) DatumGetInt32(lower.val);
		hi = upper.infinite ? PG_INT64_MAX : (int64) DatumGetInt32(upper.val);
	}
	else
	{
		lo = lower.infinite ? PG_INT64_MIN : DatumGetInt64(lower.val);
		hi = upper.infinite ? PG_INT64_MAX : DatumGetInt64(upper.val);
	}
	if ((!lower.infinite && !lower.inclusive &&
		 (lo == PG_INT64_MAX || ((c->consttype == TSRANGEOID || c->consttype == TSTZRANGEOID) && TIMESTAMP_IS_NOEND(lo)))) ||
		(!upper.infinite && !upper.inclusive &&
		 (hi == PG_INT64_MIN || ((c->consttype == TSRANGEOID || c->consttype == TSTZRANGEOID) && TIMESTAMP_IS_NOBEGIN(hi)))))
		return false;
	lo += !lower.infinite && !lower.inclusive;
	hi -= !upper.infinite && !upper.inclusive;
	return lo <= hi;
}

static Oid
range_ctor_of(Oid elem, Oid *range_out)
{
	switch (elem)
	{
		case DATEOID: *range_out = DATERANGEOID; return F_DATERANGE_DATE_DATE_TEXT;
		case INT4OID: *range_out = INT4RANGEOID; return F_INT4RANGE_INT4_INT4_TEXT;
		case INT8OID: *range_out = INT8RANGEOID; return F_INT8RANGE_INT8_INT8_TEXT;
		case TIMESTAMPOID: *range_out = TSRANGEOID; return F_TSRANGE_TIMESTAMP_TIMESTAMP_TEXT;
		case TIMESTAMPTZOID: *range_out = TSTZRANGEOID; return F_TSTZRANGE_TIMESTAMPTZ_TIMESTAMPTZ_TEXT;
		default: *range_out = InvalidOid; return InvalidOid;
	}
}

static bool
bounds_row_non_empty(Oid elem_type, const Const *lo, bool lo_inc, const Const *hi, bool hi_inc)
{
	const Oid	opf = lookup_type_cache(elem_type, TYPECACHE_BTREE_OPFAMILY)->btree_opf;
	const Oid	cmp_op = OidIsValid(opf) ? get_opfamily_member(opf, elem_type, elem_type,
															   (lo_inc && hi_inc) ? BTLessEqualStrategyNumber : BTLessStrategyNumber) : InvalidOid;
	OpExpr	   *cmp;
	Node	   *folded;
	Oid			range_oid;
	Oid			ctor;
	char		flags[3];
	FuncExpr   *rng_call;

	if (!OidIsValid(cmp_op))
		return false;
	cmp = (OpExpr *) make_opclause(cmp_op, BOOLOID, false, (Expr *) copyObject(unconstify(Const *, lo)),
								   (Expr *) copyObject(unconstify(Const *, hi)), InvalidOid, InvalidOid);
	set_opfuncid(cmp);
	if (!sift_cte_fold_consts((Node *) cmp, &folded) || !IsA(folded, Const) ||
		((const Const *) folded)->constisnull || !DatumGetBool(((const Const *) folded)->constvalue))
		return false;
	if (lo_inc && hi_inc)
		return true;
	ctor = range_ctor_of(elem_type, &range_oid);
	if (!OidIsValid(ctor))
		return false;
	flags[0] = lo_inc ? '[' : '(';
	flags[1] = hi_inc ? ']' : ')';
	flags[2] = '\0';
	rng_call = makeFuncExpr(ctor, range_oid,
							list_make3(copyObject(unconstify(Const *, lo)), copyObject(unconstify(Const *, hi)),
									   makeConst(TEXTOID, -1, DEFAULT_COLLATION_OID, -1, CStringGetTextDatum(flags), false, false)),
							InvalidOid, DEFAULT_COLLATION_OID, COERCE_EXPLICIT_CALL);
	return sift_cte_fold_consts((Node *) rng_call, &folded) && IsA(folded, Const) &&
		const_range_non_empty((const Const *) folded);
}

static bool
split_dim_op_args(PlannerInfo *root, const RestrictInfo *ri, Relids o_rels, const Node **dim_out, const Node **other_out)
{
	const OpExpr *op;
	Relids		lv;
	Relids		rv;
	bool		ok = false;

	if (!IsA(ri->clause, OpExpr) || list_length(((const OpExpr *) ri->clause)->args) != 2)
		return false;
	op = (const OpExpr *) ri->clause;
	lv = pull_varnos(root, linitial(op->args));
	rv = pull_varnos(root, lsecond(op->args));
	if (!bms_is_empty(lv) && bms_is_subset(lv, o_rels) && !bms_overlap(rv, o_rels))
		*dim_out = (const Node *) linitial(op->args), *other_out = (const Node *) lsecond(op->args), ok = true;
	else if (!bms_is_empty(rv) && bms_is_subset(rv, o_rels) && !bms_overlap(lv, o_rels))
		*dim_out = (const Node *) lsecond(op->args), *other_out = (const Node *) linitial(op->args), ok = true;
	bms_free(lv);
	bms_free(rv);
	return ok;
}

static bool
bare_dim_var(const Node *n, Relids o_rels)
{
	const Node *s = strip_relabel(n);

	return s != NULL && IsA(s, Var) && ((const Var *) s)->varlevelsup == 0 && bms_is_member(((const Var *) s)->varno, o_rels);
}

typedef struct JoinBoundChk
{
	const Node *fact_arg;
	const Node *dim_arg;
	bool		upper;
	bool		inc;
} JoinBoundChk;

static bool
nest_row_ok(const ValuesSrc *src, const List *row, const List *range_exprs, const JoinBoundChk *bounds, int nb)
{
	Const	   *bvals[8];

	if (!row_non_null(row))
		return false;
	foreach_ptr(Node, rexpr, range_exprs)
	{
		Const	   *c;

		if (!fold_row_const(src, row, rexpr, &c) || !const_range_non_empty(c))
			return false;
	}
	for (int i = 0; i < nb; i++)
		if (!fold_row_const(src, row, bounds[i].dim_arg, &bvals[i]))
			return false;
	for (int i = 0; i < nb; i++)
		for (int j = 0; j < nb; j++)
			if (!bounds[i].upper && bounds[j].upper && equal(bounds[i].fact_arg, bounds[j].fact_arg) &&
				!bounds_row_non_empty(exprType(bounds[i].fact_arg), bvals[i], bounds[i].inc, bvals[j], bounds[j].inc))
				return false;
	return true;
}

static bool
nest_dim_provably_non_empty(PlannerInfo *root, const NestPath *np, const ValuesSrc *src, Relids o_rels)
{
	List	   *range_exprs = NIL;
	JoinBoundChk bounds[8];
	int			nb = 0;

	foreach_node(RestrictInfo, ri, np->jpath.joinrestrictinfo)
	{
		const Node *dim_arg, *fact_arg;
		const OpExpr *op;
		Oid			ftype, opf, rng_oid;
		int			strat;

		if (!bms_overlap(ri->clause_relids, o_rels))
			continue;
		if (!split_dim_op_args(root, ri, o_rels, &dim_arg, &fact_arg))
			return false;
		op = (const OpExpr *) ri->clause;
		if (op->opno == OID_RANGE_ELEM_CONTAINED_OP || op->opno == OID_RANGE_CONTAINS_ELEM_OP)
		{
			if (!bare_dim_var(dim_arg, o_rels))
				return false;
			range_exprs = lappend(range_exprs, unconstify(Node *, dim_arg));
			continue;
		}
		ftype = exprType(fact_arg);
		opf = ftype == exprType(dim_arg) && OidIsValid(range_ctor_of(ftype, &rng_oid)) ?
			lookup_type_cache(ftype, TYPECACHE_BTREE_OPFAMILY)->btree_opf : InvalidOid;
		strat = OidIsValid(opf) ? get_op_opfamily_strategy(op->opno, opf) : 0;
		if (strat == BTLessStrategyNumber || strat == BTLessEqualStrategyNumber ||
			strat == BTGreaterStrategyNumber || strat == BTGreaterEqualStrategyNumber)
		{
			const bool	commuted = dim_arg == linitial(op->args);
			const int	s = commuted ? BTCommuteStrategyNumber(strat) : strat;

			if (nb >= 8 || contain_volatile_functions(unconstify(Node *, dim_arg)))
				return false;
			bounds[nb++] = (JoinBoundChk) {
				.fact_arg = fact_arg,
				.dim_arg = dim_arg,
				.upper = s == BTLessStrategyNumber || s == BTLessEqualStrategyNumber,
				.inc = s == BTLessEqualStrategyNumber || s == BTGreaterEqualStrategyNumber
			};
		}
		else if (!bare_dim_var(dim_arg, o_rels))
			return false;
	}
	if (range_exprs == NIL && nb == 0)
		return true;
	foreach_ptr(List, row, src->values_lists)
		if (nest_row_ok(src, row, range_exprs, bounds, nb))
			return true;
	return false;
}

bool
sift_agg_join_dim_provably_non_empty(PlannerInfo *root, const JoinPath *jp, Relids o_rels)
{
	ValuesSrc	src = {0};

	if (!values_src_of(root, o_rels, false, &src))
		return false;
	if (IsA(jp, HashPath) || IsA(jp, MergePath))
	{
		const List *clauses = IsA(jp, HashPath) ? ((const HashPath *) jp)->path_hashclauses : ((const MergePath *) jp)->path_mergeclauses;

		if (clauses == NIL)
			return false;
		foreach_node(RestrictInfo, ri, clauses)
		{
			const Node *dim_arg, *other_arg;

			if (!split_dim_op_args(root, ri, o_rels, &dim_arg, &other_arg) || !bare_dim_var(dim_arg, o_rels))
				return false;
		}
		return true;
	}
	return IsA(jp, NestPath) && nest_dim_provably_non_empty(root, (const NestPath *) jp, &src, o_rels);
}

bool
sift_agg_shape_dim_provably_non_empty(PlannerInfo *root, const SiftAggJoinDim *jd)
{
	ValuesSrc	src = {0};

	if (!values_src_of(root, jd->rels, false, &src))
		return false;
	if (!sift_star_period(jd->mode))
	{
		for (int k = 0; k < jd->nkeys; k++)
			if (!jd->null_safe[k] && (jd->kexpr[k] != NULL || jd->key[k] == NULL))
				return false;
		return true;
	}
	foreach_ptr(List, row, src.values_lists)
	{
		const Node *expr = jd->kexpr[0] != NULL ? jd->kexpr[0] : (const Node *) jd->key[0];
		Const	   *c;

		if (row_non_null(row) && expr != NULL && fold_row_const(&src, row, expr, &c) && const_range_non_empty(c))
			return true;
	}
	return false;
}

static bool
quiet_guard_dim(PlannerInfo *root, const SiftAggGuardDim *dims, int nd, int nmain, Relids dim_rels,
				Path *p, bool need_any_row, int *guard_out, bool *non_empty_out)
{
	Path	   *cur = p;
	Path	   *in;
	Relids		rels;

	if (p == NULL)
		return false;
	while ((in = whole_input(cur)) != NULL)
	{
		if (cur->param_info != NULL)
			return false;
		cur = in;
	}
	if (cur->param_info != NULL || !scan_path(cur))
		return false;
	rels = rels_of(p);
	for (int g = 0; g < nmain && g < nd; g++)
	{
		if (bms_equal(rels, dims[g].rels) && !bms_equal(rels, dim_rels) &&
			sift_star_emptied_by_dim(dims[g].mode) && !dims[g].has_on &&
			!sift_agg_join_dim_quals_raise(root, dims[g].rels))
		{
			bool		keys_var = need_any_row || !sift_star_period(dims[g].mode);

			if (!need_any_row)
				for (int k = 0; keys_var && k < dims[g].nkeys; k++)
					if (!((dims[g].null_safe >> k) & 1))
					{
						const Node *karg = strip_relabel(dims[g].keys[k]);

						keys_var = karg != NULL && IsA(karg, Var);
					}
			*guard_out = g;
			*non_empty_out = keys_var && sift_agg_dim_provably_non_empty(root, dims[g].rels, need_any_row);
			bms_free(rels);
			return true;
		}
	}
	bms_free(rels);
	return false;
}

static bool
strict_clauses_cover_dim(PlannerInfo *root, const SiftAggGuardDim *gd, const List *clauses, bool hash)
{
	uint32		required = 0;
	uint32		covered = 0;

	if (sift_star_period(gd->mode) || gd->nkeys <= 0 || clauses == NIL)
		return false;
	for (int k = 0; k < gd->nkeys; k++)
		if (!((gd->null_safe >> k) & 1))
			required |= UINT32_C(1) << k;
	if (required == 0)
		return false;
	foreach_node(RestrictInfo, ri, clauses)
	{
		const OpExpr *op;
		Relids		lv;
		Relids		rv;
		const Node *dim_arg;
		bool		matched = false;

		if (!IsA(ri->clause, OpExpr))
			return false;
		op = (const OpExpr *) ri->clause;
		if (list_length(op->args) != 2)
			return false;
		if (hash ? (!OidIsValid(ri->hashjoinoperator) || !op_strict(ri->hashjoinoperator))
			: (ri->mergeopfamilies == NIL || !op_strict(op->opno)))
			return false;
		lv = pull_varnos(root, linitial(op->args));
		rv = pull_varnos(root, lsecond(op->args));
		if (!bms_is_empty(lv) && bms_is_subset(lv, gd->rels) && !bms_overlap(rv, gd->rels))
			dim_arg = (const Node *) linitial(op->args);
		else if (!bms_is_empty(rv) && bms_is_subset(rv, gd->rels) && !bms_overlap(lv, gd->rels))
			dim_arg = (const Node *) lsecond(op->args);
		else
		{
			bms_free(lv);
			bms_free(rv);
			return false;
		}
		bms_free(lv);
		bms_free(rv);
		dim_arg = strip_relabel(dim_arg);
		for (int k = 0; k < gd->nkeys; k++)
			if (!((gd->null_safe >> k) & 1) && gd->keys[k] != NULL && equal(dim_arg, strip_relabel(gd->keys[k])))
			{
				covered |= UINT32_C(1) << k;
				matched = true;
			}
		if (!matched)
			return false;
	}
	return (covered & required) == required;
}

static bool
path_dim_guards(PlannerInfo *root, Path *p, Relids dim_rels, bool need_block,
				const SiftAggGuardDim *dims, int nd, int nmain, uint32 *guards, uint32 *any_row_guards)
{
	Path	   *in;

	if (p == NULL || p->param_info != NULL)
		return false;
	if ((in = whole_input(p)) != NULL)
		return path_dim_guards(root, in, dim_rels, sift_agg_join_whole_input_block(root, p, need_block),
							   dims, nd, nmain, guards, any_row_guards);
	if (scan_path(p))
	{
		Relids		rels = rels_of(p);
		const bool	ok = bms_equal(rels, dim_rels) && (!need_block || sift_agg_join_subquery_blocking(root, p));

		bms_free(rels);
		*guards = 0;
		*any_row_guards = 0;
		return ok;
	}
	if (IsA(p, NestPath))
	{
		const JoinPath *jp = (const JoinPath *) p;
		int			g;
		bool		non_empty;

		if (path_dim_guards(root, jp->outerjoinpath, dim_rels,
							need_block || sift_agg_join_path_raises(root, jp->innerjoinpath, jp->joinrestrictinfo),
							dims, nd, nmain, guards, any_row_guards))
			return true;
		if (!keeps_side(jp->jointype, false) &&
			quiet_guard_dim(root, dims, nd, nmain, dim_rels, jp->outerjoinpath, true, &g, &non_empty))
		{
			const bool	inner_block = need_block || jp->jointype == JOIN_SEMI || jp->jointype == JOIN_ANTI ||
				jp->inner_unique || agg_planned_rinfos_may_raise(root, jp->joinrestrictinfo);

			if (path_dim_guards(root, jp->innerjoinpath, dim_rels, inner_block, dims, nd, nmain, guards, any_row_guards))
			{
				if (!non_empty)
				{
					*guards |= UINT32_C(1) << g;
					*any_row_guards |= UINT32_C(1) << g;
				}
				return true;
			}
		}
		return false;
	}
	if (IsA(p, HashPath))
	{
		const HashPath *hp = (const HashPath *) p;
		const JoinType jt = hp->jpath.jointype;
		int			g;
		bool		non_empty;

		if (!hash_outer_first(hp))
		{
			if (path_dim_guards(root, hp->jpath.innerjoinpath, dim_rels, false, dims, nd, nmain, guards, any_row_guards))
				return true;
			if (!keeps_side(jt, true) &&
				quiet_guard_dim(root, dims, nd, nmain, dim_rels, hp->jpath.innerjoinpath, false, &g, &non_empty) &&
				strict_clauses_cover_dim(root, &dims[g], hp->path_hashclauses, true) &&
				path_dim_guards(root, hp->jpath.outerjoinpath, dim_rels,
								need_block || agg_planned_rinfos_may_raise(root, hp->jpath.joinrestrictinfo),
								dims, nd, nmain, guards, any_row_guards))
			{
				if (!non_empty)
					*guards |= UINT32_C(1) << g;
				return true;
			}
			return false;
		}
		if (path_dim_guards(root, hp->jpath.outerjoinpath, dim_rels,
							!keeps_side(jt, true) || need_block ||
							sift_agg_join_path_raises(root, hp->jpath.innerjoinpath, hp->jpath.joinrestrictinfo),
							dims, nd, nmain, guards, any_row_guards))
			return true;
		if (quiet_guard_dim(root, dims, nd, nmain, dim_rels, hp->jpath.outerjoinpath, true, &g, &non_empty) &&
			path_dim_guards(root, hp->jpath.innerjoinpath, dim_rels, false, dims, nd, nmain, guards, any_row_guards))
		{
			if (!non_empty)
			{
				*guards |= UINT32_C(1) << g;
				*any_row_guards |= UINT32_C(1) << g;
			}
			return true;
		}
		return false;
	}
	if (IsA(p, MergePath))
	{
		const MergePath *mp = (const MergePath *) p;
		const JoinType jt = mp->jpath.jointype;
		int			g;
		bool		non_empty;

		if (merge_sorts_outer(mp) &&
			path_dim_guards(root, mp->jpath.outerjoinpath, dim_rels, false, dims, nd, nmain, guards, any_row_guards))
			return true;
		if (!keeps_side(jt, false) && mp->path_mergeclauses != NIL &&
			quiet_guard_dim(root, dims, nd, nmain, dim_rels, mp->jpath.outerjoinpath, false, &g, &non_empty) &&
			strict_clauses_cover_dim(root, &dims[g], mp->path_mergeclauses, false) &&
			path_dim_guards(root, mp->jpath.innerjoinpath, dim_rels, mp->innersortkeys == NIL, dims, nd, nmain, guards, any_row_guards))
		{
			if (!non_empty)
				*guards |= UINT32_C(1) << g;
			return true;
		}
		return false;
	}
	return false;
}

bool
sift_agg_join_dim_guards(PlannerInfo *root, RelOptInfo *out, Relids dim_rels, const SiftAggGuardDim *dims, int nd, int nmain,
						 uint32 *guards, uint32 *any_row_guards)
{
	List	   *paths = sift_agg_join_guard_paths(root, out);
	const bool	need_block = sift_agg_join_need_block(root);
	bool		first = true;
	uint32		g0 = 0,
				a0 = 0;

	*guards = 0;
	*any_row_guards = 0;
	if (paths == NIL || bms_membership(dim_rels) != BMS_SINGLETON)
		return false;
	foreach_ptr(Path, p, paths)
	{
		uint32		g = 0,
					a = 0;

		if (!path_dim_guards(root, p, dim_rels, need_block, dims, nd, nmain, &g, &a))
			return false;
		if (first)
		{
			g0 = g;
			a0 = a;
			first = false;
		}
		else if (g != g0 || a != a0)
			return false;
	}
	if (g0 != 0)
		for (int j = 0; j < nd; j++)
			if (sift_star_preserves_dim(dims[j].mode))
				return false;
	*guards = g0;
	*any_row_guards = a0;
	return true;
}

static void
fill_guard_dim(SiftAggGuardDim *gd, const SiftAggJoinDim *jd)
{
	*gd = (SiftAggGuardDim) {
		.rels = jd->rels,
		.mode = jd->mode,
		.has_on = jd->on != NIL || jd->lateral,
		.nkeys = sift_star_period(jd->mode) ? 0 : jd->nkeys
	};
	for (int k = 0; k < gd->nkeys; k++)
	{
		gd->keys[k] = jd->kexpr[k] != NULL ? jd->kexpr[k] : (const Node *) jd->key[k];
		if (jd->null_safe[k])
			gd->null_safe |= UINT32_C(1) << k;
	}
}

bool
sift_agg_join_strict_clauses_cover(PlannerInfo *root, const SiftAggJoinDim *jd, const List *clauses, bool hash)
{
	SiftAggGuardDim gd;

	fill_guard_dim(&gd, jd);
	return strict_clauses_cover_dim(root, &gd, clauses, hash);
}

bool
sift_agg_join_shape_dim_guards(PlannerInfo *root, RelOptInfo *out, const SiftAggJoinShape *sh, int d, uint32 *guards, uint32 *any_row_guards)
{
	SiftAggGuardDim dims[SIFT_STAR_MAX_DIMS];
	const int	nmain = (sh->semi || sh->test_dims != NIL) ? sh->nmain : sh->nd;

	for (int i = 0; i < sh->nd; i++)
		fill_guard_dim(&dims[i], &sh->dim[i]);
	return sift_agg_join_dim_guards(root, out, sh->dim[d].rels, dims, sh->nd, nmain, guards, any_row_guards);
}
