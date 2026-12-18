#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"

#include "agg/agg.h"
#include "agg/int_bounds.h"
#include "agg/jsonb_check.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"

/* an aggregate of the body whose inputs raise nothing: it raises only while it folds the rows of a group */
static bool
folds_safe_inputs(Query *body, Expr *e)
{
	const Aggref *a = (const Aggref *) e;

	return IsA(e, Aggref) && a->agglevelsup == 0 && !agg_query_expr_may_raise(body, (Node *) list_make3(a->aggdirectargs, a->args, a->aggfilter));
}

static bool
union_all_strip_arm_where(const List *parents_top_first, Query *rest_q, const List *safe_queries, bool *arm_where_raises)
{
	if (rest_q->setOperations == NULL || !sift_cte_union_all(rest_q->setOperations) ||
		rest_q->hasAggs || rest_q->groupClause != NIL || rest_q->groupingSets != NIL ||
		rest_q->havingQual != NULL || rest_q->limitCount != NULL || rest_q->limitOffset != NULL ||
		rest_q->hasWindowFuncs || rest_q->distinctClause != NIL)
		return false;
	foreach_node(RangeTblEntry, rte, rest_q->rtable)
	{
		Query	   *arm;

		if (rte->rtekind != RTE_SUBQUERY || rte->subquery == NULL)
			return false;
		arm = rte->subquery;
		if (arm->hasAggs || arm->groupClause != NIL || arm->groupingSets != NIL ||
			arm->havingQual != NULL || arm->limitCount != NULL || arm->limitOffset != NULL ||
			arm->setOperations != NULL || arm->hasWindowFuncs || arm->distinctClause != NIL)
			return false;
		if (arm->jointree != NULL && arm->jointree->quals != NULL)
		{
			List	   *arm_parents = lappend(list_copy(parents_top_first), rest_q);

			if (agg_cte_body_expr_may_raise_stack(arm_parents, arm, arm->jointree->quals, safe_queries, false))
				*arm_where_raises = true;
			list_free(arm_parents);
			arm->jointree = makeFromExpr(arm->jointree->fromlist, NULL);
		}
	}
	return true;
}

bool
sift_cte_check_body(Query *top, const Query *owner, const CommonTableExpr *cte, const List *ancestors,
					const List *parents_top_first, const List *safe_queries, bool force_where_raises, CteBodyRaises *out)
{
	Query	   *body = castNode(Query, cte->ctequery);
	Query	   *chk_body = copyObject(sift_cte_resolve_values_rtes(body, ancestors));
	Query		rest;
	bool		projection_quals;
	bool		union_all_where = false;
	bool		union_all_body = false;

	sift_agg_strip_checked_jsonb_srfs(chk_body, ancestors, owner, body, cte->ctename);
	rest = *(Query *) copyObject(chk_body);
	/* Caller checked !read->raises_below: every outer CTE referenced inside body was already proven quiet. */
	sift_cte_strip_sublinks((Node *) &rest, false);
	rest.targetList = rest.windowClause = rest.groupClause = rest.distinctClause = rest.sortClause = NIL;
	rest.havingQual = NULL;
	if (rest.jointree != NULL)
		rest.jointree = makeFromExpr(chk_body->jointree->fromlist, NULL);
	union_all_body = union_all_strip_arm_where(parents_top_first, &rest, safe_queries, &union_all_where);
	out->rest = agg_query_sorts_raise(chk_body) ||
		agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, (Node *) &rest, safe_queries, false) ||
		agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, chk_body->havingQual, safe_queries, true);
	out->where = force_where_raises || union_all_where || (chk_body->jointree != NULL && chk_body->jointree->quals != NULL &&
		agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, chk_body->jointree->quals, safe_queries, false));
	if (out->where && (chk_body->hasAggs || chk_body->groupClause != NIL || chk_body->groupingSets != NIL || chk_body->havingQual != NULL ||
		chk_body->limitCount != NULL || chk_body->limitOffset != NULL ||
		(chk_body->setOperations != NULL && !union_all_body) ||
		chk_body->hasWindowFuncs || chk_body->distinctClause != NIL))
		return false;
	projection_quals = !out->where && !out->rest;

	foreach_node(TargetEntry, te, chk_body->targetList)
	{
		if (!agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, (Node *) te->expr, safe_queries, IsA(te->expr, Aggref)) ||
			(projection_quals && !agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, (Node *) te->expr, safe_queries, true) &&
			 sift_cte_projects_after_join(top, owner, cte, te->resno)))
			continue;
		if (te->resjunk)
			return false;
		out->raising = bms_add_member(out->raising, te->resno);
		if (folds_safe_inputs(chk_body, te->expr))
			out->folded = bms_add_member(out->folded, te->resno);
	}
	if (out->raising == NULL && !out->where && out->rest && !agg_query_sorts_raise(chk_body) &&
		sift_agg_cte_body_exact_bounded(top, parents_top_first, cte))
		out->rest = false;
	out->only_hoist_where = out->raising == NULL && out->where && !out->rest &&
		sift_cte_body_only_hoist_where_raises(parents_top_first, ancestors, cte, safe_queries);
	out->exact_where = out->raising == NULL && out->where && !out->rest &&
		sift_agg_cte_body_exact_bounded(top, parents_top_first, cte);
	return true;
}

