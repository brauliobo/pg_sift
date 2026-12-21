/*
 * agg/plan/ast.c - shared AST, Query, and SortGroupClause builders (agg/plan/ast.h).
 */
#include "postgres.h"

#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_namespace_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/tlist.h"
#include "parser/parse_clause.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "agg/plan/ast.h"

const Var *
sift_agg_plain_var(const Node *n)
{
	while (n != NULL && (IsA(n, RelabelType) || (IsA(n, PlaceHolderVar) && bms_is_empty(((const PlaceHolderVar *) n)->phnullingrels))))
		n = IsA(n, RelabelType) ? (const Node *) ((const RelabelType *) n)->arg : (const Node *) ((const PlaceHolderVar *) n)->phexpr;
	return n != NULL && IsA(n, Var) && ((const Var *) n)->varlevelsup == 0 ? (const Var *) n : NULL;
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
	if (IsA(n, GroupingFunc))
		return (int) ((const GroupingFunc *) n)->agglevelsup > *depth || expression_tree_walker(n, has_outer_var_walker, depth);
	if (IsA(n, PlaceHolderVar))
		return (int) ((const PlaceHolderVar *) n)->phlevelsup > *depth || expression_tree_walker(n, has_outer_var_walker, depth);
	if (!IsA(n, Query)) return expression_tree_walker(n, has_outer_var_walker, depth);
	(*depth)++;
	r = query_tree_walker((Query *) n, has_outer_var_walker, depth, QTW_IGNORE_JOINALIASES);
	(*depth)--;
	return r;
}

bool
sift_agg_has_outer_vars(Node *n, int allowed_levels)
{
	return query_or_expression_tree_walker(n, has_outer_var_walker, &allowed_levels, QTW_IGNORE_JOINALIASES);
}

Node *
sift_agg_case_when(Node *cond, Node *e)
{
	CaseExpr   *c = makeNode(CaseExpr);
	CaseWhen   *w = makeNode(CaseWhen);

	w->expr = (Expr *) cond;
	w->result = (Expr *) e;
	w->location = -1;
	c->casetype = exprType(e);
	c->casecollid = exprCollation(e);
	c->args = list_make1(w);
	c->defresult = (Expr *) makeNullConst(c->casetype, exprTypmod(e), c->casecollid);
	c->location = -1;
	return (Node *) c;
}

Query *
sift_agg_make_query(List *rtable, List *perminfos, List *from, Node *quals, List *tlist)
{
	Query	   *q = makeNode(Query);

	q->commandType = CMD_SELECT;
	q->querySource = QSRC_ORIGINAL;
	q->canSetTag = true;
	q->rtable = rtable;
	q->rteperminfos = perminfos;
	q->jointree = makeFromExpr(from, quals);
	q->targetList = tlist;
	return q;
}

Query *
sift_agg_single_rel_query(RangeTblEntry *rte, List *perminfos, Node *quals, List *tlist)
{
	return sift_agg_make_query(list_make1(rte), perminfos, list_make1(sift_agg_rtr(1)), quals, tlist);
}

SortGroupClause *
sift_agg_sort_clause(Query *q, TargetEntry *tle)
{
	const TypeCacheEntry *tc = lookup_type_cache(exprType((Node *) tle->expr),
												 TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_HASH_PROC);
	SortGroupClause *sgc;

	if (!OidIsValid(tc->lt_opr) || !OidIsValid(tc->eq_opr))
		return NULL;
	sgc = makeNode(SortGroupClause);
	sgc->sortop = tc->lt_opr;
	sgc->eqop = tc->eq_opr;
	sgc->hashable = OidIsValid(tc->hash_proc);
	sgc->tleSortGroupRef = assignSortGroupRef(tle, q->targetList);
	return sgc;
}

SortGroupClause *
sift_agg_add_sort_clause(TargetEntry *tle, List *tlist, bool need_lt)
{
	SortGroupClause *sgc = makeNode(SortGroupClause);

	get_sort_group_operators(exprType((Node *) tle->expr), need_lt, true, false,
							 &sgc->sortop, &sgc->eqop, NULL, &sgc->hashable);
	sgc->tleSortGroupRef = assignSortGroupRef(tle, tlist);
	return sgc;
}

static bool
plan_walk(const Plan *p, bool in_nl_inner,
		  SiftPlanWalkAction (*visit) (const Plan *, bool, void *), void *arg)
{
	SiftPlanWalkAction act;

	if (p == NULL)
		return false;
	check_stack_depth();
	act = visit(p, in_nl_inner, arg);
	if (act != SIFT_PLAN_WALK_CONTINUE)
		return act == SIFT_PLAN_WALK_STOP;
	if (IsA(p, CustomScan))
		foreach_ptr(Plan, c, ((const CustomScan *) p)->custom_plans)
			if (plan_walk(c, in_nl_inner, visit, arg))
				return true;
	if (IsA(p, Append))
		foreach_ptr(Plan, c, ((const Append *) p)->appendplans)
			if (plan_walk(c, in_nl_inner, visit, arg))
				return true;
	if (IsA(p, MergeAppend))
		foreach_ptr(Plan, c, ((const MergeAppend *) p)->mergeplans)
			if (plan_walk(c, in_nl_inner, visit, arg))
				return true;
	if (IsA(p, SubqueryScan) && plan_walk(((const SubqueryScan *) p)->subplan, in_nl_inner, visit, arg))
		return true;
	return plan_walk(p->lefttree, in_nl_inner, visit, arg) ||
		plan_walk(p->righttree, in_nl_inner || IsA(p, NestLoop), visit, arg);
}

