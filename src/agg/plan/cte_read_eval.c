/*
 * agg/plan/cte_read_eval.c - column-read extraction, and row-preservation checks for agg/plan/cte_read.c.
 */
#include "postgres.h"

#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_language_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_proc_d.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/prep.h"
#include "parser/parsetree.h"
#include "utils/fmgrprotos.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"

#include "agg/agg.h"
#include "agg/call_raises.h"
#include "agg/jsonb_check.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "core/sift.h"

typedef struct ColRefs
{
	Index		varno;
	int			depth;
	List	   *qstack;
	bool		all, guaranteed;
	struct HTAB *folded_cache;
	Bitmapset  *cols;
} ColRefs;

static bool col_refs_walker(Node *n, ColRefs *c);

static bool
kept_col_refs_walker(Node *n, ColRefs *c)
{
	if (n == NULL || sift_const_list(n))
		return false;
	if (IsA(n, List) || IsA(n, FromExpr) || IsA(n, JoinExpr) || IsA(n, TargetEntry) || IsA(n, CommonTableExpr))
		return expression_tree_walker(n, kept_col_refs_walker, c);
	return (IsA(n, Query) || !sift_cte_planner_replaces(n, NULL)) && col_refs_walker(n, c);
}

static bool
col_refs_walker(Node *n, ColRefs *c)
{
	bool		r;

	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varno == c->varno && v->varlevelsup == c->depth)
		{
			if (v->varattno <= 0) c->all = true;
			else c->cols = bms_add_member(c->cols, v->varattno);
			return false;
		}
		if ((int) v->varlevelsup < list_length(c->qstack))
		{
			const Query *vq = list_nth_node(Query, c->qstack, v->varlevelsup);
			const RangeTblEntry *rte = v->varno >= 1 && v->varno <= list_length(vq->rtable) ? rt_fetch(v->varno, vq->rtable) : NULL;

			if (rte != NULL && rte->rtekind == RTE_JOIN)
			{
				const int	saved_depth = c->depth;
				List	   *saved_qstack = c->qstack;
				List	   *sliced = v->varlevelsup > 0 ? list_copy_tail(saved_qstack, v->varlevelsup) : saved_qstack;

				if (v->varattno < 0 || v->varattno > list_length(rte->joinaliasvars))
				{
					if (sliced != saved_qstack) list_free(sliced);
					c->all = true;
					return false;
				}
				c->depth -= v->varlevelsup; c->qstack = sliced;
				r = col_refs_walker(v->varattno == 0 ? (Node *) rte->joinaliasvars : list_nth(rte->joinaliasvars, v->varattno - 1), c);
				c->qstack = saved_qstack; c->depth = saved_depth;
				if (sliced != saved_qstack) list_free(sliced);
				return r;
			}
		}
		return false;
	}
	if (!IsA(n, Query)) return expression_tree_walker(n, col_refs_walker, c);
	if (c->folded_cache != NULL && (n = (Node *) sift_cte_folded_query_cached(c->folded_cache, (Query *) n)) == NULL)
		return false;
	c->depth++; c->qstack = lcons(n, c->qstack);
	r = query_tree_walker((Query *) n, c->guaranteed ? kept_col_refs_walker : col_refs_walker, c, QTW_IGNORE_JOINALIASES);
	c->qstack = list_delete_first(c->qstack); c->depth--;
	return r;
}

/* Guaranteed reads exclude expressions the planner may replace after this proof. */
Bitmapset *
sift_cte_child_cols_read(Query *q, Index rti, bool all, const Bitmapset *used, bool *all_out,
						struct HTAB *folded_cache, bool guaranteed)
{
	ColRefs		c = {.varno = rti,.qstack = list_make1(q),.folded_cache = folded_cache,.guaranteed = guaranteed};
	bool		(*walk)(Node *, ColRefs *) = guaranteed ? kept_col_refs_walker : col_refs_walker;
	Query		rest = *q;

	foreach_node(TargetEntry, te, q->targetList)
		if (sift_cte_kept(te, all, used))
			walk((Node *) te->expr, &c);
	rest.targetList = NIL;
	query_tree_walker(&rest, walk, &c, QTW_IGNORE_JOINALIASES);
	list_free(c.qstack);
	*all_out = c.all;
	return c.cols;
}

Bitmapset *
sift_cte_cols_read(Query *q, Index rti, bool all, const Bitmapset *used, bool *all_out)
{
	return sift_cte_child_cols_read(q, rti, all, used, all_out, NULL, false);
}

bool
sift_cte_union_all(const Node *n)
{
	const SetOperationStmt *s = (const SetOperationStmt *) n;

	check_stack_depth();
	return IsA(n, RangeTblRef) || (s->op == SETOP_UNION && s->all && sift_cte_union_all(s->larg) && sift_cte_union_all(s->rarg));
}

bool
sift_cte_full_join_reads_both(Node *n, const Bitmapset *readers)
{
	check_stack_depth();
	if (IsA(n, FromExpr))
	{
		foreach_ptr(Node, item, castNode(FromExpr, n)->fromlist)
			if (sift_cte_full_join_reads_both(item, readers))
				return true;
	}
	else if (IsA(n, JoinExpr))
	{
		const JoinExpr *join = castNode(JoinExpr, n);

		if (join->jointype == JOIN_FULL)
		{
			Relids		left = get_relids_in_jointree(join->larg, false, false);
			Relids		right = get_relids_in_jointree(join->rarg, false, false);
			const bool	both = bms_overlap(left, readers) && bms_overlap(right, readers);

			bms_free(left);
			bms_free(right);
			if (both)
				return true;
		}
		return sift_cte_full_join_reads_both(join->larg, readers) || sift_cte_full_join_reads_both(join->rarg, readers);
	}
	return false;
}

