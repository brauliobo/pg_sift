#include "postgres.h"

#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"

#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"

static bool
window_quals_safe(Node *quals)
{
	return !agg_node_has_outer_ref(quals, 0) && !sift_cte_planner_replaces(quals, NULL) &&
		!contain_volatile_functions(quals);
}

static bool
attno_in_all_window_partitions(AttrNumber attno, const Query *sub)
{
	const TargetEntry *te = attno > 0 ? get_tle_by_resno(sub->targetList, attno) : NULL;

	if (te == NULL || te->resjunk)
		return false;
	foreach_node(WindowClause, wc, sub->windowClause)
	{
		bool		in_part = false;

		foreach_node(SortGroupClause, sgc, wc->partitionClause)
			if ((te->ressortgroupref != 0 && sgc->tleSortGroupRef == te->ressortgroupref) ||
				equal(te->expr, get_sortgroupclause_expr(sgc, sub->targetList)))
			{
				in_part = true;
				break;
			}
		if (!in_part)
			return false;
	}
	return true;
}

static bool
map_var_to_win_cols(const Var *v, const Query *const *wraps, const Index *wrap_rtis, int from_wrap, int nwrap, Bitmapset **out)
{
	Bitmapset  *cur;

	if (v->varattno <= 0)
		return false;
	cur = bms_make_singleton(v->varattno);
	for (int i = from_wrap; i < nwrap; i++)
	{
		Bitmapset  *next = NULL;
		int			att = -1;

		while ((att = bms_next_member(cur, att)) >= 0)
		{
			const TargetEntry *te = get_tle_by_resno(wraps[i]->targetList, (AttrNumber) att);
			List	   *vars;

			if (te == NULL || te->resjunk ||
				contain_volatile_functions((Node *) te->expr) ||
				sift_cte_planner_replaces((Node *) te->expr, NULL) ||
				agg_node_has_outer_ref((Node *) te->expr, 0))
				return (bms_free(cur), bms_free(next), false);
			vars = pull_var_clause((Node *) te->expr, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
			if (vars == NIL)
				return (bms_free(cur), bms_free(next), false);
			foreach_node(Var, wv, vars)
			{
				if (wv->varlevelsup != 0 || wv->varno != wrap_rtis[i] || wv->varattno <= 0)
					return (list_free(vars), bms_free(cur), bms_free(next), false);
				next = bms_add_member(next, wv->varattno);
			}
			list_free(vars);
		}
		bms_free(cur);
		cur = next;
	}
	*out = cur;
	return true;
}

typedef struct WindowQuals
{
	const Query *window;
	const Query **wrappers;
	Index	   *wrapper_rtis;
	int			cap;
	int			nwrappers;
	Bitmapset  *seen_cols;
	List	   *seen_exprs;
	bool		simple;
	bool		pushable;
	bool		partition_col;
} WindowQuals;

static bool
window_quals_status(Node *quals, Index rti, int start, WindowQuals *check)
{
	check->simple &= sift_cte_quals_ec_safe(quals, EC_ALLOW_IS_NULL | EC_ALLOW_NON_HASH_OP);
	foreach_ptr(Node, c, make_ands_implicit((Expr *) quals))
	{
		List	   *vars;
		bool		pushable = true;

		if (IsA(c, Const))
			continue;
		vars = pull_var_clause(c, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
		if (vars == NIL)
			return false;
		check->simple &= list_length(vars) == 1;
		foreach_node(Var, v, vars)
		{
			Bitmapset  *cols = NULL;
			int			col = -1;

			if (v->varlevelsup != 0 || v->varno != rti ||
				!map_var_to_win_cols(v, check->wrappers, check->wrapper_rtis, start, check->nwrappers, &cols))
				return (list_free(vars), false);
			while ((col = bms_next_member(cols, col)) >= 0)
			{
				const TargetEntry *te = get_tle_by_resno(check->window->targetList, (AttrNumber) col);

				if (te == NULL || te->resjunk)
					return (bms_free(cols), list_free(vars), false);
				const bool	partition_col = attno_in_all_window_partitions((AttrNumber) col, check->window);

				pushable &= partition_col;
				check->partition_col |= partition_col;
				check->simple &= !contain_window_function((Node *) te->expr);
				if (check->simple)
				{
					check->simple = !bms_is_member(col, check->seen_cols) && !list_member(check->seen_exprs, te->expr);
					check->seen_cols = bms_add_member(check->seen_cols, col);
					check->seen_exprs = lappend(check->seen_exprs, te->expr);
				}
			}
			bms_free(cols);
		}
		list_free(vars);
		check->pushable |= pushable;
	}
	return true;
}

static const Query *
window_input(const Query *q, Index rti, List **stack)
{
	const RangeTblEntry *rte = rt_fetch(rti, q->rtable);
	const Query *sub = NULL;

	if (rte->securityQuals != NIL || rte->lateral)
		return NULL;
	if (rte->rtekind == RTE_SUBQUERY)
		sub = rte->subquery;
	else if (rte->rtekind == RTE_CTE && !rte->self_reference && rte->ctelevelsup < list_length(*stack))
	{
		const Query *owner = list_nth_node(Query, *stack, rte->ctelevelsup);

		foreach_node(CommonTableExpr, cte, owner->cteList)
			if (strcmp(cte->ctename, rte->ctename) == 0 && sift_cte_inlined(cte) && IsA(cte->ctequery, Query))
			{
				sub = castNode(Query, cte->ctequery);
				*stack = list_delete_first_n(*stack, rte->ctelevelsup);
				break;
			}
	}
	if (sub != NULL)
		*stack = lcons(unconstify(Query *, sub), *stack);
	return sub;
}

static bool window_subquery_props_ex(const Query *q, const Query *f, const List *stack, bool whole, uint8 *rt_flags,
									   int nrtable, struct HTAB *folded_cache, bool *post_join_filter);

static bool
window_over_full_join(const Query *q, List **stack, struct HTAB *folded_cache)
{
	const Query *fq;
	Node	   *from;

	check_stack_depth();
	if (q == NULL || q->commandType != CMD_SELECT || q->rowMarks != NIL || q->setOperations != NULL ||
		q->limitCount != NULL || q->limitOffset != NULL || q->hasAggs || q->groupClause != NIL ||
		q->groupingSets != NIL || q->distinctClause != NIL || q->hasTargetSRFs || q->hasSubLinks ||
		contain_volatile_functions((Node *) q) ||
		(fq = sift_cte_folded_query_cached(folded_cache, q)) == NULL ||
		fq->havingQual != NULL || fq->jointree == NULL || list_length(fq->jointree->fromlist) != 1)
		return false;
	if (fq->jointree->quals != NULL)
	{
		bool		sub_post = false;

		return !q->hasWindowFuncs &&
			window_subquery_props_ex(q, fq, *stack, false, NULL, 0, folded_cache, &sub_post);
	}
	from = linitial(fq->jointree->fromlist);
	if (IsA(from, JoinExpr))
		return castNode(JoinExpr, from)->jointype == JOIN_FULL;
	return IsA(from, RangeTblRef) &&
		window_over_full_join(window_input(q, castNode(RangeTblRef, from)->rtindex, stack), stack, folded_cache);
}

static bool
window_subquery_props_ex(const Query *q, const Query *f, const List *stack, bool whole, uint8 *rt_flags,
						 int nrtable, struct HTAB *folded_cache, bool *post_join_filter)
{
	const Query *cur_q = f;
	WindowQuals check = {.simple = true};
	Index		rti, cur_rti;
	List	   *cur_stack;
	bool		full_join = false, valid;

	if (q->limitCount != NULL || q->limitOffset != NULL || f->havingQual != NULL ||
		q->setOperations != NULL || q->rowMarks != NIL || q->hasTargetSRFs ||
		f->jointree == NULL || f->jointree->quals == NULL ||
		list_length(f->jointree->fromlist) != 1 || !IsA(linitial(f->jointree->fromlist), RangeTblRef) ||
		!window_quals_safe(f->jointree->quals))
		return false;
	cur_stack = list_copy(stack);
	cur_rti = rti = linitial_node(RangeTblRef, f->jointree->fromlist)->rtindex;
	while (cur_rti >= 1 && cur_rti <= list_length(cur_q->rtable))
	{
		const Query *sub = window_input(cur_q, cur_rti, &cur_stack);
		const Query *fsub;

		check_stack_depth();
		if (sub == NULL || sub->commandType != CMD_SELECT || sub->rowMarks != NIL ||
			sub->setOperations != NULL || sub->limitCount != NULL || sub->limitOffset != NULL ||
			contain_volatile_functions((Node *) sub) || (fsub = sift_cte_folded_query_cached(folded_cache, sub)) == NULL)
			break;
		if (sub->hasWindowFuncs && sub->windowClause != NIL)
		{
			check.window = sub;
			full_join = post_join_filter != NULL && window_over_full_join(sub, &cur_stack, folded_cache);
			break;
		}
		if (sub->hasAggs || sub->groupClause != NIL || sub->groupingSets != NIL ||
			fsub->havingQual != NULL || sub->hasWindowFuncs || sub->distinctClause != NIL ||
			sub->hasTargetSRFs || sub->hasSubLinks || fsub->jointree == NULL ||
			list_length(fsub->jointree->fromlist) != 1 || !IsA(linitial(fsub->jointree->fromlist), RangeTblRef) ||
			(fsub->jointree->quals != NULL && !window_quals_safe(fsub->jointree->quals)))
			break;
		cur_rti = linitial_node(RangeTblRef, fsub->jointree->fromlist)->rtindex;
		if (check.nwrappers == check.cap)
		{
			check.cap = check.cap == 0 ? 8 : 2 * check.cap;
			check.wrappers = check.wrappers == NULL ? palloc_array(const Query *, check.cap) : repalloc_array(check.wrappers, const Query *, check.cap);
			check.wrapper_rtis = check.wrapper_rtis == NULL ? palloc_array(Index, check.cap) : repalloc_array(check.wrapper_rtis, Index, check.cap);
		}
		check.wrappers[check.nwrappers] = fsub;
		check.wrapper_rtis[check.nwrappers++] = cur_rti;
		cur_q = fsub;
	}
	list_free(cur_stack);
	if (check.window == NULL || (rt_flags != NULL && (rti < 1 || rti > nrtable)))
	{
		if (check.wrappers != NULL)
		{
			pfree(check.wrappers);
			pfree(check.wrapper_rtis);
		}
		return false;
	}
	valid = window_quals_status(f->jointree->quals, rti, 0, &check);
	for (int i = 0; i < check.nwrappers && valid; i++)
		valid = window_quals_status(check.wrappers[i]->jointree->quals, check.wrapper_rtis[i], i + 1, &check);
	bms_free(check.seen_cols);
	list_free(check.seen_exprs);
	if (check.wrappers != NULL)
	{
		pfree(check.wrappers);
		pfree(check.wrapper_rtis);
	}
	/* A postponed proof needs a blocking sort and cannot let a wrapper expose a partition-only predicate. */
	if (!valid || check.pushable || (!check.simple && (!full_join || check.partition_col)))
		return false;
	if (post_join_filter != NULL)
		*post_join_filter = !check.simple;
	if (rt_flags != NULL)
		rt_flags[rti] = RT_UNCOND | (whole ? RT_WHOLE : 0) |
			(q->rowMarks == NIL && q->setOperations == NULL && !sift_cte_planner_replaces((Node *) q->targetList, NULL) &&
			 !sift_cte_planner_replaces(q->havingQual, NULL) ? (RT_UNCOND_W | RT_LOCAL_UNCOND_W) : 0);
	return true;
}

bool
sift_cte_window_subquery_props(const Query *q, const Query *f, const List *stack, bool whole, uint8 *rt_flags, int nrtable,
							   struct HTAB *folded_cache, bool *post_join_filter)
{
	return window_subquery_props_ex(q, f, stack, whole, rt_flags, nrtable, folded_cache, post_join_filter);
}
