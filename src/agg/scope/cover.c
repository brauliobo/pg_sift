/*
 * agg/scope/cover.c - scope recognition and costing helpers:
 *   1. Nested IN / JOIN_SEMI in the indirect arm of a two-path UNION (direct UNION indirect).
 *   2. Materialized CTE wrapping a unique dimension table filtered by a scope membership subquery,
 *      proven at execution time to equal the live scope member set.
 *   3. Literal/parameter member-array filter (fact.member = ANY(array)) proven to cover all live
 *      members of the bound scope key.
 *   4. Plan-time Top-N window reach check so older-window ring misses choose an ordered scan directly.
 */
/* check-memory: allow-allocs planner-context lists and key arrays of one statement */
#include "postgres.h"

#include "access/relation.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_type_d.h"
#include "common/int.h"
#include "datatype/timestamp.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/prep.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/date.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"

#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "agg/scope/route.h"
#include "agg/scope/scope.h"
#include "core/compat.h"
#include "core/int_key.h"

static bool
is_int_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

static bool
is_var_att(const Node *n, int varno, AttrNumber attno)
{
	n = sift_agg_strip_relabel((Node *) n);
	return n != NULL && IsA(n, Var) && ((const Var *) n)->varno == varno &&
		((const Var *) n)->varattno == attno && ((const Var *) n)->varlevelsup == 0;
}

static bool
is_not_null(const Node *c, int varno, AttrNumber attno)
{
	return IsA(c, NullTest) && ((const NullTest *) c)->nulltesttype == IS_NOT_NULL &&
		!((const NullTest *) c)->argisrow && is_var_att((const Node *) ((const NullTest *) c)->arg, varno, attno);
}

static bool
is_int_eq_op(const OpExpr *op)
{
	const Oid	l = list_length(op->args) == 2 ? exprType(linitial(op->args)) : InvalidOid;
	const Oid	r = list_length(op->args) == 2 ? exprType(lsecond(op->args)) : InvalidOid;
	const TypeCacheEntry *tc;

	if (!is_int_type(l) || !is_int_type(r))
		return false;
	tc = lookup_type_cache(l, TYPECACHE_BTREE_OPFAMILY);
	return OidIsValid(tc->btree_opf) && get_op_opfamily_strategy(op->opno, tc->btree_opf) == BTEqualStrategyNumber;
}

static bool
plain_rel_rte(const Query *q, int rtindex, Oid expected_rel)
{
	const RangeTblEntry *rte = rt_fetch(rtindex, q->rtable);

	return rte->rtekind == RTE_RELATION && rte->relkind == RELKIND_RELATION &&
		(!OidIsValid(expected_rel) || rte->relid == expected_rel) &&
		rte->tablesample == NULL && rte->securityQuals == NIL &&
		!(rte->inh && has_subclass(rte->relid)) && !agg_relid_has_rls(rte->relid);
}

static bool
plain_select_shape(const Query *q)
{
	foreach_node(TargetEntry, te, q->targetList)
		if (te->resjunk)
			return false;
	return q->commandType == CMD_SELECT && !q->hasAggs && !q->hasWindowFuncs && !q->hasTargetSRFs &&
		!q->hasRowSecurity && q->groupClause == NIL && q->sortClause == NIL && q->limitCount == NULL &&
		q->limitOffset == NULL && q->cteList == NIL && q->rowMarks == NIL && q->havingQual == NULL &&
		q->distinctClause == NIL && q->setOperations == NULL;
}

typedef struct CoverFlatten
{
	bool		allow_semi;
	int		   *semi_rhs;
} CoverFlatten;

static bool flatten_tree(Node *n, bool allow_semi, List **rtis, List **quals, int *semi_rhs);