typedef struct ColRelCx
{
	const List *parents_top_first;
	const Query *owner;
	const Query *body;
	const char *name;
	const List *safe_queries;
	Index		reader_varno;
	const RangeTblEntry *fn_rte;
	int			depth;
	bool		where_raises;
	bool		require_body;
	bool		in_body;
	bool		below_body;
} ColRelCx;

static bool col_reaches_rel_walk(const Query *q, const List *stack, Index varno, AttrNumber attno,
								 const ColRelCx *cx, int hop);

static bool
expr_reaches_rel_walk(const Query *q, const List *stack, Node *expr, const ColRelCx *cx, int hop)
{
	List	   *vars;
	bool		ok = true;

	if (hop > 16 || expr == NULL || !contain_var_clause(expr))
		return false;
	vars = pull_var_clause(expr, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
	if (vars == NIL)
		return false;
	foreach_node(Var, v, vars)
		if (v->varlevelsup != 0 || !col_reaches_rel_walk(q, stack, v->varno, v->varattno, cx, hop + 1))
		{ ok = false; break; }
	list_free(vars);
	return ok;
}

static bool
body_where_allows_col(const ColRelCx *cx, Node *folded, int hop)
{
	Relids		tvars;
	bool		ok = true;

	if (!contain_var_clause(folded))
		return false;
	tvars = pull_varnos(NULL, folded);
	foreach_ptr(Node, c, make_ands_implicit((Expr *) cx->body->jointree->quals))
		if (agg_cte_body_expr_may_raise_stack(cx->parents_top_first, unconstify(Query *, cx->body), c, cx->safe_queries, false) &&
			!bms_is_subset(pull_varnos(NULL, c), tvars) &&
			!(hop == 0 && cx->fn_rte != NULL &&
			  sift_cte_exists_same_srf(cx->parents_top_first, cx->body, c, cx->reader_varno, cx->fn_rte, cx->depth, tvars, cx->safe_queries)))
		{ ok = false; break; }
	bms_free(tvars);
	return ok;
}

static bool
union_col_reaches_rel(const Query *q, const List *stack, const Node *n, AttrNumber attno, const ColRelCx *cx, int hop)
{
	const SetOperationStmt *set;

	check_stack_depth();
	if (IsA(n, RangeTblRef))
		return col_reaches_rel_walk(q, stack, sift_cast_const(RangeTblRef, n)->rtindex, attno, cx, hop + 1);
	set = sift_cast_const(SetOperationStmt, n);
	return set->op == SETOP_UNION && set->all &&
		union_col_reaches_rel(q, stack, set->larg, attno, cx, hop) &&
		union_col_reaches_rel(q, stack, set->rarg, attno, cx, hop);
}

static bool
col_reaches_rel_walk(const Query *q, const List *stack, Index varno, AttrNumber attno,
					 const ColRelCx *cx, int hop)
{
	const RangeTblEntry *rte;
	const Query *src = NULL;
	List	   *sub_stack = NIL;
	const TargetEntry *te;
	Node	   *folded = NULL;
	ColRelCx	sub_cx = *cx;
	bool		entering_body = false,
				ok = false;

	if (hop > 16 || q == NULL || varno < 1 || varno > list_length(q->rtable))
		return false;
	rte = rt_fetch(varno, q->rtable);
	if (rte->rtekind == RTE_RELATION)
		return !cx->require_body || cx->in_body;
	if (attno <= 0)
		return false;
	if (rte->rtekind == RTE_JOIN)
	{
		if (cx->where_raises && (cx->below_body || q == cx->body))
			return false;
		return attno <= list_length(rte->joinaliasvars) &&
			expr_reaches_rel_walk(q, stack, (Node *) list_nth(rte->joinaliasvars, attno - 1), cx, hop + 1);
	}
	if (rte->lateral || rte->securityQuals != NIL)
		return false;
	if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
	{
		src = rte->subquery;
		sub_stack = lcons(unconstify(Query *, src), list_copy(stack));
	}
	else if (rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup < list_length(stack))
	{
		const Query *cte_owner = list_nth_node(Query, stack, rte->ctelevelsup);

		if (cx->name != NULL && strcmp(rte->ctename, cx->name) == 0 && cte_owner == cx->owner)
		{
			src = cx->body;
			entering_body = true;
		}
		else
			foreach_node(CommonTableExpr, cte, cte_owner->cteList)
				if (strcmp(cte->ctename, rte->ctename) == 0 && !cte->cterecursive &&
					IsA(cte->ctequery, Query) && sift_cte_inlined(cte))
				{ src = castNode(Query, cte->ctequery); break; }
		if (src != NULL)
			sub_stack = lcons(unconstify(Query *, src), list_copy_tail(stack, rte->ctelevelsup));
	}
	if (entering_body)
	{
		sub_cx.in_body = true;
		sub_cx.below_body = false;
	}
	else if (cx->below_body || q == cx->body)
		sub_cx.below_body = true;
	if (src != NULL && src->commandType == CMD_SELECT && src->limitCount == NULL && src->limitOffset == NULL)
	{
		if (src->setOperations != NULL)
			ok = !cx->where_raises && union_col_reaches_rel(src, sub_stack, src->setOperations, attno, &sub_cx, hop);
		else if (!(sub_cx.below_body && cx->where_raises &&
				   (list_length(src->rtable) != 1 || src->jointree == NULL || src->jointree->quals != NULL ||
					src->havingQual != NULL || src->hasAggs || src->groupClause != NIL ||
					src->groupingSets != NIL || src->hasWindowFuncs || src->distinctClause != NIL)) &&
				 (te = get_tle_by_resno(src->targetList, attno)) != NULL && !te->resjunk &&
				 sift_cte_fold_spine_expr((Node *) te->expr, &folded) &&
				 (!entering_body || !cx->where_raises || cx->body->jointree == NULL || body_where_allows_col(cx, folded, hop)))
			ok = expr_reaches_rel_walk(src, sub_stack, folded, &sub_cx, hop);
	}
	list_free(sub_stack);
	return ok;
}

bool
sift_cte_col_reaches_rel_ex(const Query *q, const List *stack, Index varno, AttrNumber attno,
							const List *parents_top_first, const Query *owner,
							const Query *body, const char *name, const List *safe_queries,
							Index reader_varno, const RangeTblEntry *fn_rte, int depth,
							bool where_raises, bool require_body, int hop)
{
	ColRelCx	cx = {parents_top_first, owner, body, name, safe_queries, reader_varno, fn_rte, depth, where_raises, require_body, q == body, false};

	return col_reaches_rel_walk(q, stack, varno, attno, &cx, hop);
}

typedef struct RemapReaderCx { const Query *body; Index reader_varno; int depth; bool plain_cols; bool ok; } RemapReaderCx;

static bool
plain_relation_column(const Query *q, const Expr *expr)
{
	const Var *v = IsA(expr, Var) ? sift_cast_const(Var, expr) : NULL;

	return v != NULL && v->varlevelsup == 0 && v->varattno > 0 &&
		rt_fetch(v->varno, q->rtable)->rtekind == RTE_RELATION;
}

static Node *
remap_reader_vars_mutator(Node *n, RemapReaderCx *cx)
{
	if (n == NULL || !cx->ok)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		const TargetEntry *te = ((int) v->varlevelsup == cx->depth && v->varno == cx->reader_varno && v->varattno > 0)
			? get_tle_by_resno(cx->body->targetList, v->varattno) : NULL;

		if (te == NULL || te->resjunk ||
			(cx->plain_cols && !plain_relation_column(cx->body, te->expr)))
			return (cx->ok = false), NULL;
		return copyObject((Node *) te->expr);
	}
	return (IsA(n, Param) || IsA(n, SubLink) || IsA(n, Query)) ? ((cx->ok = false), NULL)
		: expression_tree_mutator(n, remap_reader_vars_mutator, cx);
}

