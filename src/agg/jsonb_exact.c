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
#include "utils/fmgroids.h"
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

	if (heap_attisnull(ir->rd_indextuple, Anum_pg_index_indpred, NULL))
		return true;
	preds = RelationGetIndexPredicate(ir);
	qlist = make_ands_implicit((Expr *) quals);
	foreach_ptr(Node, c, qlist)
		if (agg_query_expr_may_raise((Query *) q, c) && !has_non_zero_cost(c, NULL))
			return false;
	if (quals == NULL)
		return false;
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
		const SetOperationStmt *s = (const SetOperationStmt *) n;

		if (s->op != SETOP_UNION || !s->all)
			return NULL;
		n = s->larg;
	}
	if (!IsA(n, RangeTblRef))
		return NULL;
	{
		const RangeTblEntry *rte = rt_fetch(((const RangeTblRef *) n)->rtindex, sub->rtable);

		return rte->rtekind == RTE_SUBQUERY ? first_union_arm(rte->subquery) : NULL;
	}
}

static bool
trace_expr_to_rel(const Expr *e, const List *stack, Oid target_relid,
				  Oid *relid_out, Index *varno_out, const Query **rel_q_out,
				  AttrNumber *heap_att, List **path)
{
	List	   *stk = list_copy(stack);
	List	   *head = NIL;
	const Var  *v;
	bool		found = false;

	while (e != NULL && IsA(e, RelabelType))
		e = ((const RelabelType *) e)->arg;
	v = e != NULL && exprType((const Node *) e) == JSONBOID ? sift_agg_doc_chain(e, &head) : NULL;
	if (path != NULL)
		*path = list_concat(head, *path);
	else
		list_free(head);
	for (int hop = 0; hop < 16 && v != NULL; hop++)
	{
		const RangeTblEntry *rte;
		const Query *sub = NULL;
		const TargetEntry *te;
		List	   *subpath = NIL;

		if ((rte = sift_agg_var_level_rte(v, &stk)) == NULL)
			break;
		if (rte->rtekind == RTE_RELATION)
		{
			found = (!OidIsValid(target_relid) || rte->relid == target_relid) && v->varattno > 0;
			if (found)
			{
				if (relid_out != NULL)
					*relid_out = rte->relid;
				if (varno_out != NULL)
					*varno_out = v->varno;
				if (rel_q_out != NULL)
					*rel_q_out = linitial_node(Query, stk);
				if (heap_att != NULL)
					*heap_att = v->varattno;
			}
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
		if (path != NULL)
			*path = list_concat(subpath, *path);
		else
			list_free(subpath);
		stk = lcons(unconstify(Query *, sub), stk);
	}
	list_free(stk);
	return found;
}

bool
sift_exact_expr_traces_to_rel(const Expr *e, const List *stack, Oid target_relid, AttrNumber *heap_att, List **path)
{
	return trace_expr_to_rel(e, stack, target_relid, NULL, NULL, NULL, heap_att, path);
}

static bool
index_exact_and_bounded(Relation ir, Oid ix, Index fact_varno, const Query *arm_q, const Node *arm_quals,
						Oid relid, const Query *top)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(ix, false);
	SiftStoreSchema schema = {0};
	const SiftColSchema *cs;
	Bitmapset  *exact = NULL,
			   *f8 = NULL,
			   *groups = NULL;
	bool		ok;
	ExactQueryCx cx = {.target_relid = relid,.ir = ir};

	if (!ir->rd_index->indisvalid || ops == NULL || ops->schema == NULL || ops->jsonb == NULL ||
		ops->jsonb->paths_exact == NULL || ops->jsonb->float8_paths_bounded == NULL ||
		ops->jsonb->recordset_exact == NULL)
		return false;
	if (!indpred_checked_before(ir, fact_varno, arm_q, arm_quals))
		return false;
	if (!ops->schema(ix, false, &schema) || schema.leaves == NULL)
		return false;
	cs = schema.leaves;
	for (int l = 0; l < cs->ncols; l++)
	{
		const SiftColDef *d = &cs->cols[l];

		if (d->kind == SIFT_COLK_GROUP)
			groups = bms_add_member(groups, l);
		else if (d->kind == SIFT_COLK_SCALAR && (d->parent >= 0 || (d->path != NULL && strchr(d->path, '.') != NULL)))
		{
			if (d->type == SIFT_COLT_FLOAT8 || d->type == SIFT_COLT_FLOAT4)
			{
				exact = bms_add_member(exact, l);
				f8 = bms_add_member(f8, l);
			}
			else if (d->type != SIFT_COLT_TEXT && d->type != SIFT_COLT_JSONB)
				exact = bms_add_member(exact, l);
		}
	}
	ok = (exact == NULL || ops->jsonb->paths_exact(ir, false, exact)) &&
		(f8 == NULL || ops->jsonb->float8_paths_bounded(ir, false, f8, 0x1p400));
	for (int g = bms_next_member(groups, -1); ok && g >= 0; g = bms_next_member(groups, g))
	{
		Bitmapset  *ch = NULL;

		for (int l = 0; l < cs->ncols; l++)
			if (cs->cols[l].parent == g && cs->cols[l].kind == SIFT_COLK_SCALAR &&
				cs->cols[l].type != SIFT_COLT_TEXT && cs->cols[l].type != SIFT_COLT_JSONB)
				ch = bms_add_member(ch, l);
		ok = ops->jsonb->recordset_exact(ir, false, g, ch);
		bms_free(ch);
	}
	bms_free(exact);
	bms_free(f8);
	bms_free(groups);
	if (!ok)
		return false;
	cx.ops = ops;
	cx.cs = cs;
	if (arm_q != NULL && arm_quals != NULL)
	{
		cx.allow_float_arith = false;
		cx.stack = list_make1(unconstify(Query *, arm_q));
		(void) sift_exact_expr_walker(unconstify(Node *, arm_quals), &cx);
		list_free(cx.stack);
		cx.stack = NIL;
	}
	if (!cx.bad && top != NULL)
	{
		cx.allow_float_arith = true;
		(void) sift_exact_expr_walker((Node *) unconstify(Query *, top), &cx);
	}
	return !cx.bad;
}

