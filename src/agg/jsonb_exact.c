/*
 * agg/jsonb_exact.c - sealed/exact/bounded JSONB proofs for filtered period unions and shared CTEs.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/agg.h"
#include "agg/engine.h"
#include "agg/jsonb_check.h"
#include "agg/jsonb_exact_int.h"
#include "agg/plan/ast.h"
#include "agg/safety.h"
#include "col/col.h"
#include "col/scope/scope.h"
#include "core/catalog.h"
#include "core/store/ops.h"

static bool
is_zero_cost_quiet_qual(const Query *q, const Node *c)
{
	return (IsA(c, NullTest) || IsA(c, BooleanTest) || IsA(c, Var)) &&
		!contain_volatile_functions((Node *) c) &&
		!agg_query_expr_may_raise((Query *) q, (Node *) c);
}

static bool
has_non_zero_cost(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, SubLink) || IsA(n, SubPlan) || IsA(n, FuncExpr) || IsA(n, CoerceViaIO) || IsA(n, OpExpr))
		return true;
	return expression_tree_walker(n, has_non_zero_cost, cx);
}

static bool
indpred_checked_before(Relation ir, Index fact_varno, const Query *q, const Node *quals)
{
	List	   *preds,
			   *qlist;
	bool		any_raising = false;

	if (heap_attisnull(ir->rd_indextuple, Anum_pg_index_indpred, NULL))
		return true;
	preds = RelationGetIndexPredicate(ir);
	qlist = make_ands_implicit((Expr *) quals);
	foreach_ptr(Node, c, qlist)
		if (agg_query_expr_may_raise((Query *) q, c))
		{
			any_raising = true;
			if (!has_non_zero_cost(c, NULL))
				return false;
		}
	if (!any_raising)
		return true;
	foreach_ptr(Node, raw_pred, preds)
	{
		Node	   *pred = copyObject(raw_pred);
		bool		matched = false;

		ChangeVarNodes(pred, 1, fact_varno, 0);
		foreach_ptr(Node, c, qlist)
		{
			if (is_zero_cost_quiet_qual(q, c) && equal(c, pred))
			{
				matched = true;
				break;
			}
		}
		if (!matched)
			return false;
	}
	return true;
}

static int
index_att_for_heap(Relation ir, AttrNumber heap_att)
{
	for (int i = 0; i < ir->rd_index->indnatts; i++)
		if (ir->rd_index->indkey.values[i] == heap_att)
			return i + 1;
	return -1;
}

bool
sift_exact_schema_covers_path(Relation ir, const SiftStoreOps *ops, const SiftColSchema *cs,
							  AttrNumber heap_att, const List *path, bool is_srf)
{
	const int	ind_att = index_att_for_heap(ir, heap_att);

	if (ind_att <= 0 || cs == NULL)
		return false;
	if (!is_srf)
		return ops->jsonb->path_declared != NULL &&
			ops->jsonb->path_declared(RelationGetRelid(ir), false, ind_att, path);
	for (int l = 0; l < cs->ncols; l++)
	{
		const SiftColDef *d = &cs->cols[l];

		if (d->attno != ind_att || d->kind != SIFT_COLK_GROUP || d->path == NULL)
			continue;
		if (path == NIL)
		{
			const size_t len = strlen(d->path);

			if (len >= 2 && strcmp(d->path + len - 2, ".*") == 0)
				return true;
		}
		else if (list_length(path) == 1)
		{
			const char *dot = strchr(d->path, '.');
			const char *want = strVal(linitial(path));

			if (dot != NULL && strncmp(dot + 1, want, strlen(want)) == 0 &&
				strcmp(dot + 1 + strlen(want), "[]") == 0)
				return true;
		}
	}
	return false;
}

static const Query *
first_union_arm(const Query *sub)
{
	const Node *n = sub != NULL ? sub->setOperations : NULL;

	if (n == NULL)
		return sub;
	while (IsA(n, SetOperationStmt))
	{
		const SetOperationStmt *s = castNode(SetOperationStmt, n);

		if (s->op != SETOP_UNION || !s->all)
			return NULL;
		n = s->larg;
	}
	if (!IsA(n, RangeTblRef))
		return NULL;
	{
		const RangeTblEntry *rte = rt_fetch(castNode(RangeTblRef, n)->rtindex, sub->rtable);

		return rte->rtekind == RTE_SUBQUERY ? first_union_arm(rte->subquery) : NULL;
	}
}

bool
sift_exact_expr_traces_to_rel(const Expr *e, const List *stack, Oid target_relid, AttrNumber *heap_att, List **path)
{
	List	   *stk = list_copy(stack);
	List	   *head = NIL;
	const Var  *v;
	bool		found = false;

	while (e != NULL && IsA(e, RelabelType))
		e = ((const RelabelType *) e)->arg;
	v = e != NULL && exprType((const Node *) e) == JSONBOID ? sift_agg_doc_chain(e, &head) : NULL;
	*path = list_concat(head, *path);
	for (int hop = 0; hop < 16 && v != NULL; hop++)
	{
		const Query *q;
		const RangeTblEntry *rte;
		const Query *sub = NULL;
		const TargetEntry *te;
		List	   *subpath = NIL;

		if ((int) v->varlevelsup >= list_length(stk))
			break;
		q = list_nth_node(Query, stk, v->varlevelsup);
		if (v->varlevelsup > 0)
		{
			List	   *next_stk = list_copy_tail(stk, v->varlevelsup);

			list_free(stk);
			stk = next_stk;
		}
		if (v->varno < 1 || v->varno > list_length(q->rtable))
			break;
		rte = rt_fetch(v->varno, q->rtable);
		if (rte->rtekind == RTE_RELATION)
		{
			found = rte->relid == target_relid && v->varattno > 0;
			if (found)
				*heap_att = v->varattno;
			break;
		}
		if (rte->rtekind == RTE_SUBQUERY)
			sub = rte->subquery;
		else if (rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup < list_length(stk))
		{
			const Query *owner = list_nth_node(Query, stk, rte->ctelevelsup);

			foreach_node(CommonTableExpr, cte, owner->cteList)
				if (strcmp(cte->ctename, rte->ctename) == 0 && !cte->cterecursive && IsA(cte->ctequery, Query))
				{ sub = castNode(Query, cte->ctequery); break; }
			if (sub != NULL && rte->ctelevelsup > 0)
			{
				List	   *next_stk = list_copy_tail(stk, rte->ctelevelsup);

				list_free(stk);
				stk = next_stk;
			}
		}
		if (sub != NULL && sub->setOperations != NULL)
			sub = first_union_arm(sub);
		if (sub == NULL || v->varattno <= 0)
			break;
		te = get_tle_by_resno(sub->targetList, v->varattno);
		if (te == NULL || te->resjunk || exprType((const Node *) te->expr) != JSONBOID)
			break;
		v = sift_agg_doc_chain((const Expr *) te->expr, &subpath);
		*path = list_concat(subpath, *path);
		stk = lcons(unconstify(Query *, sub), stk);
	}
	list_free(stk);
	return found;
}