bool
sift_cte_remap_reader_expr(Node *expr, const Query *body, Index rti, int depth, bool plain_cols, Node **out)
{
	RemapReaderCx cx = {.body = body,.reader_varno = rti,.depth = depth,.plain_cols = plain_cols,.ok = true};

	*out = remap_reader_vars_mutator(expr, &cx);
	return cx.ok;
}

static bool
groups_quiet_after_input(const Query *q, List *groups, const Query *body, Index rti)
{
	const List *from = q->jointree != NULL ? q->jointree->fromlist : NIL;

	if (body->jointree == NULL || body->jointree->quals == NULL || body->setOperations != NULL || body->groupClause != NIL ||
		body->groupingSets != NIL || body->hasAggs ||
		list_length(from) != 1 || !IsA(linitial(from), RangeTblRef) || linitial_node(RangeTblRef, from)->rtindex != (int) rti)
		return false;
	foreach_ptr(Node, key, groups)
	{
		Node	   *input;

		if (!agg_query_qual_may_raise(unconstify(Query *, q), key))
			continue;
		if (!sift_cte_remap_reader_expr(key, body, rti, 0, true, &input) ||
			agg_query_expr_may_raise(unconstify(Query *, body), input))
			return false;
	}
	return true;
}

#if PG_VERSION_NUM < 180000
static Node *
strip_quiet_groups_mutator(Node *n, const List *groups)
{
	if (n == NULL)
		return NULL;
	foreach_ptr(Node, g, groups)
		if (equal(n, g))
			return sift_agg_quiet_param(n);
	return expression_tree_mutator(n, strip_quiet_groups_mutator, unconstify(List *, groups));
}
#endif

