/*
 * agg/plan/distinct_key.c - reduce COUNT(DISTINCT k) [FILTER (WHERE P)] to
 * per-group non-NULL presence when k is proven equal to a grouping key present
 * in every grouping set of the query with the same equality operator and
 * collation: within each group k takes at most one non-NULL equivalence class,
 * so:
 *   - unfiltered (non-rowtype): CASE WHEN k IS NULL THEN 0::bigint ELSE 1::bigint END
 *     (every grouping set is non-empty, so every emitted group has >= 1 row);
 *   - filtered (or rowtype): CASE WHEN COUNT(k) [FILTER (WHERE P)] = 0 THEN 0::bigint ELSE 1::bigint END
 * with zero distinct hash set and zero temp spill.
 */
#include "postgres.h"

#include "catalog/namespace.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parse_agg.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/expr/pg.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/int.h"
#include "agg/plan/preagg_am.h"
#include "agg/safety.h"
#include "core/compat.h"

typedef struct DistinctKeyCx
{
	Query	   *q;
	List	   *sets;			/* expanded grouping sets, or NIL for plain GROUP BY */
	bool		changed;
} DistinctKeyCx;

static bool
ref_in_all_sets(const List *sets, Index ref)
{
	foreach_ptr(List, set, sets)
		if (!list_member_int(set, (int) ref))
			return false;
	return true;
}

static const Expr *
match_group_key(const DistinctKeyCx *cx, const Expr *arg, Oid dist_eqop)
{
	const Oid	arg_coll = exprCollation((Node *) arg);
	const Node *arg_base = sift_strip_relabel_const(sift_agg_ungroup_expr(cx->q, (Node *) arg));

	foreach_node(SortGroupClause, sgc, cx->q->groupClause)
	{
		const Expr *gexpr;
		const Node *gbase;

		if (cx->q->groupingSets != NIL && !ref_in_all_sets(cx->sets, sgc->tleSortGroupRef))
			continue;
		if (!OidIsValid(sgc->eqop) || sgc->eqop != dist_eqop)
			continue;
		gexpr = (const Expr *) get_sortgroupclause_expr(sgc, cx->q->targetList);
		if (gexpr == NULL || exprCollation((Node *) gexpr) != arg_coll)
			continue;
		gbase = sift_strip_relabel_const(sift_agg_ungroup_expr(cx->q, (Node *) gexpr));
		if (equal(arg_base, gbase))
			return gexpr;
	}
	return NULL;
}

static Node *
make_zero_or_one(Expr *is_zero, int location)
{
	CaseWhen   *when = makeNode(CaseWhen);
	CaseExpr   *ce = makeNode(CaseExpr);

	when->expr = is_zero;
	when->result = (Expr *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, true);
	ce->casetype = INT8OID;
	ce->casecollid = InvalidOid;
	ce->args = list_make1(when);
	ce->defresult = (Expr *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(1), false, true);
	ce->location = location;
	return (Node *) ce;
}

static Node *
make_presence_case(const Aggref *a, const Expr *gexpr)
{
	if (a->aggfilter == NULL && !type_is_rowtype(exprType((Node *) gexpr)))
	{
		NullTest   *nt = makeNode(NullTest);

		nt->arg = (Expr *) copyObject(gexpr);
		nt->nulltesttype = IS_NULL;
		nt->argisrow = false;
		nt->location = a->location;
		return make_zero_or_one((Expr *) nt, a->location);
	}
	else
	{
		Aggref	   *cnt = copyObject((Aggref *) a);
		Expr	   *zero = (Expr *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, true);
		Oid			eq = OpernameGetOprid(list_make1(makeString("=")), INT8OID, INT8OID);
		OpExpr	   *is_zero;

		cnt->aggdistinct = NIL;
		linitial_node(TargetEntry, cnt->args)->ressortgroupref = 0;
		cnt->aggno = cnt->aggtransno = -1;
		is_zero = (OpExpr *) make_opclause(eq, BOOLOID, false,
										   (Expr *) cnt, zero, InvalidOid, InvalidOid);
		is_zero->opfuncid = get_opcode(eq);
		return make_zero_or_one((Expr *) is_zero, a->location);
	}
}

