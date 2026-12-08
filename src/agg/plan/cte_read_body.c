#include "postgres.h"

#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"

#include "agg/jsonb_check.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"

static void
collect_inner_join_quals(const Node *n, List **quals)
{
	if (n == NULL)
		return;
	if (IsA(n, FromExpr))
	{
		const FromExpr *fe = (const FromExpr *) n;

		foreach_ptr(Node, item, fe->fromlist)
			collect_inner_join_quals(item, quals);
		if (fe->quals != NULL)
			*quals = list_concat(*quals, make_ands_implicit((Expr *) fe->quals));
	}
	else if (IsA(n, JoinExpr))
	{
		const JoinExpr *je = (const JoinExpr *) n;

		if (je->jointype == JOIN_INNER)
		{
			collect_inner_join_quals(je->larg, quals);
			collect_inner_join_quals(je->rarg, quals);
			if (je->quals != NULL)
				*quals = list_concat(*quals, make_ands_implicit((Expr *) je->quals));
		}
		else if (je->jointype == JOIN_LEFT)
			collect_inner_join_quals(je->larg, quals);
		else if (je->jointype == JOIN_RIGHT)
			collect_inner_join_quals(je->rarg, quals);
	}
}

typedef struct ValuesRowSub
{
	const List *row;
	bool		ok;
} ValuesRowSub;

static Node *
subst_values_row(Node *n, ValuesRowSub *s)
{
	if (n == NULL || !s->ok)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup != 0 || v->varno != 1 || v->varattno < 1 || v->varattno > list_length(s->row))
		{
			s->ok = false;
			return NULL;
		}
		return copyObject((Node *) list_nth(s->row, v->varattno - 1));
	}
	return expression_tree_mutator(n, subst_values_row, s);
}

Query *
sift_cte_resolve_values_rtes(Query *q, const List *outer_queries)
{
	Query	   *copy = NULL;
	List	   *jquals = NIL;
	ListCell   *lc;

	if (q == NULL)
		return q;
	if (q->jointree != NULL)
	{
		bool		has_join = false;

		foreach_ptr(Node, item, q->jointree->fromlist)
			if (IsA(item, JoinExpr))
				has_join = true;
		if (has_join)
		{
			collect_inner_join_quals((const Node *) q->jointree, &jquals);
			if (jquals != NIL)
			{
				copy = copyObject(q);
				copy->jointree->quals = (Node *) make_ands_explicit(jquals);
			}
		}
	}
	if (outer_queries == NIL)
		return copy != NULL ? copy : q;
	foreach(lc, q->rtable)
	{
		const RangeTblEntry *rte = lfirst_node(RangeTblEntry, lc);
		const Query *parent;
		const CommonTableExpr *cte = NULL;
		const Query *cq;
		const RangeTblEntry *vrte;
		List	   *vlists = NIL;
		bool		ok = true;

		if (rte->rtekind != RTE_CTE || rte->self_reference || rte->ctelevelsup < 1 ||
			rte->ctelevelsup > (Index) list_length(outer_queries))
			continue;
		parent = list_nth_node(Query, outer_queries, rte->ctelevelsup - 1);
		foreach_node(CommonTableExpr, c, parent->cteList)
			if (strcmp(c->ctename, rte->ctename) == 0)
				cte = c;
		if (cte == NULL || cte->cterecursive || !IsA(cte->ctequery, Query))
			continue;
		cq = (const Query *) cte->ctequery;
		if (cq->commandType != CMD_SELECT || cq->setOperations != NULL || cq->jointree == NULL ||
			list_length(cq->jointree->fromlist) != 1 || cq->jointree->quals != NULL ||
			list_length(cq->rtable) != 1 || cq->limitCount != NULL || cq->limitOffset != NULL ||
			cq->hasAggs || cq->hasWindowFuncs || cq->hasSubLinks)
			continue;
		vrte = linitial_node(RangeTblEntry, cq->rtable);
		if (vrte->rtekind != RTE_VALUES || vrte->values_lists == NIL)
			continue;
		foreach_node(List, row, vrte->values_lists)
		{
			List	   *mrow = NIL;

			foreach_node(TargetEntry, te, cq->targetList)
			{
				ValuesRowSub s = {row, true};
				Node	   *sub;

				if (te->resjunk)
					continue;
				sub = subst_values_row((Node *) te->expr, &s);
				if (!s.ok || contain_volatile_functions(sub) ||
					agg_query_expr_may_raise(unconstify(Query *, cq), sub))
				{
					ok = false;
					break;
				}
				mrow = lappend(mrow, eval_const_expressions(NULL, sub));
			}
			if (!ok)
				break;
			vlists = lappend(vlists, mrow);
		}
		if (!ok)
			continue;
		if (copy == NULL)
			copy = copyObject(q);
		{
			const int	idx = foreach_current_index(lc);
			RangeTblEntry *nrte = copyObject(unconstify(RangeTblEntry *, vrte));

			nrte->values_lists = vlists;
			lfirst(list_nth_cell(copy->rtable, idx)) = nrte;
		}
	}
	return copy != NULL ? copy : q;
}