static bool
is_col(const Node *e, Index rti, AttrNumber col)
{
	return IsA(e, Var) && ((const Var *) e)->varno == rti && ((const Var *) e)->varattno == col && ((const Var *) e)->varlevelsup == 0;
}

typedef struct AggArg
{
	Index		rti;
	AttrNumber	col;
} AggArg;

/* an aggregate of this level without FILTER that has the column as an argument */
static bool
agg_arg_walker(Node *n, AggArg *a)
{
	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref) && ((Aggref *) n)->agglevelsup == 0 && ((Aggref *) n)->aggfilter == NULL)
		foreach_node(TargetEntry, arg, ((Aggref *) n)->args)
			if (is_col((Node *) arg->expr, a->rti, a->col)) return true;
	return !IsA(n, Query) && expression_tree_walker(n, agg_arg_walker, a);
}

bool
sift_cte_col_evaluated(const Query *q, Index rti, AttrNumber col, bool all, const Bitmapset *used)
{
	AggArg		a = {rti, col};

	foreach_node(SortGroupClause, sgc, q->groupClause)
		if (is_col((Node *) get_sortgroupclause_expr(sgc, q->targetList), rti, col))
			return true;
	foreach_node(TargetEntry, te, q->targetList)
		if (sift_cte_kept(te, all, used) && agg_arg_walker((Node *) te->expr, &a))
			return true;
	return agg_arg_walker(q->havingQual, &a);
}

/* a node PostgreSQL may replace by a value at planning: a parameter of a custom plan, or a sub-select it pulls up into a join */
bool
sift_cte_planner_replaces(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	return IsA(n, Param) || IsA(n, SubLink) || expression_tree_walker(n, sift_cte_planner_replaces, cx);
}

/* the conditions of the reader (folded_query) on its rows: its WHERE, and the parts of its HAVING without an aggregate, which PostgreSQL moves to its WHERE */
List *
sift_cte_reader_conds(const Query *q)
{
	List	   *conds = list_copy(make_ands_implicit((Expr *) q->jointree->quals));

	foreach_ptr(Node, clause, make_ands_implicit((Expr *) q->havingQual))
		if (!contain_agg_clause(clause))
			conds = lappend(conds, clause);
	return conds;
}

/*
 * every condition of the reader (folded_query) reads aggregate columns of the body (folded) and nothing else: PostgreSQL pushes it into the body's HAVING, where
 * it drops groups, not the rows the body folds. A condition it would fold away, or turn into one on a group key, would drop the rows before the body folds them
 */
bool
sift_cte_conds_on_folded(List *conds, Index rti, const Bitmapset *folded)
{
	foreach_ptr(Node, cond, conds)
	{
		ColRefs		c = {.varno = rti};

		col_refs_walker(cond, &c);
		if (c.all || bms_is_empty(c.cols) || !bms_is_subset(c.cols, folded) || sift_cte_planner_replaces(cond, NULL))
			return false;
	}
	return true;
}

/* the query passes on every row it reads: no condition, join or limit, and no HAVING without an aggregate once folded (PostgreSQL makes those a WHERE) */
static bool
keeps_rows(const Query *q)
{
	const FromExpr *from = q->jointree;
	Node	   *having;

	if (((q->limitCount != NULL || q->limitOffset != NULL) && !sift_cte_grouped_bounds_ok(q)) ||
		(from != NULL && (from->quals != NULL || list_length(from->fromlist) > 1 || (from->fromlist != NIL && !IsA(linitial(from->fromlist), RangeTblRef)))) ||
		!sift_cte_fold_spine_expr(q->havingQual, &having))
		return false;
	foreach_ptr(Node, clause, make_ands_implicit((Expr *) having))
		if (!contain_agg_clause(clause))
			return false;
	return true;
}

/* a sub-select PostgreSQL stops reading at the first row that decides it: EXISTS, ANY and ALL */
static bool
stops_early(const Node *n)
{
	return IsA(n, SubLink) && (((const SubLink *) n)->subLinkType == EXISTS_SUBLINK || ((const SubLink *) n)->subLinkType == ANY_SUBLINK ||
							   ((const SubLink *) n)->subLinkType == ALL_SUBLINK);
}

/* a query of the tree, the body aside, drops some of the rows it reads */
bool
sift_cte_drops_rows(Node *n, const Query *body)
{
	if (n == NULL || n == (const Node *) body)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (stops_early(n))
		return true;
	if (!IsA(n, Query))
		return expression_tree_walker(n, sift_cte_drops_rows, (void *) body);
	return !keeps_rows((Query *) n) || query_tree_walker((Query *) n, sift_cte_drops_rows, (void *) body, QTW_IGNORE_JOINALIASES);
}