static Node *
mutate_distinct_key(Node *n, DistinctKeyCx *cx)
{
	if (n == NULL)
		return NULL;
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, Aggref))
	{
		const Aggref *a = (const Aggref *) n;

		if (a->agglevelsup == 0 && a->aggfnoid == F_COUNT_ANY && a->aggtype == INT8OID &&
			!a->aggstar && !a->aggvariadic && a->aggkind == AGGKIND_NORMAL &&
			a->aggorder == NIL && list_length(a->args) == 1 && list_length(a->aggdistinct) == 1)
		{
			const TargetEntry *te = linitial_node(TargetEntry, a->args);
			const SortGroupClause *dsgc = linitial_node(SortGroupClause, a->aggdistinct);
			const Expr *arg = te->expr;
			const Expr *gexpr;

			if (te->ressortgroupref != 0 && dsgc->tleSortGroupRef == te->ressortgroupref &&
				OidIsValid(dsgc->eqop) && arg != NULL &&
				!contain_volatile_functions((Node *) arg) &&
				!checkExprHasSubLink((Node *) arg) &&
				!expression_returns_set((Node *) arg) &&
				(gexpr = match_group_key(cx, arg, dsgc->eqop)) != NULL)
			{
				cx->changed = true;
				return make_presence_case(a, gexpr);
			}
		}
	}
	return expression_tree_mutator(n, mutate_distinct_key, cx);
}

static bool
walk_distinct_keys(Node *n, bool *found)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
		*found |= sift_agg_distinct_key_presence((Query *) n);
	else
		expression_tree_walker(n, walk_distinct_keys, found);
	return false;
}

bool
sift_agg_distinct_key_presence(Query *q)
{
	bool		found = false;

	if (q->commandType == CMD_SELECT && q->hasAggs && q->groupClause != NIL &&
		q->rowMarks == NIL && q->setOperations == NULL)
	{
		DistinctKeyCx cx = {.q = q};

		if (q->groupingSets != NIL)
			cx.sets = expand_grouping_sets(q->groupingSets, q->groupDistinct, 256);
		if (q->groupingSets == NIL || (cx.sets != NIL && list_length(cx.sets) < 256))
		{
			q->targetList = (List *) mutate_distinct_key((Node *) q->targetList, &cx);
			if (q->havingQual != NULL)
				q->havingQual = mutate_distinct_key(q->havingQual, &cx);
			if (cx.changed)
			{
				q->hasAggs = contain_aggs_of_level((Node *) q->targetList, 0) ||
					contain_aggs_of_level(q->havingQual, 0);
				found = true;
			}
		}
	}
	query_tree_walker(q, walk_distinct_keys, &found, 0);
	return found;
}

bool
sift_agg_col_only_elem_slot0(const SiftAggSpec *spec, const SiftAggCol *c, bool reject_empty)
{
	if (c->derive == 0)
		return c->src == SAGG_SRC_ELEM && c->slot == 0;
	{
		const SiftAggDerive *d = &spec->derive[c->derive - 1];

		if (d->kind != SVD_PG_EXPR)
		{
			for (int i = 0; i < d->ncond; i++)
				if (!sift_agg_col_only_elem_slot0(spec, &d->cond[i], reject_empty))
					return false;
			return sift_agg_col_only_elem_slot0(spec, &d->src, reject_empty);
		}
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, d, &it);
			if (reject_empty && it.nin == 0)
				return false;
			for (int i = 0; i < it.nin; i++)
				if (!sift_agg_col_only_elem_slot0(spec, &it.col[i], reject_empty))
					return false;
			return true;
		}
	}
}

/*
 * Keep COUNT(DISTINCT row_key) exact when lowering it to SAGG_COUNT_ROWS would
 * lose a stored distinct id set: either an expansion feeds a lookup on element
 * values (inner or left), or the grouping omits the map key while a cube stores
 * the element distinct set.
 */
bool
sift_agg_mapped_distinct_cells(const AggPlan *p)
{
	const SiftAggExt *x = p->xseed;
	bool		has_elem_key = false;

	if (x != NULL && x->ndims > 0)
		for (int d = 0; d < x->ndims; d++)
			for (int k = 0; k < x->dim[d].nkeys; k++)
				if (x->dim[d].fsrc[k] == SAGG_SRC_ELEM)
				{
					if ((x->elem.fn == SAGG_E_EACH || x->elem.fn == SAGG_E_EACH_TEXT) &&
						x->dim[d].mode == SAGG_J_LEFT_EQUI)
						return sift_agg_preagg_has_elem_distinct(p->rel);
					return true;
				}
	for (int i = 0; i < p->spec.nkeys; i++)
		if (sift_agg_col_only_elem_slot0(&p->spec, &p->spec.key[i], true))
		{
			has_elem_key = true;
			break;
		}
	return !has_elem_key && sift_agg_preagg_has_elem_distinct(p->rel);
}