/* True if GROUP BY expressions in chk may raise and are not proven quiet by body's WHERE; on PG17 strips proven-quiet groups from targetList/havingQual. */
bool
sift_cte_groups_raise(const Query *q, Query *chk, Query *no_quals, const Query *body, Index direct, bool can_prove_quiet)
{
#if PG_VERSION_NUM >= 180000
	foreach_node(RangeTblEntry, rte, chk->rtable)
		if (sift_rte_groupexprs(rte) != NIL &&
			agg_query_expr_may_raise(no_quals, (Node *) sift_rte_groupexprs(rte)) &&
			!(can_prove_quiet && groups_quiet_after_input(q, sift_rte_groupexprs(rte), body, direct)))
			return true;
#else
	if (chk->groupClause != NIL)
	{
		List	   *groups = NIL;

		foreach_node(SortGroupClause, sgc, chk->groupClause)
			groups = lappend(groups, get_sortgroupclause_expr(sgc, chk->targetList));
		if (groups != NIL && agg_query_expr_may_raise(no_quals, (Node *) groups))
		{
			if (!(can_prove_quiet && groups_quiet_after_input(q, groups, body, direct)))
			{
				list_free(groups);
				return true;
			}
			chk->targetList = (List *) strip_quiet_groups_mutator((Node *) chk->targetList, groups);
			chk->havingQual = strip_quiet_groups_mutator(chk->havingQual, groups);
		}
		list_free(groups);
	}
#endif
	return false;
}