static bool
float_arith_node_ok(Node *n, Query *q)
{
	if (n == NULL)
		return true;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var) || IsA(n, Const))
		return true;
	if (IsA(n, List))
	{
		foreach_ptr(Node, item, (List *) n)
			if (!float_arith_node_ok(item, q))
				return false;
		return true;
	}
	if (IsA(n, TargetEntry))
		return float_arith_node_ok((Node *) ((const TargetEntry *) n)->expr, q);
	if (IsA(n, FuncExpr) || IsA(n, OpExpr))
	{
		Oid			fid = IsA(n, FuncExpr) ? ((FuncExpr *) n)->funcid : InvalidOid;
		List	   *args = IsA(n, FuncExpr) ? ((FuncExpr *) n)->args : ((OpExpr *) n)->args;

		if (IsA(n, OpExpr))
		{
			set_opfuncid((OpExpr *) n);
			fid = ((OpExpr *) n)->opfuncid;
		}
		switch (fid)
		{
			case F_FLOAT4PL: case F_FLOAT4MI: case F_FLOAT4MUL:
			case F_FLOAT8PL: case F_FLOAT8MI: case F_FLOAT8MUL:
			case F_FLOAT48PL: case F_FLOAT48MI: case F_FLOAT48MUL:
			case F_FLOAT84PL: case F_FLOAT84MI: case F_FLOAT84MUL:
			case F_FLOAT4_INT2: case F_FLOAT4_INT4: case F_FLOAT4_INT8:
			case F_FLOAT8_INT2: case F_FLOAT8_INT4: case F_FLOAT8_INT8:
			case F_FLOAT8_FLOAT4:
				return float_arith_node_ok((Node *) args, q);
			default:
				return !agg_query_expr_may_raise(q, n);
		}
	}
	return !agg_query_expr_may_raise(q, n);
}

bool
sift_cte_float_agg_ok(const Aggref *a, Query *q, bool quiet_args)
{
	Node	   *args = (Node *) list_make3(a->aggdirectargs, a->args, a->aggfilter);

	return a->aggkind == AGGKIND_NORMAL &&
		!agg_sort_raises(a->aggorder, a->args) && !agg_sort_raises(a->aggdistinct, a->args) &&
		(a->aggfnoid == F_SUM_FLOAT4 || a->aggfnoid == F_SUM_FLOAT8 ||
		 a->aggfnoid == F_AVG_FLOAT4 || a->aggfnoid == F_AVG_FLOAT8) &&
		(quiet_args ? !agg_query_expr_may_raise(q, args) : float_arith_node_ok(args, q));
}

typedef struct StripFloatAggCx { Query *q; bool quiet_args; bool stripped; } StripFloatAggCx;

static Node *
strip_safe_aggs(Node *n, StripFloatAggCx *cx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Aggref) && ((const Aggref *) n)->agglevelsup == 0 &&
		sift_cte_float_agg_ok((const Aggref *) n, cx->q, cx->quiet_args))
	{
		cx->stripped |= agg_aggref_raises((const Aggref *) n);
		return sift_cte_agg_result_param((const Aggref *) n);
	}
	return expression_tree_mutator(n, strip_safe_aggs, cx);
}

bool
sift_cte_from_has_full_join(const Node *n)
{
	check_stack_depth();
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = sift_cast_const(JoinExpr, n);

		return j->jointype == JOIN_FULL || sift_cte_from_has_full_join(j->larg) || sift_cte_from_has_full_join(j->rarg);
	}
	if (IsA(n, FromExpr))
		foreach_ptr(Node, child, sift_cast_const(FromExpr, n)->fromlist)
			if (sift_cte_from_has_full_join(child))
				return true;
	return false;
}

static bool
full_join_leaves(Query *q, const Node *n, Bitmapset **leaves)
{
	check_stack_depth();
	if (IsA(n, RangeTblRef))
	{
		*leaves = bms_add_member(*leaves, sift_cast_const(RangeTblRef, n)->rtindex);
		return true;
	}
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = sift_cast_const(JoinExpr, n);

		return j->jointype == JOIN_FULL && !agg_node_has_outer_ref(j->quals, 0) &&
			!sift_cte_planner_replaces(j->quals, NULL) && !contain_volatile_functions(j->quals) &&
			!agg_query_qual_may_raise(q, j->quals) &&
			full_join_leaves(q, j->larg, leaves) && full_join_leaves(q, j->rarg, leaves);
	}
	return false;
}

Bitmapset *
sift_cte_full_join_leaves(const Query *q, const JoinExpr *j)
{
	Bitmapset  *leaves = NULL;

	if (j != NULL && full_join_leaves(unconstify(Query *, q), (const Node *) j, &leaves))
		return leaves;
	bms_free(leaves);
	return NULL;
}

static bool
merged_key_leaves(const Query *q, const Node *n, const Bitmapset *leaves, Bitmapset **covered)
{
	check_stack_depth();
	if (n == NULL)
		return false;
	if (IsA(n, RelabelType))
		return merged_key_leaves(q, (Node *) sift_cast_const(RelabelType, n)->arg, leaves, covered);
	if (IsA(n, CoalesceExpr))
	{
		foreach_ptr(Node, arg, sift_cast_const(CoalesceExpr, n)->args)
			if (!merged_key_leaves(q, arg, leaves, covered))
				return false;
		return true;
	}
	if (IsA(n, Var))
	{
		const Var  *v = sift_cast_const(Var, n);
		const RangeTblEntry *rte;

		if (v->varlevelsup != 0 || v->varattno <= 0)
			return false;
		if (bms_is_member(v->varno, leaves))
		{
			*covered = bms_add_member(*covered, v->varno);
			return true;
		}
		rte = rt_fetch(v->varno, q->rtable);
		if (rte->rtekind == RTE_JOIN && rte->jointype == JOIN_FULL)
			return merged_key_leaves(q, list_nth(rte->joinaliasvars, v->varattno - 1), leaves, covered);
	}
	return false;
}

