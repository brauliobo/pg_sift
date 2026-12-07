/*
 * agg/lateral_keys.c - the parts of the query that runs a lateral sub-select for each key of the rows before it (agg/lateral_keys.h): the outer columns it reads, those columns as the
 * columns of the query of the keys, that query, the relation of a sub-select and the keys the rows hold.
 */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parse_clause.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/selfuncs.h"
#include "utils/typcache.h"

#include "agg/lateral_keys.h"
#include "agg/plan/ast.h"

/* the columns of the relations one level up that a sub-select reads; ok unset when it reads a system column or a relation further up */
typedef struct OuterCols
{
	List	   *cols;
	bool		ok;
} OuterCols;

static bool
same_col(const Var *a, const Var *b)
{
	return a->varno == b->varno && a->varattno == b->varattno;
}

static bool
outer_cols_walker(Node *n, OuterCols *f)
{
	if (n == NULL)
		return false;
	if (IsA(n, PlaceHolderVar))
	{
		f->ok = false;
		return false;
	}
	if (IsA(n, Var) && ((const Var *) n)->varlevelsup > 0)
	{
		const Var  *v = (const Var *) n;
		bool		seen = false;

		f->ok &= v->varlevelsup == 1 && v->varattno > 0;
		foreach_node(Var, c, f->cols)
			seen |= same_col(c, v);
		if (f->ok && !seen)
			f->cols = lappend(f->cols, copyObject((Var *) v));
		return false;
	}
	return expression_tree_walker(n, outer_cols_walker, f);
}

/* a column of cols as the column of the keys at the level up levels above: its place among cols */
typedef struct KeyCols
{
	List	   *cols;
	int			up;
} KeyCols;

static Node *
key_cols_mutator(Node *n, KeyCols *k)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && ((const Var *) n)->varlevelsup == k->up)
		foreach_node(Var, c, k->cols)
			if (same_col(c, (const Var *) n))
			{
				Var		   *v = copyObject((Var *) n);

				v->varno = v->varnosyn = 1;
				v->varattno = v->varattnosyn = foreach_current_index(c) + 1;
				v->varnullingrels = NULL;
				return (Node *) v;
			}
	return expression_tree_mutator(n, key_cols_mutator, k);
}

List *
sift_agg_outer_cols(Query *sub)
{
	OuterCols	f = {NIL, true};

	query_tree_walker(sub, outer_cols_walker, &f, 0);
	return f.ok ? f.cols : NIL;
}

bool
sift_agg_outer_cols_match(List *cols, List *probes)
{
	if (cols == NIL)
		return false;
	foreach_ptr(Node, probe, probes)
		if (!IsA(probe, Var))
			return false;
	foreach_node(Var, c, cols)
	{
		bool		matched = false;

		foreach_node(Var, p, probes)
			matched |= same_col(p, c);
		if (!matched)
			return false;
	}
	return true;
}

Query *
sift_agg_key_cols_query(const Query *sub, List *cols)
{
	KeyCols		k = {cols, 1};

	return query_tree_mutator((Query *) copyObject(sub), key_cols_mutator, &k, 0);
}

Node *
sift_agg_key_cols(Node *n, List *cols)
{
	KeyCols		k = {cols, 0};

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

typedef struct Remap
{
	const Index *map;
	bool		ok;
} Remap;

static Node *
remap_mutator(Node *n, Remap *m)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		m->ok &= v->varlevelsup == 0 && m->map[v->varno] != 0;
		v->varno = v->varnosyn = m->map[v->varno];
		v->varnullingrels = NULL;
		return (Node *) v;
	}
	if (IsA(n, Param) || IsA(n, SubPlan) || IsA(n, PlaceHolderVar))
		m->ok = false;
	return expression_tree_mutator(n, remap_mutator, m);
}

Node *
sift_agg_remap_columns(Node *n, const Index *map, bool *ok)
{
	Remap		m = {map, true};
	Node	   *out = remap_mutator(n, &m);

	*ok &= m.ok;
	return out;
}