/* an aggregate of the body whose inputs raise nothing: it raises only while it folds the rows of a group */
static bool
folds_safe_inputs(Query *body, Expr *e)
{
	const Aggref *a = (const Aggref *) e;

	return IsA(e, Aggref) && a->agglevelsup == 0 && !agg_query_expr_may_raise(body, (Node *) list_make3(a->aggdirectargs, a->args, a->aggfilter));
}

bool
sift_cte_check_body(Query *top, const Query *owner, const CommonTableExpr *cte, const List *ancestors,
					const List *parents_top_first, const List *safe_queries, bool force_where_raises, CteBodyRaises *out)
{
	Query	   *body = castNode(Query, cte->ctequery);
	Query	   *chk_body = copyObject(sift_cte_resolve_values_rtes(body, ancestors));
	Query		rest;
	bool		projection_quals;

	sift_agg_strip_checked_jsonb_srfs(chk_body, ancestors, owner, body, cte->ctename);
	rest = *(Query *) copyObject(chk_body);
	/* Caller checked !read->raises_below: every outer CTE referenced inside body was already proven quiet. */
	sift_cte_strip_sublinks((Node *) &rest, false);
	rest.targetList = rest.windowClause = rest.groupClause = rest.distinctClause = rest.sortClause = NIL;
	rest.havingQual = NULL;
	if (rest.jointree != NULL)
		rest.jointree = makeFromExpr(chk_body->jointree->fromlist, NULL);
	out->rest = agg_query_sorts_raise(chk_body) ||
		agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, (Node *) &rest, safe_queries, false) ||
		agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, chk_body->havingQual, safe_queries, true);
	out->where = force_where_raises || (chk_body->jointree != NULL && chk_body->jointree->quals != NULL &&
		agg_cte_body_expr_may_raise_stack(parents_top_first, chk_body, chk_body->jointree->quals, safe_queries, false));
	if (out->where && (chk_body->hasAggs || chk_body->groupClause != NIL || chk_body->groupingSets != NIL || chk_body->havingQual != NULL ||
		chk_body->limitCount != NULL || chk_body->limitOffset != NULL || chk_body->setOperations != NULL || chk_body->hasWindowFuncs || chk_body->distinctClause != NIL))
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
	out->only_hoist_where = out->raising == NULL && out->where && !out->rest &&
		sift_cte_body_only_hoist_where_raises(parents_top_first, ancestors, cte, safe_queries);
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
		return col_reaches_rel_walk(q, stack, castNode(RangeTblRef, n)->rtindex, attno, cx, hop + 1);
	set = castNode(SetOperationStmt, n);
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

bool
sift_cte_col_reaches_rel(const Query *q, const List *stack, Index varno, AttrNumber attno,
						 const Query *owner, const Query *body, const char *name)
{
	return sift_cte_col_reaches_rel_ex(q, stack, varno, attno, NIL, owner, body, name, NIL, varno, NULL, 0, false, false, 0);
}

typedef struct RemapReaderCx { const Query *body; Index reader_varno; int depth; bool plain_cols; bool ok; } RemapReaderCx;

static bool
plain_relation_column(const Query *q, const Expr *expr)
{
	const Var *v = IsA(expr, Var) ? castNode(Var, expr) : NULL;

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

bool
sift_cte_groups_quiet_after_input(const Query *q, List *groups, const Query *body, Index rti)
{
	const List *from = q->jointree->fromlist;

	if (body->jointree->quals == NULL || body->setOperations != NULL || body->groupClause != NIL ||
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

	if (!(q->hasAggs || q->groupClause != NIL) || (!whole && q->groupClause != NIL) || q->groupingSets != NIL ||
		q->setOperations != NULL || q->limitCount != NULL || q->limitOffset != NULL ||
		q->rowMarks != NIL || sift_cte_planner_replaces((Node *) q->targetList, NULL) ||
		sift_cte_planner_replaces(q->havingQual, NULL) || list_length(from) != 1 ||
		!IsA(linitial(from), RangeTblRef) || linitial_node(RangeTblRef, from)->rtindex != (int) rti ||
		(conds != NIL && !(bms_is_subset(raising, folded) && sift_cte_conds_on_folded(conds, rti, folded))))
		return NULL;
	while ((col = bms_next_member(raising, col)) >= 0)
		if (conds != NIL ? sall || bms_is_member(col, read) : sift_cte_col_evaluated(q, rti, col, all, used))
			cols = bms_add_member(cols, col);
	return cols;
}

Bitmapset *
sift_cte_reader_takes_cols(const Query *q, Index rti, bool all, const Bitmapset *used, const Bitmapset *raising)
{
	Bitmapset  *cols = NULL;
	Bitmapset  *res;

	foreach_node(TargetEntry, te, q->targetList)
	{
		const Aggref *a = IsA(te->expr, Aggref) ? (const Aggref *) te->expr : NULL;
		List	   *args = a != NULL && a->aggfilter == NULL && a->agglevelsup == 0 ? a->args : list_make1(te);

		if (sift_cte_kept(te, all, used))
			foreach_node(TargetEntry, arg, args)
				if (IsA(arg->expr, Var) && ((Var *) arg->expr)->varno == (int) rti && ((Var *) arg->expr)->varlevelsup == 0)
					cols = bms_add_member(cols, ((Var *) arg->expr)->varattno);
	}
	res = bms_intersect(cols, raising);
	bms_free(cols);
	return res;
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