static bool
cover_join(const JoinExpr *j, List **rtis, List **quals, void *arg)
{
	const CoverFlatten *c = arg;
	List	   *rhs_rtis = NIL;

	if (j->alias != NULL)
		return false;
	if (j->jointype == JOIN_INNER)
	{
		*quals = list_concat(*quals, sift_agg_scope_quals(j->quals));
		return flatten_tree(j->larg, c->allow_semi, rtis, quals, c->semi_rhs) &&
			flatten_tree(j->rarg, c->allow_semi, rtis, quals, c->semi_rhs);
	}
	if (!c->allow_semi || j->jointype != JOIN_SEMI || *c->semi_rhs != 0)
		return false;
	*quals = list_concat(*quals, sift_agg_scope_quals(j->quals));
	if (!flatten_tree(j->larg, false, rtis, quals, c->semi_rhs) ||
		!flatten_tree(j->rarg, false, &rhs_rtis, quals, c->semi_rhs) || list_length(rhs_rtis) != 1)
		return false;
	*c->semi_rhs = linitial_int(rhs_rtis);
	*rtis = list_concat(*rtis, rhs_rtis);
	return true;
}

static bool
flatten_tree(Node *n, bool allow_semi, List **rtis, List **quals, int *semi_rhs)
{
	CoverFlatten c = {allow_semi, semi_rhs};

	return sift_agg_scope_flatten(n, rtis, quals, cover_join, &c);
}

static bool
only_varno(const Node *c, int varno)
{
	Bitmapset  *v = pull_varnos(NULL, (Node *) c);
	const bool	ok = bms_is_member(varno, v) && bms_num_members(v) == 1;

	bms_free(v);
	return ok;
}

static List *
strip_pred_nn(List *pred, int varno, AttrNumber a1, AttrNumber a2)
{
	List	   *out = NIL;

	foreach_ptr(Node, c, pred)
		if (!((a1 != InvalidAttrNumber && is_not_null(c, varno, a1)) ||
			  (a2 != InvalidAttrNumber && is_not_null(c, varno, a2))))
			out = lappend(out, c);
	return out;
}

static bool
pred_exact(List *pred, List *clauses, int varno, AttrNumber nn1, AttrNumber nn2)
{
	List	   *p = strip_pred_nn(copyObject(pred), 1, nn1, nn2);

	ChangeVarNodes((Node *) p, 1, varno, 0);
	foreach_ptr(Node, c, clauses)
		if (p == NIL || !predicate_implied_by(list_make1(c), p, false))
			return false;
	if (p != NIL && (clauses == NIL || !predicate_implied_by(p, clauses, false)))
		return false;
	return true;
}

static bool
check_sublink_eq(const Node *testexpr, int outer_rti, AttrNumber outer_att, int paramid)
{
	const OpExpr *op = testexpr != NULL && IsA(testexpr, OpExpr) ? (const OpExpr *) testexpr : NULL;
	const Node *l,
			   *r;
	const Param *p;

	if (op == NULL || !is_int_eq_op(op))
		return false;
	l = sift_agg_strip_relabel(linitial(op->args));
	r = sift_agg_strip_relabel(lsecond(op->args));
	if (is_var_att(l, outer_rti, outer_att) && r != NULL && IsA(r, Param))
		p = (const Param *) r;
	else if (is_var_att(r, outer_rti, outer_att) && l != NULL && IsA(l, Param))
		p = (const Param *) l;
	else
		return false;
	return p->paramkind == PARAM_SUBLINK && p->paramid == paramid;
}

/*
 * Match the indirect arm of a two-path UNION written with nested IN (either unpulled ANY_SUBLINK
 * or pulled-up JOIN_SEMI):
 *   SELECT m.via_member FROM via_rel m WHERE <via_pred> AND m.via_join IN (
 *     SELECT g.member FROM rel g WHERE <pred> AND g.key = K)
 */