static bool
eval_col_walk(const Node *n, Index rti, AttrNumber col, bool need_agg)
{
	const Node *child = NULL;

	if (n == NULL)
		return false;
	check_stack_depth();
	switch (nodeTag(n))
	{
		case T_Aggref:
			{
				const Aggref *a = (const Aggref *) n;

				return a->agglevelsup == 0 && a->aggfilter == NULL &&
					eval_col_walk((const Node *) a->args, rti, col, false);
			}
		case T_List:
			foreach_ptr(Node, item, (const List *) n)
				if (eval_col_walk(item, rti, col, need_agg))
					return true;
			return false;
		case T_OpExpr:
			child = (const Node *) ((const OpExpr *) n)->args;
			break;
		case T_FuncExpr:
			child = (const Node *) ((const FuncExpr *) n)->args;
			break;
		case T_RelabelType:
			child = (const Node *) ((const RelabelType *) n)->arg;
			break;
		case T_CoerceViaIO:
			child = (const Node *) ((const CoerceViaIO *) n)->arg;
			break;
		case T_BoolExpr:
			child = ((const BoolExpr *) n)->args != NIL ? (const Node *) linitial(((const BoolExpr *) n)->args) : NULL;
			break;
		case T_CoalesceExpr:
			child = ((const CoalesceExpr *) n)->args != NIL ? (const Node *) linitial(((const CoalesceExpr *) n)->args) : NULL;
			break;
		default:
			if (need_agg)
				return false;
			switch (nodeTag(n))
			{
				case T_Var:
					{
						const Var  *v = (const Var *) n;

						return v->varno == rti && v->varattno == col && v->varlevelsup == 0;
					}
				case T_TargetEntry:
					child = (const Node *) ((const TargetEntry *) n)->expr;
					break;
				case T_CaseExpr:
					{
						const CaseExpr *c = (const CaseExpr *) n;

						child = c->arg != NULL ? (const Node *) c->arg :
							c->args != NIL ? (const Node *) linitial_node(CaseWhen, c->args)->expr : NULL;
						break;
					}
				case T_ScalarArrayOpExpr:
					child = ((const ScalarArrayOpExpr *) n)->args != NIL ?
						(const Node *) linitial(((const ScalarArrayOpExpr *) n)->args) : NULL;
					break;
				case T_ArrayCoerceExpr:
					child = (const Node *) ((const ArrayCoerceExpr *) n)->arg;
					break;
				case T_NullTest:
					child = (const Node *) ((const NullTest *) n)->arg;
					break;
				case T_BooleanTest:
					child = (const Node *) ((const BooleanTest *) n)->arg;
					break;
				case T_FieldSelect:
					child = (const Node *) ((const FieldSelect *) n)->arg;
					break;
				case T_SubscriptingRef:
					child = (const Node *) ((const SubscriptingRef *) n)->refexpr;
					break;
				default:
					return false;
			}
			break;
	}
	return child != NULL && eval_col_walk(child, rti, col, need_agg);
}

static bool
expr_always_evaluates_col(const Node *n, Index rti, AttrNumber col)
{
	return eval_col_walk(n, rti, col, false);
}

static bool
agg_expr_evaluates_col(const Node *n, Index rti, AttrNumber col)
{
	return eval_col_walk(n, rti, col, true);
}

static bool
reader_col_always_evaluated(const Query *q, Index rti, AttrNumber col, bool all, const Bitmapset *used)
{
	if (sift_cte_col_evaluated(q, rti, col, all, used))
		return true;
	foreach_node(SortGroupClause, sgc, q->groupClause)
		if (expr_always_evaluates_col((const Node *) get_sortgroupclause_expr(sgc, q->targetList), rti, col))
			return true;
	foreach_node(TargetEntry, te, q->targetList)
		if (sift_cte_kept(te, all, used) && agg_expr_evaluates_col((const Node *) te->expr, rti, col))
			return true;
	return agg_expr_evaluates_col(q->havingQual, rti, col);
}

bool
sift_cte_grouped_bounds_ok(const Query *q)
{
	Node	   *lim = NULL,
			   *off = NULL;

	if (!(q->hasAggs || q->groupClause != NIL || q->groupingSets != NIL) ||
		q->hasWindowFuncs || q->hasTargetSRFs || q->distinctClause != NIL ||
		q->setOperations != NULL || q->rowMarks != NIL)
		return false;
	if (q->limitCount != NULL)
	{
		if (agg_limit_raises(q->limitCount) || !sift_cte_fold_spine_expr(q->limitCount, &lim) ||
			lim == NULL || !IsA(lim, Const))
			return false;
		if (!((const Const *) lim)->constisnull &&
			(((const Const *) lim)->consttype != INT8OID || DatumGetInt64(((const Const *) lim)->constvalue) <= 0))
			return false;
	}
	if (q->limitOffset != NULL)
	{
		if (agg_limit_raises(q->limitOffset) || !sift_cte_fold_spine_expr(q->limitOffset, &off) ||
			off == NULL || !IsA(off, Const))
			return false;
		if (!((const Const *) off)->constisnull &&
			(((const Const *) off)->consttype != INT8OID || DatumGetInt64(((const Const *) off)->constvalue) < 0))
			return false;
	}
	return true;
}

