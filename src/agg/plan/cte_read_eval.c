/*
 * agg/plan/cte_read_eval.c - query folding, column-read extraction, and row-preservation checks for agg/plan/cte_read.c.
 */
#include "postgres.h"

#include "access/parallel.h"
#include "access/transam.h"
#include "access/xact.h"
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
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "core/sift.h"
#include "core/subxact.h"

typedef struct FoldConstsCtx { Node *n; Node *out; } FoldConstsCtx;

static void fold_consts_cb(void *arg) { FoldConstsCtx *ctx = arg; ctx->out = eval_const_expressions(NULL, ctx->n); }
static bool
has_user_func_walker(Node *n, void *cx)
{
	return n != NULL && !sift_const_list(n) &&
		((IsA(n, FuncExpr) && ((const FuncExpr *) n)->funcid >= FirstNormalObjectId) ||
		 ((IsA(n, OpExpr) || IsA(n, DistinctExpr) || IsA(n, NullIfExpr)) && ((const OpExpr *) n)->opno >= FirstNormalObjectId) ||
		 (IsA(n, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) n)->opno >= FirstNormalObjectId) ||
		 (IsA(n, CoerceViaIO) && ((const CoerceViaIO *) n)->resulttype >= FirstNormalObjectId) ||
		 (IsA(n, Query) ? cx != NULL : expression_tree_walker(n, has_user_func_walker, cx)));
}

/* Fold in a subtransaction, as even a branch the outer planner can drop may raise here. */
static bool
fold_consts(Node *n, Node **out, bool spine, int depth)
{
	FoldConstsCtx ctx = {.n = n,.out = n};
	ErrorData  *e;

	*out = n;
	if (spine && n != NULL && (sift_cte_planner_replaces(n, NULL) || agg_node_has_outer_ref(n, depth) ||
				  contain_volatile_functions(n) || !sift_cte_no_sql_func(n)))
		return false;
	if (n == NULL || has_user_func_walker(n, spine ? &spine : NULL))
		return n == NULL || !spine;
	if (IsParallelWorker() || !IsTransactionState())
		return false;
	e = sift_run_in_subxact(fold_consts_cb, &ctx, NULL, NULL, 0);
	if (e != NULL)
		return (FreeErrorData(e), false);
	*out = ctx.out;
	return true;
}

bool sift_cte_fold_consts(Node *n, Node **out) { return fold_consts(n, out, false, 0); }
bool sift_cte_fold_spine_expr_at_depth(Node *n, Node **out, int depth) { return fold_consts(n, out, true, depth); }
bool sift_cte_fold_spine_expr(Node *n, Node **out) { return sift_cte_fold_spine_expr_at_depth(n, out, 0); }

/* q with its outputs, WHERE and HAVING folded (sift_cte_fold_consts), the parts the planner keeps of them; NULL when folding raised */
Query *
sift_cte_folded_query(const Query *q)
{
	Query	   *f;
	List	   *parts;

	if (!sift_cte_fold_consts((Node *) list_make3(q->targetList, q->jointree->quals, q->havingQual), (Node **) &parts))
		return NULL;
	f = palloc(sizeof(Query));
	*f = *q;
	f->targetList = linitial(parts);
	f->jointree = makeFromExpr(q->jointree->fromlist, lsecond(parts));
	f->havingQual = lthird(parts);
	return f;
}

typedef struct ColRefs
{
	Index		varno;
	int			depth;
	List	   *qstack;
	bool		all;
	Bitmapset  *cols;
} ColRefs;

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
	c->depth++; c->qstack = lcons(n, c->qstack);
	r = query_tree_walker((Query *) n, col_refs_walker, c, QTW_IGNORE_JOINALIASES);
	c->qstack = list_delete_first(c->qstack); c->depth--;
	return r;
}