bool
sift_agg_scope_nested_arm(const Query *b, const SiftScopeLeg *leg, Expr **key, const char **why)
{
	List	   *rtis = NIL,
			   *quals = NIL,
			   *on_via = NIL,
			   *on_group = NIL;
	int			semi_rhs = 0,
				m = 0,
				g = 0;
	const TargetEntry *te;
	Expr	   *kexpr = NULL;
	Node	   *kclause = NULL;

	if (!plain_select_shape(b) || list_length(b->targetList) != 1)
		return false;
	if (!flatten_tree((Node *) b->jointree, true, &rtis, &quals, &semi_rhs))
		return false;
	te = linitial_node(TargetEntry, b->targetList);
	if (semi_rhs != 0)
	{
		bool		joined = false;

		if (list_length(rtis) != 2)
			return false;
		g = semi_rhs;
		m = linitial_int(rtis) == g ? lsecond_int(rtis) : linitial_int(rtis);
		if (!plain_rel_rte(b, m, leg->via_rel) || !plain_rel_rte(b, g, leg->rel) ||
			!is_var_att((const Node *) te->expr, m, leg->via_member))
			return false;
		foreach_ptr(Node, q, quals)
		{
			const OpExpr *op = IsA(q, OpExpr) ? (const OpExpr *) q : NULL;

			if (IsA(q, SubLink) || contain_subplans(q))
				return false;
			if (op != NULL && is_int_eq_op(op) &&
				((is_var_att(linitial(op->args), g, leg->member) && is_var_att(lsecond(op->args), m, leg->via_join)) ||
				 (is_var_att(linitial(op->args), m, leg->via_join) && is_var_att(lsecond(op->args), g, leg->member))))
				joined = true;
			else if (is_not_null(q, g, leg->member) || is_not_null(q, m, leg->via_join) || is_not_null(q, m, leg->via_member))
				continue;
			else if (only_varno(q, m))
				on_via = lappend(on_via, q);
			else if (only_varno(q, g))
				on_group = lappend(on_group, q);
			else
				return false;
		}
		if (!joined)
			return false;
	}
	else
	{
		const SubLink *sl = NULL;
		const Query *sub;
		List	   *sub_rtis = NIL,
				   *sub_quals = NIL;
		int			sub_semi = 0;
		const TargetEntry *ste;

		if (list_length(rtis) != 1)
			return false;
		m = linitial_int(rtis);
		if (!plain_rel_rte(b, m, leg->via_rel) || !is_var_att((const Node *) te->expr, m, leg->via_member))
			return false;
		foreach_ptr(Node, q, quals)
		{
			if (IsA(q, SubLink))
			{
				if (sl != NULL)
					return false;
				sl = (const SubLink *) q;
			}
			else if (is_not_null(q, m, leg->via_join) || is_not_null(q, m, leg->via_member))
				continue;
			else if (only_varno(q, m) && !contain_subplans(q))
				on_via = lappend(on_via, q);
			else
				return false;
		}
		if (sl == NULL || sl->subLinkType != ANY_SUBLINK || sl->subselect == NULL || !IsA(sl->subselect, Query))
			return false;
		sub = (const Query *) sl->subselect;
		if (!plain_select_shape(sub) || sub->hasSubLinks || list_length(sub->targetList) != 1 ||
			contain_vars_of_level((Node *) sub, 1))
			return false;
		if (!flatten_tree((Node *) sub->jointree, false, &sub_rtis, &sub_quals, &sub_semi) || list_length(sub_rtis) != 1)
			return false;
		g = linitial_int(sub_rtis);
		ste = linitial_node(TargetEntry, sub->targetList);
		if (!plain_rel_rte(sub, g, leg->rel) || !is_var_att((const Node *) ste->expr, g, leg->member) ||
			!check_sublink_eq(sl->testexpr, m, leg->via_join, ste->resno))
			return false;
		foreach_ptr(Node, q, sub_quals)
			if (!is_not_null(q, g, leg->member))
				on_group = lappend(on_group, q);
	}
	{
		List	   *group_rest = NIL;

		foreach_ptr(Node, q, on_group)
		{
			Expr	   *k;

			if (sift_agg_scope_key_clause(q, g, leg->key, &k))
			{
				if (kexpr != NULL && equal(q, kclause))
					continue;
				if (kexpr != NULL)
					return false;
				kexpr = k;
				kclause = q;
			}
			else
				group_rest = lappend(group_rest, q);
		}
		if (kexpr == NULL)
			return false;
		if (!pred_exact(leg->pred, group_rest, g, leg->member, InvalidAttrNumber) ||
			!pred_exact(leg->via_pred, on_via, m, leg->via_join, leg->via_member))
			return false;
	}
	*key = kexpr;
	if (why != NULL)
		*why = NULL;
	return true;
}