bool
sift_cte_full_join_merged_nonnull_ok(Query *q, const Bitmapset *leaves)
{
	Node	   *quals = q->jointree->quals;

	if (bms_is_empty(leaves) || agg_node_has_outer_ref(quals, 0) || sift_cte_planner_replaces(quals, NULL) ||
		contain_volatile_functions(quals) || agg_query_qual_may_raise(q, quals))
		return false;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) quals))
	{
		const NullTest *test;
		Bitmapset  *covered = NULL;
		bool		ok;

		if (IsA(c, Const) && !castNode(Const, c)->constisnull && DatumGetBool(castNode(Const, c)->constvalue))
			continue;
		if (!IsA(c, NullTest))
			return false;
		test = castNode(NullTest, c);
		ok = test->nulltesttype == IS_NOT_NULL && !test->argisrow &&
			merged_key_leaves(q, (Node *) test->arg, leaves, &covered) && bms_equal(leaves, covered);
		bms_free(covered);
		if (!ok)
			return false;
	}
	return true;
}

static bool
writes_or_locks(Node *n, void *cx)
{
	if (n == NULL) return false;
	SIFT_SKIP_CONST_LIST(n, false);
	return !IsA(n, Query) ? expression_tree_walker(n, writes_or_locks, cx)
		: ((Query *) n)->commandType != CMD_SELECT || ((Query *) n)->rowMarks != NIL || query_tree_walker((Query *) n, writes_or_locks, cx, 0);
}

static bool
outer_selfref(Node *n, Index *depth)
{
	bool		r;

	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, RangeTblEntry))
		return ((RangeTblEntry *) n)->rtekind == RTE_CTE && ((RangeTblEntry *) n)->self_reference && ((RangeTblEntry *) n)->ctelevelsup >= *depth;
	if (!IsA(n, Query))
		return expression_tree_walker(n, outer_selfref, depth);
	(*depth)++; r = query_tree_walker((Query *) n, outer_selfref, depth, QTW_EXAMINE_RTES_BEFORE); (*depth)--;
	return r;
}

bool
sift_cte_body_may_raise(Query *chk)
{
	Query	   *clean = sift_agg_has_jsonb_srf(chk) ? copyObject(chk) : chk;
	Query		rest;

	if (clean != chk)
		sift_agg_strip_checked_jsonb_srfs(clean, NIL, NULL, NULL, NULL);
	if (!agg_cte_query_may_raise((Node *) clean))
		return false;
	if (clean->jointree == NULL || clean->jointree->quals == NULL || agg_query_sorts_raise(clean))
		return true;
	rest = *clean;
	rest.targetList = rest.windowClause = rest.groupClause = rest.distinctClause = rest.sortClause = NIL; rest.havingQual = NULL;
	return agg_cte_query_may_raise((Node *) &rest) || agg_query_expr_may_raise(clean, (Node *) list_make2(clean->targetList, clean->havingQual));
}

bool
sift_cte_inlined(const CommonTableExpr *cte)
{
	Index		depth = 0;

	return (cte->ctematerialized == CTEMaterializeNever || (cte->ctematerialized == CTEMaterializeDefault && cte->cterefcount == 1)) && !cte->cterecursive && !writes_or_locks(cte->ctequery, NULL) && (cte->cterefcount <= 1 || !outer_selfref(cte->ctequery, &depth)) && !contain_volatile_functions(cte->ctequery);
}

bool
sift_cte_is_jsonb_srf_oid(Oid funcid)
{ return sift_agg_jsonb_srf_want_type(funcid) != NULL || funcid == F_JSONB_TO_RECORDSET || funcid == F_JSONB_TO_RECORD; }

bool
sift_cte_body_filters(const Query *body)
{
	return body->hasSubLinks || body->havingQual != NULL || body->limitCount != NULL ||
		body->limitOffset != NULL || body->setOperations != NULL || body->groupClause != NIL ||
		body->groupingSets != NIL || body->distinctClause != NIL || body->hasWindowFuncs ||
		(body->jointree != NULL &&
		 (body->jointree->quals != NULL || list_length(body->jointree->fromlist) != 1 ||
		  !IsA(linitial(body->jointree->fromlist), RangeTblRef))) ||
		list_length(body->rtable) != 1 || linitial_node(RangeTblEntry, body->rtable)->rtekind != RTE_RELATION;
}

static bool
join_quals_raise_walker(Node *n, Query *chk)
{
	if (n == NULL) return false;
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;
		return (j->quals != NULL && agg_query_qual_may_raise(chk, j->quals)) ||
			join_quals_raise_walker(j->larg, chk) || join_quals_raise_walker(j->rarg, chk);
	}
	if (IsA(n, FromExpr))
		foreach_ptr(Node, item, ((const FromExpr *) n)->fromlist)
			if (join_quals_raise_walker(item, chk)) return true;
	return false;
}

