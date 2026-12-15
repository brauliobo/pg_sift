/*
 * agg/plan/gsets.c - GROUPING SETS simplification:
 *   1. sift_agg_plain_grouping_sets: GROUP BY GROUPING SETS ((a, b)) of one non-empty set groups as plain GROUP BY a, b.
 *   2. sift_agg_prune_grouping_sets: consumer-proven pruning of grouping sets whose omitted grouping key is strictly
 *      demanded non-NULL by every consumer (through CTEs, subqueries, and partition-preserving windows).
 */
#include "postgres.h"

#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parse_agg.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"

#define GSET_PRUNE_MAX_SETS 256

static bool
grouping_func_walker(Node *n, int *depth)
{
	bool		found;

	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, GroupingFunc))
		return ((GroupingFunc *) n)->agglevelsup == (Index) *depth;
	if (!IsA(n, Query))
		return expression_tree_walker(n, grouping_func_walker, depth);
	(*depth)++;
	found = query_tree_walker((Query *) n, grouping_func_walker, depth, 0);
	(*depth)--;
	return found;
}

static bool
asks_grouping(Query *q)
{
	int			depth = 0;

	return query_tree_walker(q, grouping_func_walker, &depth, 0);
}

static bool
one_set_is_group_by(Query *q)
{
	List	   *sets = expand_grouping_sets(q->groupingSets, q->groupDistinct, 2);
	List	   *refs = NIL;

	if (list_length(sets) != 1 || linitial(sets) == NIL)
		return false;
	foreach_node(SortGroupClause, sgc, q->groupClause)
		refs = list_append_unique_int(refs, (int) sgc->tleSortGroupRef);
	foreach_int(ref, (List *) linitial(sets))
		if (!list_member_int(refs, ref))
			return false;
	foreach_int(ref, refs)
		if (!list_member_int(linitial(sets), ref))
			return false;
	return true;
}

#if PG_VERSION_NUM >= 180000
typedef struct StripGroupNullCx
{
	Index		group_rti;
	int			depth;
} StripGroupNullCx;

static bool
strip_group_nulling_walker(Node *n, StripGroupNullCx *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Var))
	{
		Var		   *v = (Var *) n;

		if (v->varlevelsup == (Index) cx->depth && bms_is_member(cx->group_rti, v->varnullingrels))
			v->varnullingrels = bms_del_member(bms_copy(v->varnullingrels), cx->group_rti);
		return false;
	}
	if (IsA(n, PlaceHolderVar))
	{
		PlaceHolderVar *phv = (PlaceHolderVar *) n;

		if (phv->phlevelsup == (Index) cx->depth && bms_is_member(cx->group_rti, phv->phnullingrels))
			phv->phnullingrels = bms_del_member(bms_copy(phv->phnullingrels), cx->group_rti);
		return strip_group_nulling_walker((Node *) phv->phexpr, cx);
	}
	if (IsA(n, Query))
	{
		cx->depth++;
		query_tree_walker((Query *) n, strip_group_nulling_walker, cx, 0);
		cx->depth--;
		return false;
	}
	return expression_tree_walker(n, strip_group_nulling_walker, cx);
}

static void
strip_group_rte_nulling(Query *q)
{
	Index		rti = 0;

	if (!q->hasGroupRTE)
		return;
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		rti++;
		if (rte->rtekind == RTE_GROUP)
		{
			StripGroupNullCx cx = {.group_rti = rti,.depth = 0};

			query_tree_walker(q, strip_group_nulling_walker, &cx, 0);
			return;
		}
	}
}
#endif

static bool
plain_level(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;

		if (q->groupingSets != NIL && one_set_is_group_by(q) && !asks_grouping(q))
		{
			q->groupingSets = NIL;
			q->groupDistinct = false;
#if PG_VERSION_NUM >= 180000
			strip_group_rte_nulling(q);
#endif
		}
		return query_tree_walker(q, plain_level, cx, 0);
	}
	return expression_tree_walker(n, plain_level, cx);
}