Bitmapset *
sift_cte_reader_covers_cols(const Query *q, Index rti, bool all, const Bitmapset *used,
							bool whole, const Bitmapset *raising, const Bitmapset *folded)
{
	const List *from = q->jointree->fromlist;
	List	   *conds = sift_cte_reader_conds(q);
	bool		sall;
	const Bitmapset *read = sift_cte_cols_read((Query *) q, rti, all, used, &sall);
	Bitmapset  *cols = NULL;
	int			col = -1;

	if (!(q->hasAggs || q->groupClause != NIL || q->groupingSets != NIL) ||
		(!whole && (q->groupClause != NIL || q->groupingSets != NIL)) ||
		q->setOperations != NULL ||
		((q->limitCount != NULL || q->limitOffset != NULL) && !sift_cte_grouped_bounds_ok(q)) ||
		q->rowMarks != NIL || sift_cte_planner_replaces((Node *) q->targetList, NULL) ||
		sift_cte_planner_replaces(q->havingQual, NULL) || list_length(from) != 1 ||
		!IsA(linitial(from), RangeTblRef) || linitial_node(RangeTblRef, from)->rtindex != (int) rti ||
		(conds != NIL && (q->groupingSets != NIL || !(bms_is_subset(raising, folded) && sift_cte_conds_on_folded(conds, rti, folded)))))
		return NULL;
	while ((col = bms_next_member(raising, col)) >= 0)
		if (conds != NIL ? sall || bms_is_member(col, read) : reader_col_always_evaluated(q, rti, col, all, used))
			cols = bms_add_member(cols, col);
	return cols;
}

Bitmapset *
sift_cte_reader_takes_cols(const Query *q, Index rti, bool all, const Bitmapset *used, const Bitmapset *raising)
{
	Bitmapset  *cols = NULL;
	int			col = -1;

	while ((col = bms_next_member(raising, col)) >= 0)
	{
		bool		taken = false;

		foreach_node(SortGroupClause, sgc, q->groupClause)
			if (expr_always_evaluates_col((const Node *) get_sortgroupclause_expr(sgc, q->targetList), rti, col))
			{
				taken = true;
				break;
			}
		foreach_node(TargetEntry, te, q->targetList)
		{
			if (taken)
				break;
			if (sift_cte_kept(te, all, used) && expr_always_evaluates_col((const Node *) te->expr, rti, col))
				taken = true;
		}
		if (taken)
			cols = bms_add_member(cols, col);
	}
	return cols;
}

typedef struct StripAggCx { Query *q; bool rest_only; bool float_fold; bool raises; } StripAggCx;

static Node *
strip_aggs_mutator(Node *n, StripAggCx *cx)
{
	if (n == NULL || cx->raises)
		return NULL;
	if (IsA(n, Aggref) && ((const Aggref *) n)->agglevelsup == 0)
	{
		const Aggref *a = (const Aggref *) n;

		if (!(cx->float_fold && sift_cte_float_agg_ok(a, cx->q, false)) &&
			((!cx->rest_only && agg_aggref_raises(a)) ||
			 agg_query_expr_may_raise(cx->q, (Node *) list_make3(a->aggdirectargs, a->args, a->aggfilter))))
			cx->raises = true;
		return sift_cte_agg_result_param(a);
	}
	return expression_tree_mutator(n, strip_aggs_mutator, cx);
}

bool
sift_cte_postagg_raises(Query *chk, bool skip_tlist, bool rest_only, bool float_fold)
{
	StripAggCx	cx = {.q = chk,.rest_only = rest_only,.float_fold = float_fold};

	chk->targetList = skip_tlist ? NIL : (List *) strip_aggs_mutator((Node *) chk->targetList, &cx);
	chk->havingQual = strip_aggs_mutator(chk->havingQual, &cx);
	return cx.raises || agg_query_expr_may_raise(chk, (Node *) list_make2(chk->targetList, chk->havingQual));
}