bool
sift_agg_stmt_walk(const PlannedStmt *stmt,
				   SiftPlanWalkAction (*visit) (const Plan *, bool, void *), void *arg)
{
	if (plan_walk(stmt->planTree, false, visit, arg))
		return true;
	foreach_ptr(Plan, sp, stmt->subplans)
		if (plan_walk(sp, false, visit, arg))
			return true;
	return false;
}

typedef struct PlanPredCx
{
	bool		(*pred) (const Plan *, const void *);
	const void *arg;
} PlanPredCx;

static SiftPlanWalkAction
plan_pred_visit(const Plan *p, bool in_nl_inner, void *arg)
{
	const PlanPredCx *cx = (const PlanPredCx *) arg;

	(void) in_nl_inner;
	return cx->pred(p, cx->arg) ? SIFT_PLAN_WALK_STOP : SIFT_PLAN_WALK_CONTINUE;
}

bool
sift_agg_stmt_has_node(const PlannedStmt *stmt, bool (*pred) (const Plan *, const void *), const void *arg)
{
	PlanPredCx	cx = {.pred = pred, .arg = arg};

	return sift_agg_stmt_walk(stmt, plan_pred_visit, &cx);
}

bool
sift_agg_query_is_simple_arm(const Query *q, bool expect_aggs, bool allow_sublinks)
{
	return q->commandType == CMD_SELECT && q->setOperations == NULL &&
		q->hasAggs == expect_aggs && (allow_sublinks || !q->hasSubLinks) &&
		q->groupClause == NIL && q->groupingSets == NIL && q->havingQual == NULL &&
		!q->hasWindowFuncs && !q->hasTargetSRFs && q->distinctClause == NIL &&
		q->sortClause == NIL && q->limitCount == NULL && q->limitOffset == NULL &&
		q->cteList == NIL && q->rowMarks == NIL &&
		!q->hasModifyingCTE && !q->hasRowSecurity;
}

bool
sift_agg_collect_union_arms(const Query *setop_query, const Node *node,
							bool want_all, bool reject_security_barrier,
							int max_arms, SiftUnionArmCheckFn arm_ok,
							void *arg, List **refs_out)
{
	check_stack_depth();
	CHECK_FOR_INTERRUPTS();
	if (IsA(node, RangeTblRef))
	{
		RangeTblRef *ref = castNode(RangeTblRef, unconstify(Node *, node));
		const RangeTblEntry *rte = rt_fetch(ref->rtindex, setop_query->rtable);

		if ((max_arms > 0 && list_length(*refs_out) >= max_arms) ||
			rte->rtekind != RTE_SUBQUERY ||
			(reject_security_barrier && rte->security_barrier) ||
			(arm_ok != NULL && !arm_ok(rte, rte->subquery, arg)))
			return false;
		*refs_out = lappend(*refs_out, ref);
		return true;
	}
	if (!IsA(node, SetOperationStmt))
		return false;
	{
		const SetOperationStmt *op = castNode(SetOperationStmt, node);

		return op->op == SETOP_UNION && op->all == want_all &&
			sift_agg_collect_union_arms(setop_query, op->larg, want_all,
										reject_security_barrier, max_arms,
										arm_ok, arg, refs_out) &&
			sift_agg_collect_union_arms(setop_query, op->rarg, want_all,
										reject_security_barrier, max_arms,
										arm_ok, arg, refs_out);
	}
}

uint32
sift_agg_const_ptr_hash(const void *key, Size keysize)
{
	const Const *c = *(const Const *const *) key;

	return datum_image_hash(c->constvalue, c->constbyval, c->constlen);
}

int
sift_agg_const_ptr_match(const void *key1, const void *key2, Size keysize)
{
	const Const *a = *(const Const *const *) key1;
	const Const *b = *(const Const *const *) key2;

	return !datum_image_eq(a->constvalue, b->constvalue, a->constbyval, a->constlen);
}

bool
sift_agg_is_pg_count_agg(const Aggref *a)
{
	const char *name = get_func_name(a->aggfnoid);

	return a->agglevelsup == 0 && a->aggkind == AGGKIND_NORMAL &&
		a->aggdirectargs == NIL && !a->aggvariadic &&
		name != NULL && get_func_namespace(a->aggfnoid) == PG_CATALOG_NAMESPACE &&
		strcmp(name, "count") == 0;
}