static bool
table_col_is_unique(Oid relid, AttrNumber attno)
{
	Relation	rel = table_open(relid, AccessShareLock);
	bool		found = false;

	foreach_oid(ixoid, RelationGetIndexList(rel))
	{
		HeapTuple	tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(ixoid));

		if (!HeapTupleIsValid(tup))
			continue;
		{
			const Form_pg_index ix = (Form_pg_index) GETSTRUCT(tup);

			if (ix->indisvalid && ix->indislive && ix->indisunique && ix->indimmediate &&
				ix->indnkeyatts == 1 && ix->indkey.values[0] == attno &&
				heap_attisnull(tup, Anum_pg_index_indpred, NULL))
				found = true;
		}
		ReleaseSysCache(tup);
		if (found)
			break;
	}
	table_close(rel, NoLock);
	return found;
}

/*
 * Match a materialized CTE wrapping a unique dimension table filtered by a scope membership
 * subquery:
 *   WITH d AS MATERIALIZED (SELECT ... FROM dim WHERE dim.member IN (<scope_subquery>))
 *   SELECT ... FROM facts JOIN d USING(member) ...
 * Returns true with *matched_out set to the canonical one-path scope query, and sets
 * p->pairs_member_att, p->member_cover_path, and p->spec.has_member_rel.
 */