bool
sift_agg_rel_exact_bounded(Oid relid, Index fact_varno, const Query *arm_q, const Node *arm_quals, const Query *top)
{
	Oid			col_am = sift_catalog()->col_am;
	Relation	heap;
	bool		ok = false;

	if (!OidIsValid(relid) || !OidIsValid(col_am) || sift_relid_is_sift_table(relid))
		return false;
	heap = table_open(relid, AccessShareLock);
	if (heap->rd_rel->relkind != RELKIND_PARTITIONED_TABLE && !(heap->rd_rel->relhassubclass))
		foreach_oid(ix, RelationGetIndexList(heap))
		{
			Relation	ir;

			if (sift_relid_relam(ix) != col_am || sift_scope_journal_managed(ix))
				continue;
			ir = index_open(ix, AccessShareLock);
			ok = index_exact_and_bounded(ir, ix, fact_varno, arm_q, arm_quals, relid, top);
			index_close(ir, NoLock);
			if (ok)
				break;
		}
	table_close(heap, NoLock);
	return ok;
}

typedef struct BodyRaisingWalk
{
	const Query *top;
	List	   *stack;
	List	   *seen;
	bool		saw_raising;
	bool		ok;
} BodyRaisingWalk;

static bool
is_exact_jsonb_srf(Oid fid)
{
	return fid == F_JSONB_TO_RECORDSET || fid == F_JSONB_EACH || fid == F_JSONB_EACH_TEXT ||
		fid == F_JSONB_ARRAY_ELEMENTS || fid == F_JSONB_ARRAY_ELEMENTS_TEXT;
}

static bool
body_raising_walk(Node *n, BodyRaisingWalk *w)
{
	if (n == NULL || !w->ok)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;

		if (list_member_ptr(w->seen, q))
			return false;
		w->seen = lappend(w->seen, q);
		w->stack = lcons(q, w->stack);
		if (q->setOperations == NULL && q->jointree != NULL && q->jointree->quals != NULL &&
			agg_query_qual_may_raise(q, q->jointree->quals))
		{
			bool		found_rel = false;

			w->saw_raising = true;
			foreach_node(RangeTblEntry, rte, q->rtable)
			{
				const Index rti = foreach_current_index(rte) + 1;

				if (rte->rtekind == RTE_RELATION &&
					sift_agg_rel_exact_bounded(rte->relid, rti, q, q->jointree->quals, w->top))
				{
					found_rel = true;
					break;
				}
			}
			if (!found_rel)
			{
				w->ok = false;
				w->stack = list_delete_first(w->stack);
				return true;
			}
		}
		if (q->setOperations == NULL)
			foreach_node(RangeTblEntry, rte, q->rtable)
			{
				const RangeTblFunction *rtf;
				const FuncExpr *fe;
				Oid			relid = InvalidOid;
				Index		fact_varno = 0;
				const Query *rel_q = NULL;

				if (rte->rtekind != RTE_FUNCTION || list_length(rte->functions) != 1)
					continue;
				rtf = linitial_node(RangeTblFunction, rte->functions);
				if (!IsA(rtf->funcexpr, FuncExpr))
					continue;
				fe = (const FuncExpr *) rtf->funcexpr;
				if (!is_exact_jsonb_srf(fe->funcid) || list_length(fe->args) != 1)
					continue;
				w->saw_raising = true;
				if (!trace_expr_to_rel((const Expr *) linitial(fe->args), w->stack, InvalidOid,
									   &relid, &fact_varno, &rel_q, NULL, NULL) ||
					!sift_agg_rel_exact_bounded(relid, fact_varno, rel_q,
												rel_q->jointree != NULL ? rel_q->jointree->quals : NULL, w->top))
				{
					w->ok = false;
					w->stack = list_delete_first(w->stack);
					return true;
				}
			}
		foreach_node(RangeTblEntry, rte, q->rtable)
		{
			if (rte->rtekind == RTE_CTE && !rte->self_reference && (int) rte->ctelevelsup < list_length(w->stack))
			{
				const Query *owner = list_nth_node(Query, w->stack, rte->ctelevelsup);

				foreach_node(CommonTableExpr, cte, owner->cteList)
					if (strcmp(cte->ctename, rte->ctename) == 0 && !cte->cterecursive && IsA(cte->ctequery, Query))
					{
						List	   *saved = w->stack;

						w->stack = list_copy_tail(saved, rte->ctelevelsup);
						(void) body_raising_walk(cte->ctequery, w);
						list_free(w->stack);
						w->stack = saved;
						break;
					}
			}
			else if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
				(void) body_raising_walk((Node *) rte->subquery, w);
		}
		w->stack = list_delete_first(w->stack);
		return !w->ok;
	}
	return expression_tree_walker(n, body_raising_walk, w);
}