static void
append_fence_rtis(const Query *q, const Bitmapset *rtis, List **out)
{
	for (int rti = -1; (rti = bms_next_member(rtis, rti)) >= 0;)
		if (rti >= 1 && rti <= list_length(q->rtable)) *out = list_append_unique_ptr(*out, rt_fetch(rti, q->rtable));
}

static bool
any_sublink_walker(Node *n, void *cx)
{
	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, SubLink)) return ((const SubLink *) n)->subLinkType == ANY_SUBLINK;
	return !IsA(n, Query) && expression_tree_walker(n, any_sublink_walker, cx);
}

void
sift_cte_record_lat_fence(const Query *q, const Bitmapset *uncond_reach_rtis,
						  const Query *body, bool only_hoist_where, bool is_jsonb,
						  List **fence_rtes, List **deferred_fence_rtes)
{
	const bool	semi = body->hasSubLinks && body->jointree != NULL && any_sublink_walker(body->jointree->quals, NULL);
	const bool	hard = semi || body->havingQual != NULL || body->limitCount != NULL ||
		body->limitOffset != NULL || body->setOperations != NULL || body->groupClause != NIL ||
		body->groupingSets != NIL || body->distinctClause != NIL || body->hasWindowFuncs;
	const bool	need = body->hasSubLinks || hard ||
		(body->jointree != NULL &&
		 (list_length(body->jointree->fromlist) != 1 ||
		  !IsA(linitial(body->jointree->fromlist), RangeTblRef))) ||
		list_length(body->rtable) != 1 ||
		linitial_node(RangeTblEntry, body->rtable)->rtekind != RTE_RELATION;

	(void) only_hoist_where;
	if (need)
		append_fence_rtis(q, uncond_reach_rtis, is_jsonb ? deferred_fence_rtes : fence_rtes);
}

static bool
uncorr_scalar_sublink_walker(Node *n, void *cx)
{
	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, SubLink))
	{
		const SubLink *sl = (const SubLink *) n;

		return sl->subLinkType != EXPR_SUBLINK || sift_agg_has_outer_vars(sl->subselect, 1) ||
			uncorr_scalar_sublink_walker(sl->testexpr, cx);
	}
	return IsA(n, Query) || expression_tree_walker(n, uncorr_scalar_sublink_walker, cx);
}

static Node *
strip_expr_sublink_mutator(Node *n, void *cx)
{
	if (n == NULL) return NULL;
	if (IsA(n, SubLink) && ((const SubLink *) n)->subLinkType == EXPR_SUBLINK)
		return sift_cte_placeholder_param(exprType(n), exprTypmod(n), exprCollation(n));
	return IsA(n, Query) ? n : expression_tree_mutator(n, strip_expr_sublink_mutator, cx);
}

static bool
expr_refs_rtis(Node *expr, const Bitmapset *reach_rtis, const Bitmapset *jsonb_rtis, bool *only_jsonb)
{
	Relids		vnos = pull_varnos(NULL, expr);
	bool		ok = !bms_is_empty(vnos) && bms_overlap(vnos, reach_rtis);

	if (ok && only_jsonb != NULL &&
		(jsonb_rtis == NULL || !bms_is_subset(vnos, jsonb_rtis) ||
		 sift_cte_planner_replaces(expr, NULL) || sift_agg_has_outer_vars(expr, 0)))
		*only_jsonb = false;
	bms_free(vnos);
	return ok;
}

static bool
has_level0_agg_walker(Node *n, void *cx)
{
	if (n == NULL) return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref)) return ((const Aggref *) n)->agglevelsup == 0 || expression_tree_walker(n, has_level0_agg_walker, cx);
	return !IsA(n, Query) && !IsA(n, SubLink) && expression_tree_walker(n, has_level0_agg_walker, cx);
}

typedef struct PreaggRaiseCx { Query *chk; bool skip_plain_agg; bool skip_float_agg; bool quiet_args; } PreaggRaiseCx;

static bool
expr_has_preagg_raise(Node *n, PreaggRaiseCx *cx)
{
	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref) && ((const Aggref *) n)->agglevelsup == 0)
	{
		const Aggref *a = (const Aggref *) n;

		if ((cx->skip_plain_agg && a->aggfilter == NULL && a->aggdirectargs == NIL &&
			 !contain_volatile_functions((Node *) a->args) && !sift_cte_planner_replaces((Node *) a->args, NULL)) ||
			(cx->skip_float_agg && sift_cte_float_agg_ok(a, cx->chk, cx->quiet_args)))
			return false;
		return agg_query_expr_may_raise(cx->chk, n);
	}
	if (IsA(n, SubLink) || !has_level0_agg_walker(n, NULL))
		return agg_query_expr_may_raise(cx->chk, n);
	return expression_tree_walker(n, expr_has_preagg_raise, cx);
}