/* Bounds in whole days, including time zone changes at both casts around truncation. */
bool
sift_cte_calendar_endpoint(Node *n, int64 *lo, int64 *hi)
{
	const int	timezone_days = 7;

	check_stack_depth();
	if (IsA(n, Const))
	{
		const Const *c = castNode(Const, n);
		Timestamp	ts;

		if (c->constisnull)
			return false;
		if (c->consttype == DATEOID && !DATE_NOT_FINITE(DatumGetDateADT(c->constvalue)))
		{
			*lo = *hi = DatumGetDateADT(c->constvalue);
			return *lo >= DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE &&
				*hi < TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE;
		}
		if (c->consttype != TIMESTAMPOID && c->consttype != TIMESTAMPTZOID)
			return false;
		ts = DatumGetTimestamp(c->constvalue);
		if (TIMESTAMP_NOT_FINITE(ts))
			return false;
		*lo = ts / USECS_PER_DAY - (ts % USECS_PER_DAY < 0);
		*hi = ts / USECS_PER_DAY + (ts % USECS_PER_DAY > 0);
		return true;
	}
	if (IsA(n, OpExpr))
	{
		const OpExpr *op = castNode(OpExpr, n);
		int64		dlo, dhi;

		if (get_opcode(op->opno) != F_DATE_PL_INTERVAL || list_length(op->args) != 2 ||
			!IsA(lsecond(op->args), Const) || castNode(Const, lsecond(op->args))->constisnull ||
			!agg_interval_day_bounds(lsecond(op->args), NIL, NIL, &dlo, &dhi) ||
			!sift_cte_calendar_endpoint(linitial(op->args), lo, hi))
			return false;
		*lo += dlo;
		*hi += dhi;
	}
	else if (IsA(n, FuncExpr))
	{
		const FuncExpr *fn = castNode(FuncExpr, n);
		const Oid	fid = fn->funcid;

		if (fid == F_DATE_TRUNC_TEXT_TIMESTAMP || fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ)
		{
			if (!sift_cte_trunc_unit_year_or_finer(linitial(fn->args)) ||
				!sift_cte_calendar_endpoint(lsecond(fn->args), lo, hi))
				return false;
			const int margin = fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ ? 2 * timezone_days : 0;

			*lo -= 366 + margin;
			*hi += margin;
		}
		else if (fid == F_DATE_TIMESTAMP || fid == F_TIMESTAMP_DATE || fid == F_DATE_TIMESTAMPTZ || fid == F_TIMESTAMPTZ_DATE)
		{
			const int margin = fid == F_DATE_TIMESTAMPTZ || fid == F_TIMESTAMPTZ_DATE ? timezone_days : 0;

			if (!sift_cte_calendar_endpoint(linitial(fn->args), lo, hi))
				return false;
			*lo -= margin;
			*hi += margin;
		}
		else
			return false;
	}
	else
		return false;
	return *lo >= DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE &&
		*hi < TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE;
}

typedef struct CteRefSearchCx
{
	const Query *root_q;
	const char *name;
	List	   *visited;
	int			depth;
	int			hop;
} CteRefSearchCx;

static bool
cte_ref_search_walker(Node *n, CteRefSearchCx *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, RangeTblEntry))
	{
		const RangeTblEntry *rte = (const RangeTblEntry *) n;

		if (rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup == cx->depth)
		{
			if (strcmp(rte->ctename, cx->name) == 0)
				return true;
			if (cx->hop >= 16)
				return true;
			foreach_node(CommonTableExpr, cte, cx->root_q->cteList)
				if (strcmp(cte->ctename, rte->ctename) == 0 && IsA(cte->ctequery, Query) &&
					!list_member_ptr(cx->visited, cte))
				{
					const int	saved = cx->depth;
					bool		found;

					cx->visited = lappend(cx->visited, cte);
					cx->depth = 0;
					cx->hop++;
					found = cte_ref_search_walker(cte->ctequery, cx);
					cx->hop--;
					cx->depth = saved;
					if (found)
						return true;
				}
		}
		return false;
	}
	if (IsA(n, Query))
	{
		bool		r;

		cx->depth++;
		r = query_tree_walker((Query *) n, cte_ref_search_walker, cx, QTW_EXAMINE_RTES_BEFORE);
		cx->depth--;
		return r;
	}
	return expression_tree_walker(n, cte_ref_search_walker, cx);
}