/* the relation of root as the relation at of the query of the keys (2 levels below root: root -> keyed_query -> sift_keys); NULL when unsafe or unreadable there */
static RangeTblEntry *
keys_rte(PlannerInfo *root, Query *q, const RelOptInfo *rel, const Index *map)
{
	RangeTblEntry *rte = copyObject(planner_rt_fetch(rel->relid, root));
	bool		ok = true;

	switch (rte->rtekind)
	{
		case RTE_RELATION:
		case RTE_FUNCTION:
			break;
		case RTE_CTE:
			if (rte->self_reference)
				return NULL;
			rte->ctelevelsup += 2;
			break;
		case RTE_SUBQUERY:
			if (rte->subquery == NULL || rte->security_barrier || rte->lateral ||
				rte->subquery->hasModifyingCTE || rte->subquery->rowMarks != NIL ||
				contain_volatile_functions((Node *) rte->subquery) ||
				contain_vars_of_level((Node *) rte->subquery, 1))
				return NULL;
			IncrementVarSublevelsUp((Node *) rte->subquery, 2, 1);
			break;
		case RTE_VALUES:
			if (contain_volatile_functions((Node *) rte->values_lists) ||
				contain_vars_of_level((Node *) rte->values_lists, 1))
				return NULL;
			break;
		default:
			return NULL;
	}
	if (rte->perminfoindex != 0)
	{
		q->rteperminfos = lappend(q->rteperminfos, copyObject(getRTEPermissionInfo(root->parse->rteperminfos, rte)));
		rte->perminfoindex = list_length(q->rteperminfos);
	}
	rte->securityQuals = NIL;
	rte->functions = (List *) sift_agg_remap_columns((Node *) rte->functions, map, &ok);
	return ok ? rte : NULL;
}

Query *
sift_agg_keys_query(PlannerInfo *root, List *rels, List *quals, List *cols)
{
	Query	   *q = sift_agg_make_query(NIL, NIL, NIL, NULL, NIL);
	Index	   *map = palloc0(root->simple_rel_array_size * sizeof(Index));
	List	   *from = NIL,
			   *conds = NIL;

	quals = list_copy(quals);

	foreach_node(RelOptInfo, rel, rels)
		map[rel->relid] = foreach_current_index(rel) + 1;
	foreach_node(RelOptInfo, rel, rels)
	{
		RangeTblEntry *rte = keys_rte(root, q, rel, map);

		if (rte == NULL)
			return NULL;
		q->rtable = lappend(q->rtable, rte);
		from = lappend(from, sift_agg_rtr(list_length(q->rtable)));
		foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
			quals = lappend(quals, ri->clause);
	}
	foreach_ptr(Node, c, quals)
	{
		bool		ok = true;
		Node	   *r = sift_agg_remap_columns(c, map, &ok);

		if (ok)
			conds = lappend(conds, r);
	}
	q->jointree = makeFromExpr(from, conds == NIL ? NULL : (Node *) make_ands_explicit(conds));
	foreach_node(Var, c, cols)
	{
		TargetEntry *te = sift_agg_tlist_add(&q->targetList,
			(Expr *) makeVar(map[c->varno], c->varattno, c->vartype, c->vartypmod, c->varcollid, 0),
			psprintf("sift_col%d", foreach_current_index(c) + 1), false);
		SortGroupClause *sgc;

		if ((sgc = sift_agg_sort_clause(q, te)) == NULL)
			return NULL;
		q->distinctClause = lappend(q->distinctClause, sgc);
	}
	return q;
}

/*
 * the keys the sub-select is run for: the rows of the first relation (the fact table) its own conditions keep (not those of the joins above it), crossed with the rows of the others, at most the
 * distinct values of the columns cols
 */
double
sift_agg_keys_rows(PlannerInfo *root, List *rels, List *cols)
{
	const RelOptInfo *fact = linitial_node(RelOptInfo, rels);
	double		keys = 1;
	double		rows = clamp_row_est(fact->tuples * clauselist_selectivity(root, fact->baserestrictinfo, 0, JOIN_INNER, NULL));

	foreach_node(RelOptInfo, rel, rels)
		if (rel != fact)
			rows *= Max(rel->rows, 1.0);
	foreach_node(Var, c, cols)
	{
		Var		   *v = copyObject(c);
		VariableStatData vd;
		bool		isdefault;

		v->varlevelsup = 0;
		examine_variable(root, (Node *) v, 0, &vd);
		keys *= get_variable_numdistinct(&vd, &isdefault);
		ReleaseVariableStats(vd);
	}
	return Min(rows, keys);
}
