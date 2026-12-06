/*
 * agg/plan/const_keys.c - a constant key of grouping sets. It splits no group, so the scan does not group by it, but a set without it nulls it in its rows: the scan computes its
 * GROUPING() and the output is CASE WHEN GROUPING(c) = 0 THEN c END. PostgreSQL 17 hands the key over as the bare constant, which no plan above maps to a column of the scan; 18 as a
 * placeholder the grouping nulls, whose expression this one replaces (a placeholder is equal to another of its id whatever its expression: the sort above still finds its key).
 */
#include "postgres.h"

#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"

#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan/qual.h"

static GroupingFunc *
const_key_grouping(Index ref, const Const *c)
{
	GroupingFunc *gf = makeNode(GroupingFunc);

	gf->args = list_make1(copyObjectImpl(c));
	gf->refs = list_make1_int((int) ref);
	gf->location = -1;
	return gf;
}

static const Const *
const_of(const Node *e)
{
	while (IsA(e, PlaceHolderVar))
		e = (const Node *) ((const PlaceHolderVar *) e)->phexpr;
	return IsA(e, Const) ? (const Const *) e : NULL;
}

static GroupingFunc *
output_grouping(Index ref, const Const *key, List *scan_tlist)
{
	GroupingFunc *gf = ref != 0 && key != NULL ? const_key_grouping(ref, key) : NULL;

	return gf != NULL && tlist_member((Expr *) gf, scan_tlist) != NULL ? gf : NULL;
}

bool
sift_agg_const_keys_as_written(const AggPlan *p)
{
	const PathTarget *target = p->out->reltarget;

	if (p->spec.nsets != 0)
		foreach_ptr(Expr, e, target->exprs)
			if (IsA(e, Const) && output_grouping(get_pathtarget_sortgroupref(target, foreach_current_index(e)), (const Const *) e, p->scan_tlist) != NULL)
				return false;
	return true;
}

int
sift_agg_const_keys_number(AggPlan *p, int nexprs)
{
	int			nconst = 0;

	for (int i = 0; i < nexprs; i++)
		if (p->key_bit[i] == -2)
			p->key_bit[i] = p->spec.nkeys + nconst++;
	return nconst;
}

bool
sift_agg_const_key_groupings(AggPlan *p, List **out)
{
	for (int i = 0; i < list_length(p->root->processed_groupClause); i++)
	{
		SortGroupClause *sgc = list_nth(p->root->processed_groupClause, i);
		GroupingFunc *gf;

		if (p->key_bit[i] < p->spec.nkeys)
			continue;
		gf = const_key_grouping(sgc->tleSortGroupRef, const_of((Node *) get_sortgroupclause_expr(sgc, p->root->parse->targetList)));
		if (list_member(*out, gf))
			return agg_refused_at(p, AGG_REFUSE_KEY, (Node *) gf);
		*out = lappend(*out, gf);
	}
	return true;
}

/* the output of a constant key: the constant in the rows of the sets that hold it, NULL in the others */
static Node *
nulled_by_sets(GroupingFunc *gf, const Const *c)
{
	OpExpr	   *held = (OpExpr *) make_opclause(Int4EqualOperator, BOOLOID, false, (Expr *) gf, (Expr *) makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(0), false, true),
											 InvalidOid, InvalidOid);

	set_opfuncid(held);
	return sift_agg_case_when((Node *) held, (Node *) copyObject(c));
}

typedef struct ConstOut
{
	List	   *phvs;			/* the placeholders of the keys replaced, with their new expressions */
} ConstOut;

static Node *
phv_mutator(Node *n, ConstOut *c)
{
	if (n != NULL && IsA(n, PlaceHolderVar))
		foreach_node(PlaceHolderVar, phv, c->phvs)
			if (phv->phid == ((PlaceHolderVar *) n)->phid)
				return copyObject((Node *) phv);
	return expression_tree_mutator(n, phv_mutator, c);
}

List *
sift_agg_const_keys_output(PlannerInfo *root, List *tlist, List *scan_tlist, List **qual)
{
	ConstOut	c = {NIL};

	if (root->parse->groupingSets == NIL)
		return tlist;
	foreach_node(TargetEntry, te, tlist)
	{
		const Const *k = const_of((Node *) te->expr);
		GroupingFunc *gf = output_grouping(te->ressortgroupref, k, scan_tlist);
		Node	   *out;

		if (gf == NULL)
			continue;
		out = nulled_by_sets(gf, k);
		if (IsA(te->expr, PlaceHolderVar))
		{
			PlaceHolderVar *phv = copyObject((PlaceHolderVar *) te->expr);

			phv->phexpr = (Expr *) out;
			c.phvs = lappend(c.phvs, phv);
			out = (Node *) phv;
		}
		te->expr = (Expr *) out;
	}
	*qual = (List *) phv_mutator((Node *) *qual, &c);
	return (List *) phv_mutator((Node *) tlist, &c);
}