bool
sift_cte_ref_in_reading(const Query *q, const char *name, const Bitmapset *read_rtis, const List *read_ctes)
{
	CteRefSearchCx cx = {q, name, NIL, 0, 0};
	Query		rest = *q;
	int			rti = 0;
	bool		found = false;

	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		rti++;
		if (bms_is_member(rti, read_rtis) && rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL &&
			cte_ref_search_walker((Node *) rte->subquery, &cx))
		{ found = true; break; }
	}
	if (!found)
		foreach_ptr(CommonTableExpr, cte, read_ctes)
			if (cte_ref_search_walker(cte->ctequery, &cx))
			{ found = true; break; }
	if (!found)
	{
		rest.rtable = NIL;
		rest.cteList = NIL;
		rest.setOperations = NULL;
		found = query_tree_walker(&rest, cte_ref_search_walker, &cx, QTW_IGNORE_RANGE_TABLE);
	}
	list_free(cx.visited);
	return found;
}

Relids
sift_cte_lhs_rels(const Node *n)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, RangeTblRef))
		return bms_make_singleton(((const RangeTblRef *) n)->rtindex);
	if (IsA(n, FromExpr) && ((const FromExpr *) n)->quals == NULL && list_length(((const FromExpr *) n)->fromlist) == 1)
		return sift_cte_lhs_rels(linitial(((const FromExpr *) n)->fromlist));
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;

		return j->jointype == JOIN_LEFT ? sift_cte_lhs_rels(j->larg) : j->jointype == JOIN_RIGHT ? sift_cte_lhs_rels(j->rarg) : NULL;
	}
	return NULL;
}

bool
sift_cte_sub_quals_ok(const Node *quals)
{
	if (quals == NULL)
		return true;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) quals))
	{
		const Node *arg;

		if (IsA(c, Const) && !((const Const *) c)->constisnull && DatumGetBool(((const Const *) c)->constvalue))
			continue;
		if (!IsA(c, NullTest) || ((const NullTest *) c)->nulltesttype != IS_NOT_NULL || ((const NullTest *) c)->argisrow)
			return false;
		for (arg = (const Node *) ((const NullTest *) c)->arg; arg != NULL && IsA(arg, RelabelType); arg = (const Node *) ((const RelabelType *) arg)->arg)
			;
		if (arg == NULL || !IsA(arg, Var) || ((const Var *) arg)->varlevelsup != 0 || ((const Var *) arg)->varattno <= 0)
			return false;
	}
	return true;
}

bool
sift_cte_from_covers_uncond(const Node *n, const Bitmapset *uncond_rtis)
{
	if (n == NULL)
		return false;
	if (IsA(n, RangeTblRef))
		return bms_is_member(((const RangeTblRef *) n)->rtindex, uncond_rtis);
	if (IsA(n, FromExpr))
	{
		const FromExpr *fe = (const FromExpr *) n;

		if (fe->fromlist == NIL)
			return false;
		foreach_ptr(Node, item, fe->fromlist)
			if (!sift_cte_from_covers_uncond(item, uncond_rtis))
				return false;
		return true;
	}
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;

		switch (j->jointype)
		{
			case JOIN_INNER:
				return sift_cte_from_covers_uncond(j->larg, uncond_rtis) && sift_cte_from_covers_uncond(j->rarg, uncond_rtis);
			case JOIN_LEFT:
			case JOIN_SEMI:
			case JOIN_ANTI:
				return sift_cte_from_covers_uncond(j->larg, uncond_rtis);
			case JOIN_RIGHT:
				return sift_cte_from_covers_uncond(j->rarg, uncond_rtis);
			case JOIN_FULL:
				return sift_cte_from_covers_uncond(j->larg, uncond_rtis) || sift_cte_from_covers_uncond(j->rarg, uncond_rtis);
			default:
				return false;
		}
	}
	return false;
}

void
sift_cte_setop_props(const Node *n, uint8 flags, uint8 *rt_flags, int nrtable)
{
	if (n == NULL)
		return;
	switch (nodeTag(n))
	{
		case T_RangeTblRef:
			{
				const int	rti = ((const RangeTblRef *) n)->rtindex;

				if (rti >= 1 && rti <= nrtable)
					rt_flags[rti] = flags;
				break;
			}
		case T_SetOperationStmt:
			{
				const SetOperationStmt *s = (const SetOperationStmt *) n;
				const uint8 u = s->op == SETOP_UNION ? flags : (flags & ~(RT_UNCOND | RT_LOCAL_UNCOND_W));

				sift_cte_setop_props(s->larg, u, rt_flags, nrtable);
				sift_cte_setop_props(s->rarg, u, rt_flags, nrtable);
				break;
			}
		default:
			break;
	}
}