static bool
tlist_raising_ok(Query *chk, const Query *f, const List *raw_tlist, bool uncond, bool where_raises, bool filters, bool check_plain_agg,
				 bool has_uncond_reach, const Bitmapset *reach_rtis, const Bitmapset *jsonb_rtis,
				 bool *need_fence, bool *only_jsonb)
{
	ListCell   *lc;
	const bool	single_rel_no_qual = uncond && chk->hasAggs && chk->havingQual == NULL && chk->jointree != NULL &&
		chk->jointree->quals == NULL && list_length(chk->jointree->fromlist) == 1 && IsA(linitial(chk->jointree->fromlist), RangeTblRef) &&
		bms_is_member(linitial_node(RangeTblRef, chk->jointree->fromlist)->rtindex, reach_rtis);
	PreaggRaiseCx pcx = {.chk = chk,.skip_plain_agg = single_rel_no_qual && !check_plain_agg,
		.skip_float_agg = true};

	*need_fence = false; *only_jsonb = true;
	if (list_length(chk->targetList) != list_length(f->targetList) ||
		list_length(raw_tlist) != list_length(chk->targetList))
		return false;
	foreach(lc, chk->targetList)
	{
		TargetEntry *te = lfirst_node(TargetEntry, lc);
		const TargetEntry *raw_te = list_nth_node(TargetEntry, raw_tlist, foreach_current_index(lc));
		const TargetEntry *orig = list_nth_node(TargetEntry, f->targetList, foreach_current_index(lc));

		if (!agg_query_expr_may_raise(chk, (Node *) te->expr)) continue;
		if (chk->hasAggs && !expr_has_preagg_raise((Node *) raw_te->expr, &pcx)) continue;
		if (expr_refs_rtis((Node *) te->expr, reach_rtis, jsonb_rtis, only_jsonb))
		{
			if ((!has_uncond_reach && where_raises) || (!uncond && !filters)) return false;
			*need_fence = true; continue;
		}
		if (!has_uncond_reach) return false;
		if (!chk->hasAggs || !uncond || contain_vars_of_level((Node *) orig->expr, 0) ||
			uncorr_scalar_sublink_walker((Node *) orig->expr, NULL) ||
			agg_query_expr_may_raise(chk, strip_expr_sublink_mutator((Node *) te->expr, NULL)))
			return false;
	}
	return true;
}

static bool
cte_projects_plain_column(const Query *q, const List *stack, const TargetEntry *te, int depth)
{
	const Var  *var;
	const Query *sub;
	List	   *sub_stack;
	bool		plain;

	if (depth > 16 || te == NULL || te->resjunk || !IsA(te->expr, Var))
		return false;
	var = castNode(Var, te->expr);
	if (var->varlevelsup != 0 || var->varno < 1 || var->varno > list_length(q->rtable))
		return false;
	if (rt_fetch(var->varno, q->rtable)->rtekind == RTE_RELATION)
		return true;
	if (var->varattno <= 0 || !sift_cte_rte_subquery(q, stack, var->varno, true, &sub, &sub_stack))
		return false;
	plain = sub->commandType == CMD_SELECT && sub->setOperations == NULL &&
		cte_projects_plain_column(sub, sub_stack, get_tle_by_resno(sub->targetList, var->varattno), depth + 1);
	list_free(sub_stack);
	return plain;
}

static bool
cte_projects_derived_columns(const Query *body, const List *parents_top_first)
{
	List	   *stack = NIL;
	bool		derived = false;

	foreach_ptr(Query, parent, parents_top_first)
		stack = lcons(parent, stack);
	stack = lcons(unconstify(Query *, body), stack);
	foreach_node(TargetEntry, te, body->targetList)
		if (!te->resjunk && !cte_projects_plain_column(body, stack, te, 0))
		{
			derived = true;
			break;
		}
	list_free(stack);
	return derived;
}

static bool
passthrough_wrapper_query(const Query *q)
{
	return q->setOperations == NULL && !q->hasAggs && q->groupClause == NIL && q->groupingSets == NIL &&
		!q->hasWindowFuncs && !q->hasTargetSRFs && q->havingQual == NULL && q->distinctClause == NIL &&
		q->limitCount == NULL && q->limitOffset == NULL && q->jointree != NULL &&
		q->jointree->quals == NULL && list_length(q->jointree->fromlist) == 1 &&
		IsA(linitial(q->jointree->fromlist), RangeTblRef);
}

static int
count_union_arms(const Query *uq, const Node *n)
{
	const SetOperationStmt *s;

	if (n == NULL)
		return 0;
	if (IsA(n, RangeTblRef))
	{
		const Index rti = ((const RangeTblRef *) n)->rtindex;
		const RangeTblEntry *rte = rti >= 1 && rti <= list_length(uq->rtable) ? rt_fetch(rti, uq->rtable) : NULL;
		const Query *sub = rte != NULL && rte->rtekind == RTE_SUBQUERY ? rte->subquery : NULL;

		while (sub != NULL && sub->setOperations == NULL && passthrough_wrapper_query(sub) &&
			   sub->jointree != NULL && sub->jointree->fromlist != NIL)
		{
			const Index srti = linitial_node(RangeTblRef, sub->jointree->fromlist)->rtindex;
			const RangeTblEntry *srte = srti >= 1 && srti <= list_length(sub->rtable) ? rt_fetch(srti, sub->rtable) : NULL;

			sub = srte != NULL && srte->rtekind == RTE_SUBQUERY ? srte->subquery : NULL;
		}
		if (sub != NULL && sub->setOperations != NULL && sift_cte_union_all(sub->setOperations))
			return count_union_arms(sub, sub->setOperations);
		return 1;
	}
	Assert(IsA(n, SetOperationStmt));
	s = (const SetOperationStmt *) n;
	return count_union_arms(uq, s->larg) + count_union_arms(uq, s->rarg);
}