void
sift_agg_plain_grouping_sets(Query *q)
{
	plain_level((Node *) q, NULL);
}

/* --- Consumer-proven GROUPING SETS pruning --- */

typedef struct GsetDemand
{
	const Query *query;
	Bitmapset  *cols;
} GsetDemand;

typedef struct GsetPruneCx
{
	List	   *demands;		/* List of GsetDemand * */
	bool		changed;
} GsetPruneCx;

typedef struct CteReaderFind
{
	GsetPruneCx *cx;
	const CommonTableExpr *cte;
	int			depth;
	int			found;
	bool		aborted;
	Bitmapset  *demand;
} CteReaderFind;

static bool
has_grouping_sets_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);

		if (q->groupingSets != NIL)
			return true;
		return query_tree_walker(q, has_grouping_sets_walker, cx, 0);
	}
	return expression_tree_walker(n, has_grouping_sets_walker, cx);
}

static Bitmapset *
lookup_demand(const GsetPruneCx *cx, const Query *q)
{
	foreach_ptr(const GsetDemand, d, cx->demands)
		if (d->query == q)
			return d->cols;
	return NULL;
}

static void
record_demand(GsetPruneCx *cx, const Query *q, Bitmapset *cols)
{
	GsetDemand *d = palloc(sizeof(*d));

	d->query = q;
	d->cols = cols;
	cx->demands = lappend(cx->demands, d);
}

/*
 * Collect level-0 Vars of rti such that if any collected Var is NULL, expr is
 * guaranteed to evaluate to NULL (never TRUE and never non-NULL).
 */
static void
expr_null_if_var_null(const Node *expr, Index rti, Bitmapset **demanded)
{
	if (expr == NULL)
		return;
	check_stack_depth();
	switch (nodeTag(expr))
	{
		case T_Var:
			{
				const Var  *v = sift_cast_const(Var, expr);

				if (v->varlevelsup == 0 && v->varno == rti && v->varattno > 0)
					*demanded = bms_add_member(*demanded, v->varattno);
				break;
			}
		case T_RelabelType:
			expr_null_if_var_null((const Node *) sift_cast_const(RelabelType, expr)->arg, rti, demanded);
			break;
		case T_OpExpr:
			{
				const OpExpr *op = sift_cast_const(OpExpr, expr);
				const Oid	fn = OidIsValid(op->opfuncid) ? op->opfuncid : get_opcode(op->opno);

				if (OidIsValid(fn) && func_strict(fn))
					foreach_ptr(Node, arg, op->args)
						expr_null_if_var_null(arg, rti, demanded);
				break;
			}
		case T_FuncExpr:
			{
				const FuncExpr *fn = sift_cast_const(FuncExpr, expr);

				if (OidIsValid(fn->funcid) && func_strict(fn->funcid))
					foreach_ptr(Node, arg, fn->args)
						expr_null_if_var_null(arg, rti, demanded);
				break;
			}
		default:
			break;
	}
}

/*
 * Return the 1-based attnos of rti that MUST be non-NULL for boolean predicate
 * qual to evaluate to TRUE.
 */
