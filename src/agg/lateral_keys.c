/*
 * agg/lateral_keys.c - the parts of the query that runs a lateral sub-select for each key of the fact rows (agg/lateral_keys.h): the columns of the fact table it reads, those columns as the
 * columns of the query of the keys, the relation of a sub-select and the keys the rows of the fact table hold.
 */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "utils/selfuncs.h"

#include "agg/lateral_keys.h"

/* the columns of the fact table that a sub-select reads one level up; ok unset when it reads another relation outside itself */
typedef struct FactCols
{
	Index		fact;
	List	   *cols;
	bool		ok;
} FactCols;

static bool
fact_cols_walker(Node *n, FactCols *f)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var) && ((const Var *) n)->varlevelsup > 0)
	{
		const Var  *v = (const Var *) n;
		bool		seen = false;

		f->ok &= v->varlevelsup == 1 && v->varno == f->fact && v->varattno > 0;
		foreach_node(Var, c, f->cols)
			seen |= c->varattno == v->varattno;
		if (f->ok && !seen)
			f->cols = lappend(f->cols, copyObject((Var *) v));
		return false;
	}
	return expression_tree_walker(n, fact_cols_walker, f);
}

/* the column of the fact table as the column of the keys at the level up levels above: its place among cols */
typedef struct KeyCols
{
	Index		fact;
	List	   *cols;
	int			up;
} KeyCols;

static Node *
key_cols_mutator(Node *n, KeyCols *k)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && ((const Var *) n)->varno == k->fact && ((const Var *) n)->varlevelsup == k->up)
	{
		Var		   *v = copyObject((Var *) n);
		int			at = 0;

		foreach_node(Var, c, k->cols)
		{
			at++;
			if (c->varattno == v->varattno)
				break;
		}
		v->varno = v->varnosyn = 1;
		v->varattno = v->varattnosyn = at;
		v->varnullingrels = NULL;
		return (Node *) v;
	}
	return expression_tree_mutator(n, key_cols_mutator, k);
}

List *
sift_agg_fact_cols(Query *sub, Index fact)
{
	FactCols	f = {fact, NIL, true};

	query_tree_walker(sub, fact_cols_walker, &f, 0);
	return f.ok ? f.cols : NIL;
}

Query *
sift_agg_key_cols_query(const Query *sub, Index fact, List *cols)
{
	KeyCols		k = {fact, cols, 1};

	return query_tree_mutator((Query *) copyObject(sub), key_cols_mutator, &k, 0);
}

Node *
sift_agg_key_cols(Node *n, Index fact, List *cols)
{
	KeyCols		k = {fact, cols, 0};

	return key_cols_mutator(n, &k);
}

RangeTblEntry *
sift_agg_subquery_rte(Query *sub, const char *name, bool lateral)
{
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	List	   *cols = NIL;

	foreach_node(TargetEntry, te, sub->targetList)
		if (!te->resjunk)
			cols = lappend(cols, makeString(pstrdup(te->resname != NULL ? te->resname : "c")));
	rte->rtekind = RTE_SUBQUERY;
	rte->subquery = sub;
	rte->lateral = lateral;
	rte->eref = makeAlias(name, cols);
	rte->inFromCl = true;
	return rte;
}

/* the keys of the fact rows the sub-select is run for: the rows of the fact table its own conditions keep (not those of the joins above it), at most the distinct values of its columns cols */
double
sift_agg_fact_keys(PlannerInfo *root, const RelOptInfo *fact, List *cols)
{
	double		keys = 1;

	foreach_node(Var, c, cols)
	{
		Var		   *v = copyObject(c);
		VariableStatData vd;
		bool		isdefault;

		v->varno = v->varnosyn = fact->relid;
		v->varlevelsup = 0;
		examine_variable(root, (Node *) v, 0, &vd);
		keys *= get_variable_numdistinct(&vd, &isdefault);
		ReleaseVariableStats(vd);
	}
	return Min(clamp_row_est(fact->tuples * clauselist_selectivity(root, fact->baserestrictinfo, 0, JOIN_INNER, NULL)), keys);
}