bool
sift_agg_scope_match_mat_cte(ScopePlan *p, const SiftScopeLeg *legs, int nlegs, Query **matched_out)
{
	const RangeTblEntry *rte;
	const Query *d = p->pairs_raw;
	List	   *rtis = NIL,
			   *quals = NIL;
	int			semi_rhs = 0,
				dim_rti;
	Oid			dim_oid;
	const SubLink *sl = NULL;
	const Query *sub;
	const OpExpr *op;
	const Node *l,
			   *r;
	const Var  *dim_var;
	AttrNumber	dim_att,
				d_att = InvalidAttrNumber;
	Query	   *matched = NULL;

	if (p->route || p->spec.topk || p->spec.scan || p->outer || p->pairs == NULL || d == NULL ||
		p->pairs->baserestrictinfo != NIL || p->pairs->cheapest_total_path == NULL)
		return false;
	rte = planner_rt_fetch(p->pairs->relid, p->root);
	if (rte->rtekind != RTE_CTE || rte->self_reference || rte->ctelevelsup != 0)
		return false;
	if (!plain_select_shape(d) || agg_query_reads_rls(d))
		return false;
	if (!flatten_tree((Node *) d->jointree, false, &rtis, &quals, &semi_rhs) || list_length(rtis) != 1)
		return false;
	dim_rti = linitial_int(rtis);
	if (!plain_rel_rte(d, dim_rti, InvalidOid))
		return false;
	dim_oid = rt_fetch(dim_rti, d->rtable)->relid;
	foreach_ptr(Node, q, quals)
	{
		if (IsA(q, SubLink))
		{
			if (sl != NULL)
				return false;
			sl = (const SubLink *) q;
		}
		else if (IsA(q, NullTest) && ((const NullTest *) q)->nulltesttype == IS_NOT_NULL && !((const NullTest *) q)->argisrow)
			continue;
		else
			return false;
	}
	if (sl == NULL || sl->subLinkType != ANY_SUBLINK || sl->subselect == NULL || !IsA(sl->subselect, Query) ||
		sl->testexpr == NULL || !IsA(sl->testexpr, OpExpr))
		return false;
	op = (const OpExpr *) sl->testexpr;
	if (!is_int_eq_op(op))
		return false;
	l = sift_agg_strip_relabel(linitial(op->args));
	r = sift_agg_strip_relabel(lsecond(op->args));
	if (l != NULL && IsA(l, Var) && r != NULL && IsA(r, Param) && ((const Param *) r)->paramkind == PARAM_SUBLINK)
		dim_var = (const Var *) l;
	else if (r != NULL && IsA(r, Var) && l != NULL && IsA(l, Param) && ((const Param *) l)->paramkind == PARAM_SUBLINK)
		dim_var = (const Var *) r;
	else
		return false;
	if (dim_var->varno != dim_rti || dim_var->varlevelsup != 0 || dim_var->varattno <= 0)
		return false;
	dim_att = dim_var->varattno;
	foreach_ptr(Node, q, quals)
		if (IsA(q, NullTest) && !is_not_null(q, dim_rti, dim_att))
			return false;
	if (!table_col_is_unique(dim_oid, dim_att))
		return false;
	foreach_node(TargetEntry, te, d->targetList)
		if (!te->resjunk && is_var_att((const Node *) te->expr, dim_rti, dim_att))
		{
			d_att = te->resno;
			break;
		}
	if (d_att == InvalidAttrNumber)
		return false;
	sub = (const Query *) sl->subselect;
	if (contain_vars_of_level((Node *) sub, 1) || sub->hasRowSecurity || agg_query_reads_rls(sub))
		return false;
	if (nlegs == 1)
	{
		List	   *sub_rtis = NIL,
				   *sub_quals = NIL;
		int			sub_semi = 0;
		const TargetEntry *ste;

		if (!plain_select_shape(sub) || sub->hasSubLinks || list_length(sub->targetList) != 1)
			return false;
		if (!flatten_tree((Node *) sub->jointree, false, &sub_rtis, &sub_quals, &sub_semi) || list_length(sub_rtis) != 1)
			return false;
		ste = linitial_node(TargetEntry, sub->targetList);
		if (!plain_rel_rte(sub, linitial_int(sub_rtis), legs[0].rel) ||
			!is_var_att((const Node *) ste->expr, linitial_int(sub_rtis), legs[0].member))
			return false;
		matched = (Query *) sub;
	}
	else if (nlegs == 2)
	{
		const char *why = NULL;

		matched = sift_agg_scope_match_two_paths(sub, legs, true, &why);
		if (matched == NULL)
			return false;
	}
	else
		return false;
	{
		Var		   *mv = makeVar(p->pairs->relid, d_att, dim_var->vartype, dim_var->vartypmod, dim_var->varcollid, 0);
		PathTarget *pt = create_empty_pathtarget();

		add_column_to_pathtarget(pt, (Expr *) mv, 0);
		set_pathtarget_cost_width(p->root, pt);
		p->member_cover_path = (Path *) create_projection_path(p->root, p->pairs, p->pairs->cheapest_total_path, pt);
		p->pairs_member_att = d_att;
		p->spec.has_member_rel = true;
		p->once = true;
		*matched_out = matched;
	}
	return true;
}

/*
 * Match a literal/parameter array filter on the fact's scope member column:
 *   fact.member = ANY (array_expr)
 * For constant arrays and a constant bound scope key, pre-check coverage at plan time so strict
 * subsets and disjoint lists keep their direct scan plans without opening the summary.
 */