void
sift_cte_note_exact_reader(const Query *q, const List *stack, int readers,
						   const Query **union_owner, int *union_arms, bool *mixed_readers)
{
	const Query *owner_q = NULL;
	bool		in_union = q->hasAggs && q->groupClause != NIL && list_length(stack) >= 2;
	int			lvl = 1;

	while (in_union && lvl < list_length(stack))
	{
		const Query *uq = list_nth_node(Query, stack, lvl);

		if (uq->setOperations != NULL && sift_cte_union_all(uq->setOperations))
		{
			owner_q = uq;
			lvl++;
		}
		else if (passthrough_wrapper_query(uq))
			lvl++;
		else
			break;
	}
	in_union = owner_q != NULL;
	if (readers == 1)
	{
		*union_owner = in_union ? owner_q : NULL;
		*union_arms = in_union ? count_union_arms(owner_q, owner_q->setOperations) : 0;
	}
	else if (in_union != (*union_owner != NULL) || (in_union && *union_owner != owner_q))
		*mixed_readers = true;
}

static bool
subq_has_lateral_jsonb_srf(const Query *subq)
{
	ListCell   *lc;

	if (subq == NULL || subq->hasAggs || subq->groupClause != NIL)
		return false;
	foreach(lc, subq->rtable)
	{
		const RangeTblEntry *srte = lfirst_node(RangeTblEntry, lc);

		if (srte->rtekind == RTE_FUNCTION && srte->lateral && list_length(srte->functions) == 1)
		{
			const Node *fe = linitial_node(RangeTblFunction, srte->functions)->funcexpr;

			if (IsA(fe, FuncExpr) && sift_cte_is_jsonb_srf_oid(((const FuncExpr *) fe)->funcid))
				return true;
		}
	}
	return false;
}