/* the output columns of the subquery at rti that q reads in the parts of it the planner keeps (*all_out: the whole row) */
Bitmapset *
sift_cte_cols_read(Query *q, Index rti, bool all, const Bitmapset *used, bool *all_out)
{
	ColRefs		c = {.varno = rti,.qstack = list_make1(q)};
	Query		rest = *q;

	foreach_node(TargetEntry, te, q->targetList)
		if (sift_cte_kept(te, all, used))
			col_refs_walker((Node *) te->expr, &c);
	rest.targetList = NIL;
	query_tree_walker(&rest, col_refs_walker, &c, QTW_IGNORE_JOINALIASES);
	list_free(c.qstack);
	*all_out = c.all;
	return c.cols;
}

bool
sift_cte_union_all(const Node *n)
{
	const SetOperationStmt *s = (const SetOperationStmt *) n;

	return IsA(n, RangeTblRef) || (s->op == SETOP_UNION && s->all && sift_cte_union_all(s->larg) && sift_cte_union_all(s->rarg));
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

	if (q->limitCount != NULL || q->limitOffset != NULL ||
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
sift_cte_float_agg_ok(const Aggref *a, Query *q)
{
	return a->aggkind == AGGKIND_NORMAL &&
		!agg_sort_raises(a->aggorder, a->args) && !agg_sort_raises(a->aggdistinct, a->args) &&
		(a->aggfnoid == F_SUM_FLOAT4 || a->aggfnoid == F_SUM_FLOAT8 ||
		 a->aggfnoid == F_AVG_FLOAT4 || a->aggfnoid == F_AVG_FLOAT8) &&
		float_arith_node_ok((Node *) list_make3(a->aggdirectargs, a->args, a->aggfilter), q);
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

bool
sift_cte_window_quals_status(Node *quals, Index rti, const Query *const *wraps, const Index *wrap_rtis,
							 int from_wrap, int nwrap, const Query *win_sub, bool *any_pushable)
{
	foreach_ptr(Node, c, make_ands_implicit((Expr *) quals))
	{
		List	   *vars;
		bool		c_push = true;

		if (IsA(c, Const))
			continue;
		vars = pull_var_clause(c, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
		if (vars == NIL)
			return false;
		foreach_node(Var, v, vars)
		{
			Bitmapset  *win_atts = NULL;
			int			att = -1;

			if (v->varlevelsup != 0 || v->varno != rti ||
				!map_var_to_win_cols(v, wraps, wrap_rtis, from_wrap, nwrap, &win_atts))
				return (list_free(vars), false);
			while ((att = bms_next_member(win_atts, att)) >= 0)
			{
				const TargetEntry *te = get_tle_by_resno(win_sub->targetList, (AttrNumber) att);

				if (te == NULL || te->resjunk || contain_window_function((Node *) te->expr))
					return (bms_free(win_atts), list_free(vars), false);
				c_push &= attno_in_all_window_partitions((AttrNumber) att, win_sub);
			}
			bms_free(win_atts);
		}
		list_free(vars);
		*any_pushable |= c_push;
	}
	return true;
}

static bool
coalesce_covers_both(const CoalesceExpr *ce, Relids lrels, Relids rrels)
{
	bool		has_l = false, has_r = false;

	if (contain_volatile_functions((Node *) ce) || sift_cte_planner_replaces((Node *) ce, NULL) || agg_node_has_outer_ref((Node *) ce, 0))
		return false;
	foreach_ptr(Node, a, ce->args)
	{
		const Var  *v;

		while (a != NULL && IsA(a, RelabelType))
			a = (Node *) ((const RelabelType *) a)->arg;
		if (a == NULL || !IsA(a, Var))
			return false;
		v = (const Var *) a;
		if (v->varlevelsup != 0 || v->varattno <= 0)
			return false;
		if (bms_is_member(v->varno, lrels))
			has_l = true;
		else if (bms_is_member(v->varno, rrels))
			has_r = true;
		else
			return false;
	}
	return has_l && has_r;
}

bool
sift_cte_full_join_merged_nonnull_ok(const Query *q, const Query *f, const JoinExpr *j)
{
	const RangeTblEntry *rte;
	Relids		lrels, rrels;
	bool		ok = true;

	if (j->jointype != JOIN_FULL || j->rtindex < 1 || j->rtindex > list_length(f->rtable))
		return false;
	rte = rt_fetch(j->rtindex, f->rtable);
	if (rte->rtekind != RTE_JOIN || rte->jointype != JOIN_FULL ||
		agg_node_has_outer_ref(f->jointree->quals, 0) || sift_cte_planner_replaces(f->jointree->quals, NULL) ||
		contain_volatile_functions(f->jointree->quals) || agg_query_qual_may_raise(unconstify(Query *, f), f->jointree->quals) ||
		(j->quals != NULL && (agg_node_has_outer_ref(j->quals, 0) || sift_cte_planner_replaces(j->quals, NULL) || contain_volatile_functions(j->quals))))
		return false;
	lrels = get_relids_in_jointree(j->larg, true, true);
	rrels = get_relids_in_jointree(j->rarg, true, true);
	foreach_ptr(Node, c, make_ands_implicit((Expr *) f->jointree->quals))
	{
		Node	   *arg = IsA(c, NullTest) ? (Node *) ((const NullTest *) c)->arg : NULL;

		if (IsA(c, Const) && !((const Const *) c)->constisnull && DatumGetBool(((const Const *) c)->constvalue))
			continue;
		if (!IsA(c, NullTest) || ((const NullTest *) c)->nulltesttype != IS_NOT_NULL || ((const NullTest *) c)->argisrow)
		{ ok = false; break; }
		while (arg != NULL && IsA(arg, RelabelType))
			arg = (Node *) ((const RelabelType *) arg)->arg;
		if (arg != NULL && IsA(arg, Var))
		{
			const Var  *v = (const Var *) arg;

			arg = (v->varlevelsup == 0 && v->varno == j->rtindex && v->varattno >= 1 && v->varattno <= list_length(rte->joinaliasvars))
				? (Node *) list_nth(rte->joinaliasvars, v->varattno - 1) : NULL;
		}
		if (arg == NULL || !IsA(arg, CoalesceExpr) || !coalesce_covers_both((const CoalesceExpr *) arg, lrels, rrels))
		{ ok = false; break; }
	}
	bms_free(lrels); bms_free(rrels);
	return ok;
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
	Query	   *clean = copyObject(chk);
	Query		rest;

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
has_outer_var_walker(Node *n, int *depth)
{
	bool		r;

	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var)) return (int) ((const Var *) n)->varlevelsup > *depth;
	if (IsA(n, Aggref))
		return (int) ((const Aggref *) n)->agglevelsup > *depth || expression_tree_walker(n, has_outer_var_walker, depth);
	if (IsA(n, GroupingFunc)) return (int) ((const GroupingFunc *) n)->agglevelsup > *depth;
	if (IsA(n, PlaceHolderVar))
		return (int) ((const PlaceHolderVar *) n)->phlevelsup > *depth || expression_tree_walker(n, has_outer_var_walker, depth);
	if (!IsA(n, Query)) return expression_tree_walker(n, has_outer_var_walker, depth);
	(*depth)++;
	r = query_tree_walker((Query *) n, has_outer_var_walker, depth, QTW_IGNORE_JOINALIASES);
	(*depth)--;
	return r;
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
		int			depth = 0;

		return sl->subLinkType != EXPR_SUBLINK || has_outer_var_walker(sl->subselect, &depth) ||
			uncorr_scalar_sublink_walker(sl->testexpr, cx);
	}
	return IsA(n, Query) || expression_tree_walker(n, uncorr_scalar_sublink_walker, cx);
}

static Node *
strip_expr_sublink_mutator(Node *n, void *cx)
{
	if (n == NULL) return NULL;
	if (IsA(n, SubLink) && ((const SubLink *) n)->subLinkType == EXPR_SUBLINK)
		return (Node *) makeNullConst(exprType(n), exprTypmod(n), exprCollation(n));
	return IsA(n, Query) ? n : expression_tree_mutator(n, strip_expr_sublink_mutator, cx);
}

static bool
expr_refs_rtis(Node *expr, const Bitmapset *reach_rtis, const Bitmapset *jsonb_rtis, bool *only_jsonb)
{
	Relids		vnos = pull_varnos(NULL, expr);
	bool		ok = !bms_is_empty(vnos) && bms_overlap(vnos, reach_rtis);
	int			depth = 0;

	if (ok && only_jsonb != NULL &&
		(jsonb_rtis == NULL || !bms_is_subset(vnos, jsonb_rtis) ||
		 sift_cte_planner_replaces(expr, NULL) || has_outer_var_walker(expr, &depth)))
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

typedef struct PreaggRaiseCx { Query *chk; bool skip_plain_agg; } PreaggRaiseCx;

static bool
expr_has_preagg_raise(Node *n, PreaggRaiseCx *cx)
{
	if (n == NULL) return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Aggref) && ((const Aggref *) n)->agglevelsup == 0)
	{
		const Aggref *a = (const Aggref *) n;

		if (cx->skip_plain_agg && a->aggfilter == NULL && a->aggdirectargs == NIL &&
			!contain_volatile_functions((Node *) a->args) && !sift_cte_planner_replaces((Node *) a->args, NULL))
			return false;
		return agg_query_expr_may_raise(cx->chk, n);
	}
	if (IsA(n, SubLink) || !has_level0_agg_walker(n, NULL))
		return agg_query_expr_may_raise(cx->chk, n);
	return expression_tree_walker(n, expr_has_preagg_raise, cx);
}

static bool
tlist_raising_ok(Query *chk, const Query *f, bool uncond, bool filters, const Bitmapset *reach_rtis,
				 const Bitmapset *jsonb_rtis, bool *need_fence, bool *only_jsonb)
{
	ListCell   *lc;
	const bool	single_rel_no_qual = uncond && chk->hasAggs && chk->havingQual == NULL && chk->jointree != NULL &&
		chk->jointree->quals == NULL && list_length(chk->jointree->fromlist) == 1 && IsA(linitial(chk->jointree->fromlist), RangeTblRef) &&
		bms_is_member(linitial_node(RangeTblRef, chk->jointree->fromlist)->rtindex, reach_rtis);
	PreaggRaiseCx pcx = {.chk = chk,.skip_plain_agg = single_rel_no_qual};

	*need_fence = false; *only_jsonb = true;
	if (list_length(chk->targetList) != list_length(f->targetList)) return false;
	foreach(lc, chk->targetList)
	{
		TargetEntry *te = lfirst_node(TargetEntry, lc);
		const TargetEntry *orig = list_nth_node(TargetEntry, f->targetList, foreach_current_index(lc));

		if (!agg_query_expr_may_raise(chk, (Node *) te->expr)) continue;
		if (chk->hasAggs && !expr_has_preagg_raise((Node *) te->expr, &pcx)) continue;
		if (expr_refs_rtis((Node *) te->expr, reach_rtis, jsonb_rtis, only_jsonb))
		{
			if (!uncond && !filters) return false;
			*need_fence = true; continue;
		}
		if (!chk->hasAggs || !uncond || contain_vars_of_level((Node *) orig->expr, 0) ||
			uncorr_scalar_sublink_walker((Node *) orig->expr, NULL) ||
			agg_query_expr_may_raise(chk, strip_expr_sublink_mutator((Node *) te->expr, NULL)))
			return false;
	}
	return true;
}

bool
sift_cte_quiet_own_raises_ok(const Query *q, const Query *f, bool uncond, bool where_raises,
							 const Bitmapset *uncond_reach_rtis, const Bitmapset *all_read_rtis,
							 const List *stack, const List *parents_top_first, const Query *owner,
							 const Query *body, const char *name, const List *safe_queries,
							 List **fence_rtes, List **deferred_fence_rtes)
{
	Query	   *chk;
	Query		no_quals;
	ListCell   *lc;
	Bitmapset  *reach_rtis, *jsonb_rtis = NULL;
	bool		ok = true;
	const bool	filters = sift_cte_body_filters(body);

	if (f->setOperations != NULL || f->limitCount != NULL || f->limitOffset != NULL || f->rowMarks != NIL)
		return false;
	chk = copyObject(unconstify(Query *, f));
	sift_agg_strip_checked_jsonb_srfs(chk, list_copy_tail(stack, 1), owner, body, name);
	sift_cte_strip_sublinks((Node *) chk, true);
	if (!where_raises)
	{
		chk->targetList = (List *) sift_cte_strip_safe_aggs((Node *) chk->targetList, chk);
		chk->havingQual = sift_cte_strip_safe_aggs(chk->havingQual, chk);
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

			if (!fn_raises && (!rte->lateral || rte->securityQuals != NIL || rti > list_length(f->rtable)))
				continue;
			if (!rte->lateral || rte->securityQuals != NIL || rti > list_length(f->rtable) ||
				!sift_cte_lateral_fn_after_body_ok(f, rt_fetch(rti, f->rtable), uncond_reach_rtis, stack,
												   parents_top_first, owner, body, name, safe_queries, where_raises, &is_jsonb))
			{
				if (fn_raises) ok = false;
				continue;
			}
			reach_rtis = bms_add_member(reach_rtis, rti);
			if (is_jsonb) jsonb_rtis = bms_add_member(jsonb_rtis, rti);
			if (fn_raises && filters) append_fence_rtis(q, all_read_rtis, is_jsonb ? deferred_fence_rtes : fence_rtes);
		}
		else if ((rte->rtekind != RTE_SUBQUERY && rte->rtekind != RTE_CTE && agg_rte_raises_itself(rte)) ||
				 agg_query_expr_may_raise(&no_quals, (Node *) list_make4(rte->values_lists, rte->securityQuals,
																		 rte->tablesample, rte->tablefunc)))
			ok = false;
	}
	if (ok && chk->jointree != NULL && chk->jointree->quals != NULL &&
		agg_query_qual_may_raise(chk, chk->jointree->quals))
	{
		if (where_raises || !uncond || bms_is_empty(uncond_reach_rtis)) ok = false;
		foreach_ptr(Node, c, make_ands_implicit((Expr *) chk->jointree->quals))
			if (ok && agg_query_qual_may_raise(chk, c) && !expr_refs_rtis(c, reach_rtis, NULL, NULL)) ok = false;
		if (ok && filters) append_fence_rtis(q, all_read_rtis, fence_rtes);
	}
	if (ok && (agg_query_sorts_raise(chk) || (chk->havingQual != NULL && agg_query_expr_may_raise(chk, chk->havingQual))))
		ok = false;
	if (ok && agg_query_expr_may_raise(chk, (Node *) chk->targetList))
	{
		bool		need_fence = false, only_jsonb = true;

		if (where_raises || bms_is_empty(uncond_reach_rtis) ||
			!tlist_raising_ok(chk, f, uncond, filters, reach_rtis, jsonb_rtis, &need_fence, &only_jsonb))
			ok = false;
		else if (need_fence && filters)
			append_fence_rtis(q, all_read_rtis, only_jsonb ? deferred_fence_rtes : fence_rtes);
	}
	bms_free(reach_rtis); bms_free(jsonb_rtis);
	return ok;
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
	if (src != NULL && src->commandType == CMD_SELECT && src->setOperations == NULL &&
		src->limitCount == NULL && src->limitOffset == NULL &&
		!(sub_cx.below_body && cx->where_raises &&
		  (list_length(src->rtable) != 1 || src->jointree == NULL || src->jointree->quals != NULL ||
		   src->havingQual != NULL || src->hasAggs || src->groupClause != NIL ||
		   src->groupingSets != NIL || src->hasWindowFuncs || src->distinctClause != NIL)) &&
		(te = get_tle_by_resno(src->targetList, attno)) != NULL && !te->resjunk &&
		sift_cte_fold_spine_expr((Node *) te->expr, &folded) &&
		(!entering_body || !cx->where_raises || cx->body->jointree == NULL || body_where_allows_col(cx, folded, hop)))
		ok = expr_reaches_rel_walk(src, sub_stack, folded, &sub_cx, hop);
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