bool
sift_agg_scope_compile_member_cover(ScopePlan *p, Expr *clause)
{
	const ScalarArrayOpExpr *sa = IsA(clause, ScalarArrayOpExpr) ? (const ScalarArrayOpExpr *) clause : NULL;
	const Node *lhs;
	Expr	   *rhs;
	Oid			elem_type;

	if (sa == NULL || !sa->useOr || list_length(sa->args) != 2 ||
		p->spec.topk || p->spec.scan || p->spec.by_key || p->spec.by_member ||
		!p->spec.key_given || p->spec.key_array || p->member_cover_expr != NULL || p->spec.has_member_rel)
		return false;
	lhs = sift_agg_strip_relabel(linitial(sa->args));
	rhs = lsecond(sa->args);
	if (lhs == NULL || !IsA(lhs, Var) || sift_agg_scope_index_col(p, (const Var *) lhs) != p->layout.member_col)
		return false;
	if (!is_int_type(exprType((Node *) lhs)) ||
		get_op_opfamily_strategy(sa->opno, sift_agg_scope_opfamily(p, p->layout.member_col)) != BTEqualStrategyNumber)
		return false;
	elem_type = get_element_type(exprType((Node *) rhs));
	if (!is_int_type(elem_type) || contain_var_clause((Node *) rhs) ||
		contain_volatile_functions((Node *) rhs) || contain_subplans((Node *) rhs))
		return false;
	if (IsA(rhs, Const))
	{
		const Const *rc = (const Const *) rhs;
		int64		stack[64],
				   *vals = NULL;
		int			nvals;

		if (rc->constisnull)
			return false;
		nvals = sift_agg_route_keys(rc->consttype, rc->constvalue, stack, lengthof(stack), &vals);
		if (nvals <= 0)
			return false;
		if (p->key_expr != NULL && IsA(p->key_expr, Const) && !((const Const *) p->key_expr)->constisnull &&
			is_int_type(((const Const *) p->key_expr)->consttype) && p->scope->members_covered != NULL)
		{
			const Const *kc = (const Const *) p->key_expr;
			const int64 key = sift_int_key(kc->consttype, kc->constvalue);
			const bool	ok = p->scope->members_covered(p->spec.relid, p->spec.summary_oid, p->spec.ord, key, vals, nvals);

			if (vals != stack)
				pfree(vals);
			if (!ok)
				return false;
		}
		else if (vals != stack)
			pfree(vals);
	}
	p->member_cover_expr = rhs;
	p->spec.has_member_cover = true;
	return true;
}

static bool
const_hi_micros(Oid coltype, const Const *c, int strat, int64 *hi_out)
{
	int64		hi_excl;

	if (c->constisnull)
		return false;
	strat &= ~SCOPE_BOUND_UTC_ONLY;
	if (coltype == DATEOID && c->consttype == DATEOID)
	{
		const DateADT d = DatumGetDateADT(c->constvalue);

		if (d == DATEVAL_NOBEGIN || d == DATEVAL_NOEND)
			return false;
		if (pg_mul_s64_overflow((int64) d + (strat == BTLessEqualStrategyNumber), USECS_PER_DAY, &hi_excl))
			return false;
		*hi_out = hi_excl - 1;
		return true;
	}
	if ((coltype == TIMESTAMPOID && c->consttype == TIMESTAMPOID) ||
		(coltype == TIMESTAMPTZOID && c->consttype == TIMESTAMPTZOID))
	{
		const int64 t = DatumGetInt64(c->constvalue);

		if (t == DT_NOBEGIN || t == DT_NOEND)
			return false;
		hi_excl = t + (strat == BTLessEqualStrategyNumber);
		*hi_out = hi_excl - 1;
		return true;
	}
	return false;
}

/*
 * Check at plan time whether a ranged Top-N query's upper time bound is within the reach of the
 * scope summary's ring/window scan. Returns false when the summary proves the window will miss
 * and fall back to the child plan, so the planner picks an ordered scan directly.
 */