bool
sift_cte_quiet_own_raises_ok(const Query *q, const Query *f, bool uncond, bool where_raises,
							 bool exact_where, const Bitmapset *uncond_reach_rtis, const Bitmapset *all_read_rtis,
							 bool inline_dimension, const List *stack, const List *parents_top_first, const Query *owner,
							 const Query *body, const char *name, const List *safe_queries,
							 List **fence_rtes, List **deferred_fence_rtes, bool *where_float_fold)
{
	Query	   *chk;
	Query		no_quals;
	List	   *raw_tlist;
	ListCell   *lc;
	Bitmapset  *reach_rtis, *jsonb_rtis = NULL;
	bool		ok = true;
	const bool	filters = sift_cte_body_filters(body);
	/* Pull-up can substitute a projected constant before the reader runs. */
	const bool	check_plain_agg = inline_dimension || cte_projects_derived_columns(body, parents_top_first);
	const bool	fence_raises = check_plain_agg || filters;

	const bool	grouped_bounds = sift_cte_grouped_bounds_ok(f);
	Node	   *raw_having;

	if (f->setOperations != NULL || ((f->limitCount != NULL || f->limitOffset != NULL) && !grouped_bounds) || f->rowMarks != NIL)
		return false;
	chk = copyObject(unconstify(Query *, f));
	sift_agg_strip_checked_jsonb_srfs(chk, list_copy_tail(stack, 1), owner, body, name);
	sift_cte_strip_sublinks((Node *) chk, true);
	raw_tlist = chk->targetList;
	raw_having = chk->havingQual;
	if (!where_raises || uncond || exact_where)
	{
		StripFloatAggCx cx = {.q = chk,.quiet_args = where_raises};

		chk->targetList = (List *) strip_safe_aggs((Node *) chk->targetList, &cx);
		if (where_raises)
			*where_float_fold = cx.stripped;
		if (!where_raises || (uncond && grouped_bounds))
			chk->havingQual = strip_safe_aggs(chk->havingQual, &cx);
	}
	no_quals = *chk;
	no_quals.jointree = NULL;
	reach_rtis = bms_copy(all_read_rtis);
	if (chk->jointree != NULL && join_quals_raise_walker((Node *) chk->jointree, chk))
		ok = false;
	foreach(lc, chk->rtable)
	{
		const RangeTblEntry *rte = lfirst_node(RangeTblEntry, lc);

		if (!ok) break;
		if (rte->rtekind == RTE_FUNCTION)
		{
			const int	rti = foreach_current_index(lc) + 1;
			bool		is_jsonb = false;
			const bool	fn_raises = agg_query_expr_may_raise(&no_quals, (Node *) rte->functions);
			const RangeTblFunction *rtf = list_length(rte->functions) == 1 ? linitial_node(RangeTblFunction, rte->functions) : NULL;
			const bool	exact_srf = exact_where && rtf != NULL && IsA(rtf->funcexpr, FuncExpr) &&
				sift_cte_is_jsonb_srf_oid(((const FuncExpr *) rtf->funcexpr)->funcid);

			if (exact_srf)
			{
				reach_rtis = bms_add_member(reach_rtis, rti);
				jsonb_rtis = bms_add_member(jsonb_rtis, rti);
				continue;
			}
			if (!fn_raises && (!rte->lateral || rte->securityQuals != NIL || rti > list_length(f->rtable)))
				continue;
			if (!rte->lateral || rte->securityQuals != NIL || rti > list_length(f->rtable) ||
				!sift_cte_lateral_fn_after_body_ok(f, rt_fetch(rti, f->rtable), uncond_reach_rtis, stack,
												   parents_top_first, owner, body, name, safe_queries,
												   where_raises && !exact_where, &is_jsonb))
			{
				if (fn_raises) ok = false;
				continue;
			}
			reach_rtis = bms_add_member(reach_rtis, rti);
			if (is_jsonb) jsonb_rtis = bms_add_member(jsonb_rtis, rti);
			if (fn_raises && fence_raises) append_fence_rtis(q, all_read_rtis, is_jsonb ? deferred_fence_rtes : fence_rtes);
		}
		else if (bms_is_member(foreach_current_index(lc) + 1, all_read_rtis) &&
				 foreach_current_index(lc) < list_length(q->rtable) &&
				 rt_fetch(foreach_current_index(lc) + 1, q->rtable)->rtekind == RTE_SUBQUERY)
		{
			const int	rti = foreach_current_index(lc) + 1;

			if (subq_has_lateral_jsonb_srf(rt_fetch(rti, q->rtable)->subquery))
				jsonb_rtis = bms_add_member(jsonb_rtis, rti);
		}
		else if (rte->rtekind == RTE_JOIN && (rte->jointype == JOIN_LEFT || rte->jointype == JOIN_INNER))
		{
			if (jsonb_rtis != NULL)
				jsonb_rtis = bms_add_member(jsonb_rtis, foreach_current_index(lc) + 1);
		}
		else if ((rte->rtekind != RTE_SUBQUERY && rte->rtekind != RTE_CTE && agg_rte_raises_itself(rte)) ||
				 agg_query_expr_may_raise(&no_quals, (Node *) list_make4(rte->values_lists, rte->securityQuals,
																		 rte->tablesample, rte->tablefunc)) ||
				 (sift_rte_groupexprs(rte) != NIL && agg_query_qual_may_raise(chk, (Node *) sift_rte_groupexprs(rte))))
			ok = false;
	}
	if (ok && chk->jointree != NULL && chk->jointree->quals != NULL &&
		agg_query_qual_may_raise(chk, chk->jointree->quals))
	{
		if (where_raises || !uncond || bms_is_empty(uncond_reach_rtis)) ok = false;
		foreach_ptr(Node, c, make_ands_implicit((Expr *) chk->jointree->quals))
			if (ok && agg_query_qual_may_raise(chk, c) && !expr_refs_rtis(c, reach_rtis, NULL, NULL)) ok = false;
		if (ok && fence_raises) append_fence_rtis(q, all_read_rtis, fence_rtes);
	}
	if (ok && (agg_query_sorts_raise(chk) || (chk->havingQual != NULL && agg_query_expr_may_raise(chk, chk->havingQual) &&
		!(!where_raises && uncond && grouped_bounds && !expr_has_preagg_raise(raw_having, &(PreaggRaiseCx) {.chk = chk, .skip_float_agg = true, .quiet_args = where_raises})))))
		ok = false;
	if (ok && agg_query_expr_may_raise(chk, (Node *) chk->targetList))
	{
		bool		need_fence = false, only_jsonb = true;

		if ((where_raises && !exact_where) ||
			!tlist_raising_ok(chk, f, raw_tlist, uncond, where_raises, filters, check_plain_agg,
							  !bms_is_empty(uncond_reach_rtis), reach_rtis, jsonb_rtis, &need_fence, &only_jsonb))
			ok = false;
		else if (need_fence && fence_raises && !exact_where)
			append_fence_rtis(q, all_read_rtis, only_jsonb ? deferred_fence_rtes : fence_rtes);
	}
	bms_free(reach_rtis); bms_free(jsonb_rtis);
	return ok;
}

bool
sift_cte_postagg_mat_dep_ok(const Query *f, const List *stack, const Query *owner,
							const Query *body, const char *name, bool where_raises)
{
	Query	   *chk;
	List	   *raw_tlist;
	ListCell   *lc;
	StripFloatAggCx fcx;
	PreaggRaiseCx pcx;

	if (!f->hasAggs || f->havingQual != NULL || (f->sortClause != NIL && agg_query_sorts_raise(unconstify(Query *, f))) ||
		((f->limitCount != NULL || f->limitOffset != NULL) && !sift_cte_grouped_bounds_ok(f)) ||
		f->setOperations != NULL || f->rowMarks != NIL)
		return false;
	chk = copyObject(unconstify(Query *, f));
	sift_agg_strip_checked_jsonb_srfs(chk, list_copy_tail(stack, 1), owner, body, name);
	sift_cte_strip_sublinks((Node *) chk, true);
	raw_tlist = chk->targetList;
	fcx = (StripFloatAggCx) {.q = chk,.quiet_args = where_raises};
	chk->targetList = (List *) strip_safe_aggs((Node *) chk->targetList, &fcx);
	pcx = (PreaggRaiseCx) {.chk = chk,.skip_plain_agg = false,.skip_float_agg = true,.quiet_args = where_raises};
	foreach(lc, chk->targetList)
	{
		const TargetEntry *te = lfirst_node(TargetEntry, lc);
		const TargetEntry *raw_te = list_nth_node(TargetEntry, raw_tlist, foreach_current_index(lc));

		if (agg_query_expr_may_raise(chk, (Node *) te->expr) &&
			expr_has_preagg_raise((Node *) raw_te->expr, &pcx))
			return false;
	}
	return true;
}