bool
sift_agg_cte_body_exact_bounded(const Query *top, const List *parents_top_first, const CommonTableExpr *cte)
{
	BodyRaisingWalk w = {.top = top,.ok = true};

	if (top == NULL || cte == NULL || !IsA(cte->ctequery, Query))
		return false;
	foreach_ptr(Query, p, parents_top_first)
		w.stack = lcons(p, w.stack);
	(void) body_raising_walk(cte->ctequery, &w);
	list_free(w.stack);
	list_free(w.seen);
	return w.ok && w.saw_raising;
}

/* The relation of p, open, when its index has no predicate or one checked before the scan; NULL otherwise */
static Relation
open_exact_host(const AggPlan *p)
{
	Relation	host = relation_open(p->relid, AccessShareLock);

	if (!p->is_table && p->index != NULL && p->index->indpred != NIL &&
		!indpred_checked_before(host, p->rel->relid, p->root->parse,
								(const Node *) make_ands_explicit(extract_actual_clauses(p->rel->baserestrictinfo, false))))
	{
		relation_close(host, NoLock);
		return NULL;
	}
	return host;
}

/* The stream el is a jsonb_to_recordset whose columns other than text and jsonb the store of host reads exactly */
static bool
stream_recordset_exact(const AggPlan *p, Relation host, const SiftAggXElem *el)
{
	Bitmapset  *ch = NULL;
	bool		ok;

	if (el->fn != SAGG_E_RECORDSET || el->group_leaf < 0)
		return false;
	for (int c = 0; c < el->ncols; c++)
		if (!el->col_kind[c] && el->col_leaf[c] >= 0 && el->col_type[c] != TEXTOID && el->col_type[c] != JSONBOID)
			ch = bms_add_member(ch, el->col_leaf[c]);
	ok = p->ops->jsonb->recordset_exact(host, p->is_table, el->group_leaf, ch);
	bms_free(ch);
	return ok;
}

bool
sift_agg_unnest_tests_exact_safe(const AggPlan *p)
{
	const SiftAggExt *x = p != NULL ? p->xseed : NULL;
	const SiftColSchema *cs = p != NULL ? p->leaves.schema : NULL;
	Relation	host;
	bool		ok = true;

	if (p == NULL || x == NULL || !x->unnest || x->ntests == 0 || cs == NULL ||
		p->ops == NULL || p->ops->jsonb == NULL || p->ops->jsonb->recordset_exact == NULL)
		return false;
	foreach_ptr(List, tq, x->test_quals)
		if (agg_planned_expr_may_raise(p->root, linitial(tq)) ||
			agg_planned_expr_may_raise(p->root, lsecond(tq)) ||
			agg_planned_expr_may_raise(p->root, lthird(tq)))
			return false;
	host = open_exact_host(p);
	if (host == NULL)
		return false;
	for (int t = 0; ok && t < x->ntests; t++)
	{
		const SiftAggXTest *xt = &x->test[t];
		const int	s = xt->stream;

		ok = !xt->joined && xt->doc_leaf < 0 && s >= 0 && s <= x->nstreams &&
			stream_recordset_exact(p, host, sift_agg_ext_stream(x, s));
	}
	relation_close(host, NoLock);
	return ok;
}

bool
sift_agg_test_dim_keys_exact_safe(const AggPlan *p)
{
	const SiftAggExt *x = p != NULL ? p->xseed : NULL;
	const SiftColSchema *cs = p != NULL ? p->leaves.schema : NULL;
	Relation	host;
	bool		ok = true;

	if (p == NULL || x == NULL || !x->unnest || x->ntests == 0 ||
		p->test_dims == NIL || cs == NULL || p->ops == NULL || p->ops->jsonb == NULL ||
		p->ops->jsonb->recordset_exact == NULL)
		return false;
	host = open_exact_host(p);
	if (host == NULL)
		return false;
	for (int t = 0; ok && t < x->ntests; t++)
	{
		const SiftAggXTest *xt = &x->test[t];

		if (xt->dim >= x->nmain && xt->doc_leaf < 0 && xt->stream >= 0 && xt->stream <= x->nstreams)
			ok = stream_recordset_exact(p, host, sift_agg_ext_stream(x, xt->stream));
	}
	relation_close(host, NoLock);
	return ok;
}