bool
sift_agg_scope_topk_in_reach(const ScopePlan *p)
{
	int64		hi = PG_INT64_MAX;
	bool		have_hi = false;
	int64		stack[64],
			   *keys = NULL;
	int			nkeys,
				want;
	bool		ok;

	if (!p->spec.ranged || p->spec.nhi <= 0 || p->scope->topk_window_in_reach == NULL ||
		p->key_expr == NULL || !IsA(p->key_expr, Const) || ((const Const *) p->key_expr)->constisnull)
		return true;
	for (int i = 0; i < p->spec.nhi; i++)
	{
		const Node *e = list_nth(p->hi_exprs, i);
		int64		b;

		if (IsA(e, Const) && const_hi_micros(p->spec.time_type, (const Const *) e, p->spec.bound_strat[p->spec.nlo + i], &b))
		{
			if (!have_hi || b < hi)
				hi = b;
			have_hi = true;
		}
	}
	if (!have_hi)
		return true;
	nkeys = sift_agg_route_keys(((const Const *) p->key_expr)->consttype, ((const Const *) p->key_expr)->constvalue,
								stack, lengthof(stack), &keys);
	if (nkeys <= 0)
		return true;
	want = Max(p->spec.limit, 1) + Max(p->spec.offset, 0);
	ok = p->scope->topk_window_in_reach(p->spec.relid, p->spec.summary_oid, p->spec.ord, keys, nkeys, hi, want);
	if (keys != stack)
		pfree(keys);
	return ok;
}

bool
sift_agg_scope_key_state(const ScopePlan *p, bool *published, int *dirty_members, double *dirty_lookup_pages)
{
	int64		stack[64],
			   *keys = NULL;
	int			nkeys;
	bool		ok;

	if (p->summary_index == NULL || !p->spec.key_given || p->key_expr == NULL || !IsA(p->key_expr, Const) ||
		((const Const *) p->key_expr)->constisnull || p->scope->key_summary_state == NULL)
		return false;
	nkeys = sift_agg_route_keys(((const Const *) p->key_expr)->consttype, ((const Const *) p->key_expr)->constvalue,
								stack, lengthof(stack), &keys);
	if (nkeys <= 0)
		return false;
	ok = p->scope->key_summary_state(p->spec.relid, p->spec.summary_oid, p->spec.ord, keys, nkeys,
									 published, dirty_members, dirty_lookup_pages);
	if (keys != stack)
		pfree(keys);
	return ok;
}

/*
 * When two scope semi-joins (or unique-reduced semi-joins) constrain the same integer member column of the fact table and neither is referenced outside its own filter and the member
 * equality, pick the wider one to verify at runtime (M(K) subset D) so the narrower scope can serve from its precomputed summary.
 */
Index
sift_agg_scope_cover_semi(PlannerInfo *root, Relids rels, AttrNumber *member_att_out)
{
	Relids		used = bms_union(pull_varnos(root, (Node *) root->parse->targetList),
								 pull_varnos(root, root->parse->havingQual));
	Index		best = 0;
	AttrNumber	best_att = InvalidAttrNumber;
	double		best_rows = -1.0;

	*member_att_out = InvalidAttrNumber;
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		List	   *members = sift_ec_parent_members(ec);
		int			ncand = 0,
					nother = 0;
		Index		ec_best = 0;
		AttrNumber	ec_att = InvalidAttrNumber;
		double		ec_rows = -1.0;

		if (ec->ec_broken || ec->ec_has_const || ec->ec_has_volatile || list_length(members) < 3)
			continue;
		foreach_node(EquivalenceMember, em, members)
		{
			const Var  *v = sift_agg_plain_var((const Node *) em->em_expr);
			RelOptInfo *rel;
			bool		other_ec = false;

			if (v == NULL || !bms_is_empty(v->varnullingrels) || !bms_is_member(v->varno, rels))
			{
				ncand = 0;
				break;
			}
			rel = root->simple_rel_array[v->varno];
			if (rel == NULL || !sift_agg_scope_plain_relation(root, rel) || !agg_rel_security_ok(root, rel) ||
				rel->cheapest_total_path == NULL || bms_is_member(v->varno, used) ||
				!sift_agg_scope_rel_is_semi(root, v->varno) ||
				(v->vartype != INT2OID && v->vartype != INT4OID && v->vartype != INT8OID) ||
				!sift_agg_scope_member_equality(ec, v->vartype))
			{
				nother++;
				continue;
			}
			foreach_node(EquivalenceClass, oec, root->eq_classes)
				if (oec != ec && !(oec->ec_has_const && !oec->ec_broken) && bms_overlap(oec->ec_relids, rel->relids))
				{
					other_ec = true;
					break;
				}
			if (!other_ec)
				foreach_node(SpecialJoinInfo, sj, root->join_info_list)
					if (bms_is_member(v->varno, sj->min_righthand) &&
						(sj->jointype != JOIN_SEMI || bms_num_members(sj->min_righthand) != 1))
					{
						other_ec = true;
						break;
					}
			if (other_ec)
			{
				nother++;
				continue;
			}
			ncand++;
			if (rel->rows > ec_rows || (rel->rows == ec_rows && v->varno < ec_best))
			{
				ec_rows = rel->rows;
				ec_best = v->varno;
				ec_att = v->varattno;
			}
		}
		if (ncand >= 2 && nother >= 1 && ec_best != 0 && ec_rows > best_rows)
		{
			best_rows = ec_rows;
			best = ec_best;
			best_att = ec_att;
		}
	}
	bms_free(used);
	*member_att_out = best_att;
	return best;
}