static Bitmapset *
qual_demands_notnull(const Node *qual, Index rti)
{
	Bitmapset  *out = NULL;

	if (qual == NULL)
		return NULL;
	check_stack_depth();
	switch (nodeTag(qual))
	{
		case T_NullTest:
			{
				const NullTest *nt = sift_cast_const(NullTest, qual);

				if (nt->nulltesttype == IS_NOT_NULL && !nt->argisrow)
					expr_null_if_var_null((const Node *) nt->arg, rti, &out);
				return out;
			}
		case T_BoolExpr:
			{
				const BoolExpr *be = sift_cast_const(BoolExpr, qual);

				if (be->boolop == AND_EXPR)
				{
					foreach_ptr(Node, arg, be->args)
					{
						Bitmapset  *sub = qual_demands_notnull(arg, rti);

						out = bms_add_members(out, sub);
						bms_free(sub);
					}
					return out;
				}
				if (be->boolop == OR_EXPR && be->args != NIL)
				{
					bool		first = true;

					foreach_ptr(Node, arg, be->args)
					{
						Bitmapset  *sub = qual_demands_notnull(arg, rti);

						if (first)
						{
							out = sub;
							first = false;
						}
						else
						{
							out = bms_int_members(out, sub);
							bms_free(sub);
						}
						if (bms_is_empty(out))
							break;
					}
					return out;
				}
				if (be->boolop == NOT_EXPR && list_length(be->args) == 1 && IsA(linitial(be->args), NullTest))
				{
					const NullTest *nt = sift_cast_const(NullTest, linitial(be->args));

					if (nt->nulltesttype == IS_NULL && !nt->argisrow)
						expr_null_if_var_null((const Node *) nt->arg, rti, &out);
				}
				return out;
			}
		case T_BooleanTest:
			{
				const BooleanTest *bt = sift_cast_const(BooleanTest, qual);

				if (bt->booltesttype == IS_TRUE || bt->booltesttype == IS_FALSE)
					expr_null_if_var_null((const Node *) bt->arg, rti, &out);
				return out;
			}
		case T_ScalarArrayOpExpr:
			{
				const ScalarArrayOpExpr *saop = sift_cast_const(ScalarArrayOpExpr, qual);
				const Oid	fn = OidIsValid(saop->opfuncid) ? saop->opfuncid : get_opcode(saop->opno);

				/* Only = ANY (useOr) rejects NULL LHS; ALL returns TRUE on empty array. */
				if (saop->useOr && list_length(saop->args) == 2 && OidIsValid(fn) && func_strict(fn))
					expr_null_if_var_null((const Node *) linitial(saop->args), rti, &out);
				return out;
			}
		case T_SubLink:
			{
				const SubLink *sl = sift_cast_const(SubLink, qual);

				if (sl->subLinkType == ANY_SUBLINK && sl->testexpr != NULL)
					expr_null_if_var_null(sl->testexpr, rti, &out);
				return out;
			}
		case T_OpExpr:
		case T_FuncExpr:
		case T_RelabelType:
		case T_Var:
			expr_null_if_var_null(qual, rti, &out);
			return out;
		default:
			return NULL;
	}
}

/*
 * Locate rti in jtnode and append every qual that drops non-matching rows of
 * rti (WHERE and inner/nullable-side ON clauses; never preserved-side ON).
 */
static bool
collect_rti_quals(const Node *jtnode, Index rti, List **quals_out)
{
	if (jtnode == NULL)
		return false;
	check_stack_depth();
	if (IsA(jtnode, RangeTblRef))
		return sift_cast_const(RangeTblRef, jtnode)->rtindex == (int) rti;
	if (IsA(jtnode, FromExpr))
	{
		const FromExpr *fe = sift_cast_const(FromExpr, jtnode);

		foreach_ptr(Node, child, fe->fromlist)
			if (collect_rti_quals(child, rti, quals_out))
			{
				if (fe->quals != NULL)
					*quals_out = lappend(*quals_out, fe->quals);
				return true;
			}
		return false;
	}
	if (IsA(jtnode, JoinExpr))
	{
		const JoinExpr *je = sift_cast_const(JoinExpr, jtnode);

		if (collect_rti_quals(je->larg, rti, quals_out))
		{
			if (je->quals != NULL && (je->jointype == JOIN_INNER || je->jointype == JOIN_RIGHT))
				*quals_out = lappend(*quals_out, je->quals);
			return true;
		}
		if (collect_rti_quals(je->rarg, rti, quals_out))
		{
			if (je->quals != NULL && (je->jointype == JOIN_INNER || je->jointype == JOIN_LEFT))
				*quals_out = lappend(*quals_out, je->quals);
			return true;
		}
	}
	return false;
}

static bool
union_all_setop_has_rti(const Node *n, Index rti, bool *found)
{
	if (n == NULL)
		return false;
	check_stack_depth();
	if (IsA(n, RangeTblRef))
	{
		if (sift_cast_const(RangeTblRef, n)->rtindex == (int) rti)
			*found = true;
		return true;
	}
	if (IsA(n, SetOperationStmt))
	{
		const SetOperationStmt *s = sift_cast_const(SetOperationStmt, n);

		return s->op == SETOP_UNION && s->all &&
			union_all_setop_has_rti(s->larg, rti, found) &&
			union_all_setop_has_rti(s->rarg, rti, found);
	}
	return false;
}

/*
 * Every WindowClause in q must partition by plain Var(rti, attno) so NULL rows
 * live strictly in their own window partition and cannot affect non-NULL rows.
 */
static bool
window_isolates_var(const Query *q, Index rti, AttrNumber attno)
{
	if (q->windowClause == NIL)
		return false;
	foreach_node(WindowClause, wc, q->windowClause)
	{
		bool		matched = false;

		if (wc->partitionClause == NIL)
			return false;
		foreach_node(SortGroupClause, sgc, wc->partitionClause)
		{
			const Var  *v = sift_agg_plain_var((const Node *) get_sortgroupclause_expr(sgc, q->targetList));

			if (v != NULL && v->varno == rti && v->varattno == attno)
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

static bool
window_clauses_volatile(const Query *q)
{
	foreach_node(WindowClause, wc, q->windowClause)
		if (contain_volatile_functions(wc->startOffset) || contain_volatile_functions(wc->endOffset))
			return true;
	return false;
}

static bool
rtable_has_lateral(const Query *q)
{
	foreach_node(RangeTblEntry, rte, q->rtable)
		if (rte->lateral)
			return true;
	return false;
}

static bool
passthrough_query_safe(Query *q)
{
	Node	   *tlist_chk;

	if (q->commandType != CMD_SELECT || q->setOperations != NULL ||
		q->limitCount != NULL || q->limitOffset != NULL ||
		q->rowMarks != NIL || q->hasModifyingCTE || q->hasTargetSRFs ||
		q->hasAggs || q->groupClause != NIL || q->groupingSets != NIL || q->havingQual != NULL ||
		q->distinctClause != NIL || q->hasDistinctOn || rtable_has_lateral(q))
		return false;
	if (contain_volatile_functions((Node *) q->targetList) ||
		(q->jointree != NULL && contain_volatile_functions((Node *) q->jointree)) ||
		(q->hasWindowFuncs && window_clauses_volatile(q)))
		return false;
	if (agg_query_sorts_raise(q) ||
		(q->jointree != NULL && agg_query_qual_may_raise(q, (Node *) q->jointree)))
		return false;
	tlist_chk = sift_gset_strip_bounded_arith(q, (Node *) q->targetList);
	return !agg_query_expr_may_raise(q, tlist_chk);
}

/*
 * Compute the 1-based output attnos of rti that reader strictly requires to be
 * non-NULL (from reader's WHERE/ON predicates plus safe consumer pass-through).
 */
static Bitmapset *
rti_demanded_notnull(const GsetPruneCx *cx, Query *reader, Index rti)
{
	const RangeTblEntry *rte;
	const Bitmapset *parent_demand;
	Bitmapset  *demanded = NULL;
	List	   *quals = NIL;

	if (reader->commandType != CMD_SELECT || rti < 1 || rti > (Index) list_length(reader->rtable))
		return NULL;
	rte = rt_fetch(rti, reader->rtable);
	if (rte->securityQuals != NIL)
		return NULL;

	parent_demand = lookup_demand(cx, reader);
	if (reader->setOperations != NULL)
	{
		bool		found = false;

		if (parent_demand != NULL &&
			reader->limitCount == NULL && reader->limitOffset == NULL &&
			reader->rowMarks == NIL && !reader->hasModifyingCTE && !reader->hasTargetSRFs &&
			reader->distinctClause == NIL && !reader->hasDistinctOn &&
			union_all_setop_has_rti(reader->setOperations, rti, &found) && found)
			return bms_copy(parent_demand);
		return NULL;
	}

	if (rtable_has_lateral(reader) ||
		(reader->jointree != NULL &&
		 (contain_volatile_functions((Node *) reader->jointree) ||
		  agg_query_qual_may_raise(reader, (Node *) reader->jointree))))
		return NULL;

	if (collect_rti_quals((const Node *) reader->jointree, rti, &quals))
	{
		foreach_ptr(Node, qexpr, quals)
		{
			List	   *conj = make_ands_implicit((Expr *) qexpr);

			foreach_ptr(Node, c, conj)
			{
				Bitmapset  *sub = qual_demands_notnull(c, rti);

				demanded = bms_add_members(demanded, sub);
				bms_free(sub);
			}
		}
		list_free(quals);
	}

	if (parent_demand != NULL && passthrough_query_safe(reader))
	{
		int			out_resno = -1;

		while ((out_resno = bms_next_member(parent_demand, out_resno)) >= 0)
		{
			const TargetEntry *te;
			const Var  *v;

			if (out_resno < 1 || out_resno > list_length(reader->targetList))
				continue;
			te = list_nth_node(TargetEntry, reader->targetList, out_resno - 1);
			if (te->resjunk)
				continue;
			v = sift_agg_plain_var((const Node *) te->expr);
			if (v != NULL && v->varno == rti && v->varattno > 0 &&
				(!reader->hasWindowFuncs || window_isolates_var(reader, rti, v->varattno)))
				demanded = bms_add_member(demanded, v->varattno);
		}
	}
	return demanded;
}

/*
 * Verify every WindowClause in a GROUPING SETS query partitions by the exact
 * grouping key ref (or an equal ungrouped expression).
 */
static bool
window_isolates_group_ref(Query *q, Index ref, Node *key_ungrouped)
{
	if (q->windowClause == NIL)
		return false;
	foreach_node(WindowClause, wc, q->windowClause)
	{
		bool		matched = false;

		if (wc->partitionClause == NIL)
			return false;
		foreach_node(SortGroupClause, sgc, wc->partitionClause)
		{
			if (sgc->tleSortGroupRef == ref ||
				equal(sift_agg_ungroup_expr(q, (Node *) get_sortgroupclause_expr(sgc, q->targetList)), key_ungrouped))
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

/*
 * Map a non-junk output column of a GROUPING SETS query to its tleSortGroupRef
 * in q->groupClause. Rejects expressions wrapping the key (e.g. COALESCE/CASE).
 */
static Index
output_col_group_ref(Query *q, AttrNumber out_resno, Node **ungrouped_out)
{
	TargetEntry *te;
	Node	   *te_ungrouped;

	if (out_resno < 1 || out_resno > list_length(q->targetList))
		return 0;
	te = list_nth_node(TargetEntry, q->targetList, out_resno - 1);
	if (te->resjunk)
		return 0;
	if (te->ressortgroupref != 0)
	{
		foreach_node(SortGroupClause, sgc, q->groupClause)
			if (sgc->tleSortGroupRef == te->ressortgroupref)
			{
				*ungrouped_out = sift_agg_ungroup_expr(q, (Node *) te->expr);
				return sgc->tleSortGroupRef;
			}
	}
	te_ungrouped = sift_agg_ungroup_expr(q, (Node *) te->expr);
	foreach_node(SortGroupClause, sgc, q->groupClause)
	{
		Node	   *gexpr = sift_agg_ungroup_expr(q, (Node *) get_sortgroupclause_expr(sgc, q->targetList));

		if (equal(te_ungrouped, gexpr))
		{
			*ungrouped_out = te_ungrouped;
			return sgc->tleSortGroupRef;
		}
	}
	return 0;
}

static bool
prune_query_gsets(Query *q, const Bitmapset *demanded)
{
	List	   *req_refs = NIL;
	List	   *sets;
	List	   *kept = NIL;
	int			out_resno = -1;
	Query		chk;

	if (q->groupingSets == NIL || demanded == NULL || bms_is_empty(demanded) ||
		q->commandType != CMD_SELECT || q->setOperations != NULL ||
		q->limitCount != NULL || q->limitOffset != NULL ||
		q->rowMarks != NIL || q->hasModifyingCTE || q->hasTargetSRFs ||
		q->distinctClause != NIL || q->hasDistinctOn ||
		!sift_gset_having_safe(q))
		return false;
	if (contain_volatile_functions((Node *) q->targetList) ||
		(q->hasWindowFuncs && window_clauses_volatile(q)) ||
		agg_query_sorts_raise(q))
		return false;

	chk = *q;
	chk.targetList = (List *) sift_gset_strip_bounded_arith(q, (Node *) q->targetList);
	chk.havingQual = copyObject(q->havingQual);
	if (sift_cte_postagg_raises(&chk, false, false, true))
		return false;

	while ((out_resno = bms_next_member(demanded, out_resno)) >= 0)
	{
		Node	   *key_ungrouped = NULL;
		const Index ref = output_col_group_ref(q, (AttrNumber) out_resno, &key_ungrouped);

		if (ref == 0)
			continue;
		if (q->hasWindowFuncs && !window_isolates_group_ref(q, ref, key_ungrouped))
			continue;
		req_refs = list_append_unique_int(req_refs, (int) ref);
	}
	if (req_refs == NIL)
		return false;

	sets = expand_grouping_sets(q->groupingSets, q->groupDistinct, GSET_PRUNE_MAX_SETS);
	if (sets == NIL || list_length(sets) >= GSET_PRUNE_MAX_SETS)
	{
		list_free(req_refs);
		return false;
	}
	foreach_ptr(List, set, sets)
	{
		bool		keep = true;

		foreach_int(ref, req_refs)
			if (!list_member_int(set, ref))
			{
				keep = false;
				break;
			}
		if (keep)
			kept = lappend(kept, makeGroupingSet(set == NIL ? GROUPING_SET_EMPTY : GROUPING_SET_SIMPLE,
												 list_copy(set), -1));
	}
	list_free(req_refs);

	/* Never leave groupingSets empty; skip if nothing was pruned. */
	if (kept == NIL || list_length(kept) == list_length(sets))
		return false;

	/* Preserve PostgreSQL's parser invariant: every groupClause ref must appear in some kept set. */
	foreach_node(SortGroupClause, sgc, q->groupClause)
	{
		bool		covered = false;

		foreach_node(GroupingSet, gs, kept)
		{
			if (list_member_int(gs->content, (int) sgc->tleSortGroupRef))
			{
				covered = true;
				break;
			}
		}
		if (!covered)
			return false;
	}

	q->groupingSets = list_length(kept) == 1 ? kept : list_make1(makeGroupingSet(GROUPING_SET_SETS, kept, -1));
	q->groupDistinct = false;
	return true;
}

static void
scan_rtable_for_cte(Query *q, CteReaderFind *w)
{
	Index		rti = 0;

	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		rti++;
		if (rte->rtekind != RTE_CTE || rte->self_reference ||
			rte->ctelevelsup != (Index) w->depth || strcmp(rte->ctename, w->cte->ctename) != 0)
			continue;

		Bitmapset  *rd = rti_demanded_notnull(w->cx, q, rti);

		if (w->found == 0)
			w->demand = rd;
		else
		{
			w->demand = bms_int_members(w->demand, rd);
			bms_free(rd);
		}
		w->found++;
		if (bms_is_empty(w->demand))
		{
			w->aborted = true;
			return;
		}
	}
}

static bool
find_cte_readers_walker(Node *n, CteReaderFind *w)
{
	if (n == NULL || w->aborted)
		return w->aborted;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);

		w->depth++;
		scan_rtable_for_cte(q, w);
		if (!w->aborted)
			query_tree_walker(q, find_cte_readers_walker, w, 0);
		w->depth--;
		return w->aborted;
	}
	return expression_tree_walker(n, find_cte_readers_walker, w);
}

static Bitmapset *
cte_demanded_notnull(GsetPruneCx *cx, Query *owner, const CommonTableExpr *cte, int cte_idx)
{
	CteReaderFind w = {.cx = cx,.cte = cte,.depth = 0};
	const int	nctes = list_length(owner->cteList);

	if (cte->cterecursive || cte->cterefcount <= 0 || !IsA(cte->ctequery, Query))
		return NULL;
	scan_rtable_for_cte(owner, &w);
	if (!w.aborted)
		query_tree_walker(owner, find_cte_readers_walker, &w, QTW_IGNORE_CTE_SUBQUERIES);
	for (int j = cte_idx + 1; j < nctes && !w.aborted; j++)
	{
		CommonTableExpr *later = list_nth_node(CommonTableExpr, owner->cteList, j);

		find_cte_readers_walker(later->ctequery, &w);
	}
	/* Must account for every reference to the CTE. */
	if (w.aborted || w.found == 0 || w.found != cte->cterefcount)
	{
		bms_free(w.demand);
		return NULL;
	}
	return w.demand;
}

static void prune_walk_query(GsetPruneCx *cx, Query *q, Bitmapset *demanded);

static bool
prune_sublinks_walker(Node *n, GsetPruneCx *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, SubLink))
	{
		SubLink    *sl = castNode(SubLink, n);

		if (sl->subselect != NULL && IsA(sl->subselect, Query))
			prune_walk_query(cx, castNode(Query, sl->subselect), NULL);
		return expression_tree_walker(sl->testexpr, prune_sublinks_walker, cx);
	}
	if (IsA(n, Query))
		return false;
	return expression_tree_walker(n, prune_sublinks_walker, cx);
}

static void
prune_walk_query(GsetPruneCx *cx, Query *q, Bitmapset *demanded)
{
	Index		rti = 0;

	if (q == NULL)
		return;
	check_stack_depth();
	record_demand(cx, q, demanded);

	if (q->groupingSets != NIL && demanded != NULL && prune_query_gsets(q, demanded))
		cx->changed = true;

	/* Propagate top-down to RTE_SUBQUERY children before walking CTEs in reverse. */
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		rti++;
		if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
			prune_walk_query(cx, rte->subquery, rti_demanded_notnull(cx, q, rti));
	}
	if (q->hasSubLinks)
		query_tree_walker(q, prune_sublinks_walker, cx, QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES);

	/* Reverse CTE order ensures all consumers of cte[i] are already recorded. */
	for (int i = list_length(q->cteList) - 1; i >= 0; i--)
	{
		CommonTableExpr *cte = list_nth_node(CommonTableExpr, q->cteList, i);

		if (!IsA(cte->ctequery, Query))
			continue;
		prune_walk_query(cx, castNode(Query, cte->ctequery), cte_demanded_notnull(cx, q, cte, i));
	}
}

bool
sift_agg_prune_grouping_sets(Query *q)
{
	GsetPruneCx cx = {0};

	if (q == NULL || q->commandType != CMD_SELECT || q->hasModifyingCTE ||
		!has_grouping_sets_walker((Node *) q, NULL))
		return false;
	prune_walk_query(&cx, q, NULL);
	foreach_ptr(GsetDemand, d, cx.demands)
	{
		bms_free(d->cols);
		pfree(d);
	}
	list_free(cx.demands);
	return cx.changed;
}