void
sift_agg_scope_resolve_semi(const SiftScopeOps *scope, PlannerInfo *root, const RelOptInfo *input_rel,
							SiftScopeSemi *out)
{
	out->base = bms_intersect(input_rel->relids, root->all_baserels);
	out->folded_att = InvalidAttrNumber;
	out->folded = sift_agg_scope_folded_semi(root, out->base);
	if (out->folded == 0 && scope->exec != NULL)
		out->folded = sift_agg_scope_cover_semi(root, out->base, &out->folded_att);
	out->rels = bms_del_member(bms_copy(out->base), out->folded);
}

bool
sift_agg_scope_attach_cover_semi(ScopePlan *p)
{
	if (p->folded != 0 && p->folded_member_att != InvalidAttrNumber)
	{
		RelOptInfo *crel = p->root->simple_rel_array[p->folded];
		Oid			mtype;
		int32		mtypmod;
		Oid			mcollid;
		Var		   *mv;
		PathTarget *pt;

		if (p->spec.has_member_rel || crel == NULL || crel->cheapest_total_path == NULL)
			return false;
		get_atttypetypmodcoll(planner_rt_fetch(p->folded, p->root)->relid, p->folded_member_att, &mtype, &mtypmod, &mcollid);
		mv = makeVar(p->folded, p->folded_member_att, mtype, mtypmod, mcollid, 0);
		pt = create_empty_pathtarget();
		add_column_to_pathtarget(pt, (Expr *) mv, 0);
		set_pathtarget_cost_width(p->root, pt);
		p->member_cover_path = (Path *) create_projection_path(p->root, crel, crel->cheapest_total_path, pt);
		p->spec.has_member_rel = true;
		p->spec.has_member_subset = true;
	}
	return true;
}

/* The statement joins its two relations by an outer or an anti join (LEFT JOIN, NOT EXISTS): the scope that matches the pairs refuses it, and says so */
bool
sift_agg_scope_outer_join(const PlannerInfo *root)
{
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		if (sj->jointype != JOIN_SEMI && sj->jointype != JOIN_INNER)
			return true;
	return false;
}

/* A semi join names no key of the pairs and counts a member once: one key, or the keys of an array that the scan of their members reads once (the cubes of the keys add up) */
bool
sift_agg_scope_semi_ok(ScopePlan *p)
{
	return !(p->semi || p->once) || (sift_agg_scope_key_bound(p) && (!p->spec.key_array || p->spec.scan || p->spec.topk) && !p->spec.by_key);
}

bool
sift_agg_scope_reads_rel(Node *n, Oid *rel)
{
	if (n == NULL)
		return false;
	if (IsA(n, Query))
		return query_tree_walker((Query *) n, sift_agg_scope_reads_rel, rel, QTW_EXAMINE_RTES_BEFORE);
	if (IsA(n, RangeTblEntry))
		return ((RangeTblEntry *) n)->rtekind == RTE_RELATION && ((RangeTblEntry *) n)->relid == *rel;
	return expression_tree_walker(n, sift_agg_scope_reads_rel, rel);
}
