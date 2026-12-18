/*
 * agg/lateral_keys.c - the parts of the query that runs a lateral sub-select for each key of the rows before it (agg/lateral_keys.h): the outer columns it reads, those columns as the
 * columns of the query of the keys, that query, the relation of a sub-select and the keys the rows hold.
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "access/transam.h"
#include "catalog/pg_inherits.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "parser/parse_clause.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "utils/typcache.h"

#include "agg/exists_plan.h"
#include "agg/join/shape.h"
#include "agg/lateral_keys.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/safety.h"
#include "agg/unique_key.h"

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

typedef struct LiftOuter
{
	const Index *map;
	bool		ok;
} LiftOuter;

static Node *
lift_outer_mutator(Node *n, LiftOuter *l)
{
	Var		   *v;

	if (n == NULL)
		return NULL;
	if (!IsA(n, Var))
		return expression_tree_mutator(n, lift_outer_mutator, l);
	v = copyObject((Var *) n);
	if (v->varlevelsup == 1)
	{
		v->varno = v->varnosyn = l->map[v->varno];
		l->ok &= v->varno != 0;
	}
	else if (v->varlevelsup == 2)
		v->varlevelsup = 1;
	else if (v->varlevelsup > 2)
		l->ok = false;
	v->varnullingrels = NULL;
	return (Node *) v;
}

Query *
sift_agg_lift_outer_cols(const Query *sub, const Index *map)
{
	LiftOuter	l = {map, true};
	Query	   *q = query_tree_mutator((Query *) copyObject(sub), lift_outer_mutator, &l, 0);

	return l.ok ? q : NULL;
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
	if (IsA(n, Param))
	{
		if (((const Param *) n)->paramkind == PARAM_EXTERN)
			return copyObject(n);
		m->ok = false;
		return n;
	}
	if (IsA(n, SubPlan) || IsA(n, PlaceHolderVar))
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

static bool
tie_ok(PlannerInfo *root, Relids all, Relids rel_ids, const RestrictInfo *ri)
{
	const List *joins;
	Node	   *c = (Node *) ri->clause;

	if (!bms_is_subset(ri->required_relids, all) || !bms_overlap(ri->required_relids, rel_ids) ||
		bms_num_members(ri->required_relids) < 2 || agg_node_may_raise(c) ||
		contain_volatile_functions(c) || contain_subplans(c) || agg_node_has_param(c))
		return false;
	joins = pull_var_clause(c, PVC_RECURSE_PLACEHOLDERS);
	foreach_node(Var, v, joins)
		if (v->varlevelsup != 0 || !bms_is_member(v->varno, all))
			return false;
	return true;
}

void
sift_agg_keys_add_scope_rel(PlannerInfo *root, int r, List **rels)
{
	RelOptInfo *rel = r > 0 && r < root->simple_rel_array_size ? root->simple_rel_array[r] : NULL;
	const RangeTblEntry *rte;
	Relids		all = NULL;
	List	   *ties;
	bool		has_tie = false;

	if (rel == NULL || rel->reloptkind != RELOPT_BASEREL || rel->lateral_relids != NULL || list_member_ptr(*rels, rel))
		return;
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		if (sj->jointype != JOIN_INNER && sj->jointype != JOIN_SEMI && bms_is_member(r, sj->syn_righthand))
			return;
	rte = planner_rt_fetch(r, root);
	if (rte->rtekind != RTE_RELATION && (rte->rtekind != RTE_CTE || rte->self_reference) &&
		rte->rtekind != RTE_VALUES && rte->rtekind != RTE_SUBQUERY)
		return;
	if (rte->rtekind == RTE_SUBQUERY &&
		(rte->subquery == NULL || rte->security_barrier || rte->lateral ||
		 rte->subquery->hasModifyingCTE || rte->subquery->rowMarks != NIL ||
		 contain_volatile_functions((Node *) rte->subquery) ||
		 contain_vars_of_level((Node *) rte->subquery, 1) ||
		 agg_node_may_raise((Node *) rte->subquery)))
		return;
	if (agg_rinfos_may_raise(rel->baserestrictinfo))
		return;
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		if (contain_volatile_functions((Node *) ri->clause) || contain_subplans((Node *) ri->clause) ||
			agg_node_has_param((Node *) ri->clause))
			return;
	if (rte->rtekind == RTE_RELATION && (agg_rte_has_rls(root, rte) || has_subclass(rte->relid)))
		return;
	if (rte->rtekind == RTE_VALUES && (contain_volatile_functions((Node *) rte->values_lists) ||
		agg_node_may_raise((Node *) rte->values_lists) || contain_var_clause((Node *) rte->values_lists) ||
		contain_subplans((Node *) rte->values_lists) || agg_node_has_param((Node *) rte->values_lists)))
		return;
	foreach_node(RelOptInfo, prev, *rels)
		if (prev->relid < (Index) root->simple_rel_array_size && root->simple_rel_array[prev->relid] != NULL)
			all = bms_add_members(all, prev->relids);
	all = bms_add_members(all, rel->relids);
	ties = list_concat(generate_join_implied_equalities(root, all, bms_difference(all, rel->relids), rel, NULL), rel->joininfo);
	foreach_node(RestrictInfo, ri, ties)
		if (tie_ok(root, all, rel->relids, ri))
		{
			has_tie = true;
			break;
		}
	if (has_tie)
		*rels = lappend(*rels, rel);
}

Query *
sift_agg_keys_query(PlannerInfo *root, List *rels, List *quals, List *cols)
{
	Query	   *q = sift_agg_make_query(NIL, NIL, NIL, NULL, NIL);
	Index	   *map = palloc0(Max(root->simple_rel_array_size, list_length(root->parse->rtable) + 1) * sizeof(Index));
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

static const RestrictInfo *
fixed_index_key_qual(const IndexPath *path, int col)
{
	IndexOptInfo *ix = path->indexinfo;

	foreach_node(IndexClause, ic, path->indexclauses)
	{
		if (ic->indexcol != col || ic->lossy)
			continue;
		foreach_node(RestrictInfo, ri, ic->indexquals)
		{
			OpExpr	   *op;
			Node	   *rhs;
			Oid			opno;

			if (!IsA(ri->clause, OpExpr))
				continue;
			op = (OpExpr *) ri->clause;
			if (list_length(op->args) != 2)
				continue;
			rhs = lsecond(op->args);
			opno = op->opno;
			if (!match_index_to_operand(linitial(op->args), col, ix))
			{
				if (!match_index_to_operand(rhs, col, ix))
					continue;
				rhs = linitial(op->args);
				opno = get_commutator(opno);
			}
			if (OidIsValid(opno) && get_op_opfamily_strategy(opno, ix->sortopfamily[col]) == BTEqualStrategyNumber &&
				!contain_var_clause(rhs) && !agg_node_has_outer_ref(rhs, 0) && agg_node_alone(rhs))
				return ri;
		}
	}
	return NULL;
}

void
sift_agg_keys_order(Query *q, List *cols, List *keys, List *probes, const Path *scan)
{
	const IndexPath *path = (const IndexPath *) scan;
	const IndexOptInfo *ix;

	if (!IsA(path, IndexPath) || (ix = path->indexinfo)->sortopfamily == NULL)
		return;
	for (int c = 0; c < ix->nkeycolumns; c++)
	{
		const Var  *probe = NULL;
		ListCell   *kl, *pl;
		SortGroupClause *sgc = NULL;

		if (fixed_index_key_qual(path, c) != NULL)
			continue;
		forboth(kl, keys, pl, probes)
		{
			const Node *k = lfirst(kl);

			if (IsA(k, Var) && ((const Var *) k)->varattno == ix->indexkeys[c])
			{
				probe = lfirst_node(Var, pl);
				break;
			}
		}
		if (probe == NULL || probe->varcollid != ix->indexcollations[c] || ix->reverse_sort[c] || ix->nulls_first[c])
			break;
		foreach_node(Var, v, cols)
			if (same_col(v, probe))
			{
				sgc = list_nth_node(SortGroupClause, q->distinctClause, foreach_current_index(v));
				break;
			}
		if (sgc == NULL || sgc->sortop >= FirstNormalObjectId ||
			sgc->sortop != get_opfamily_member(ix->sortopfamily[c], probe->vartype, probe->vartype, BTLessStrategyNumber))
			break;
		q->sortClause = list_append_unique_ptr(q->sortClause, sgc);
	}
	if (q->sortClause != NIL)
	{
		q->groupClause = q->distinctClause;
		q->distinctClause = NIL;
	}
}

static bool filter_rte_ok(PlannerInfo *root, const RangeTblEntry *rte);

static bool
filter_rel_ok(PlannerInfo *root, const RelOptInfo *rel)
{
	if (rel == NULL || rel->reloptkind != RELOPT_BASEREL || rel->lateral_relids != NULL)
		return false;
	return filter_rte_ok(root, planner_rt_fetch(rel->relid, root)) &&
		!agg_rinfos_may_raise(rel->baserestrictinfo) &&
		!contain_volatile_functions((Node *) rel->baserestrictinfo);
}

static bool
clause_connects_rel(const RestrictInfo *ri, Index relid, Relids reached, Relids with_rel, const Index *map)
{
	bool		ok = !ri->pseudoconstant &&
					 bms_is_member(relid, ri->required_relids) &&
					 bms_overlap(ri->required_relids, reached) &&
					 bms_is_subset(ri->required_relids, with_rel) &&
					 !agg_node_may_raise((Node *) ri->clause) &&
					 !contain_volatile_functions((Node *) ri->clause);

	if (ok)
		(void) sift_agg_remap_columns((Node *) ri->clause, map, &ok);
	return ok;
}

static bool
rel_connects_to_reached(PlannerInfo *root, RelOptInfo *cand, Relids reached, Index *map)
{
	Relids		with_rel = bms_add_member(bms_copy(reached), cand->relid);
	List	   *eqs;
	bool		connected = false;

	map[cand->relid] = 1;
	eqs = generate_join_implied_equalities(root, with_rel, reached, cand, NULL);
	foreach_node(RestrictInfo, ri, eqs)
		connected |= clause_connects_rel(ri, cand->relid, reached, with_rel, map);
	if (!connected)
		foreach_node(RestrictInfo, ri, cand->joininfo)
			connected |= clause_connects_rel(ri, cand->relid, reached, with_rel, map);
	map[cand->relid] = 0;
	bms_free(with_rel);
	return connected;
}

List *
sift_agg_key_filter_rels(PlannerInfo *root, const SiftAggJoinShape *sh, int at, List *rels)
{
	Relids		reached = NULL;
	Index	   *map = palloc0(root->simple_rel_array_size * sizeof(Index));

	foreach_node(RelOptInfo, rel, rels)
		if (rel->relid > 0 && rel->relid < (Index) root->simple_rel_array_size && root->simple_rel_array[rel->relid] != NULL)
		{
			reached = bms_add_members(reached, rel->relids);
			map[rel->relid] = 1;
		}
	for (int d = 0; d < at; d++)
	{
		const SiftAggJoinDim *dim = &sh->dim[d];
		bool		unsafe_sj = false;
		bool		dim_ok = true;
		bool		has_filter;
		Relids		d_base;
		Relids		d_reached;
		List	   *cands = NIL;
		int			r = -1;
		bool		progress = true;

		if (dim->lateral || dim->rel == NULL ||
			(dim->mode != SAGG_J_INNER_EQUI && dim->mode != SAGG_J_SEMI_EQUI))
			continue;
		foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		{
			if (sj->jointype != JOIN_SEMI &&
				(bms_overlap(sj->min_righthand, dim->rels) ||
				 (sj->jointype == JOIN_FULL && bms_overlap(sj->min_lefthand, dim->rels)) ||
				 (sj->ojrelid != 0 && bms_is_member(sj->ojrelid, dim->rels))))
			{
				unsafe_sj = true;
				break;
			}
		}
		if (unsafe_sj)
			continue;
		d_base = bms_difference(dim->rels, root->outer_join_rels);
		has_filter = dim->mode == SAGG_J_SEMI_EQUI || bms_num_members(d_base) > 1;
		while ((r = bms_next_member(d_base, r)) >= 0)
		{
			RelOptInfo *rel = r < root->simple_rel_array_size ? root->simple_rel_array[r] : NULL;

			if (rel == NULL || !filter_rel_ok(root, rel))
			{
				dim_ok = false;
				break;
			}
			if (rel->baserestrictinfo != NIL)
				has_filter = true;
			cands = lappend(cands, rel);
		}
		if (!dim_ok || !has_filter || cands == NIL)
		{
			bms_free(d_base);
			list_free(cands);
			continue;
		}
		d_reached = bms_copy(reached);
		while (progress)
		{
			progress = false;
			foreach_node(RelOptInfo, cand, cands)
			{
				if (bms_is_member(cand->relid, d_reached))
					continue;
				if (rel_connects_to_reached(root, cand, d_reached, map))
				{
					d_reached = bms_add_member(d_reached, cand->relid);
					map[cand->relid] = 1;
					progress = true;
				}
			}
		}
		if (bms_is_subset(d_base, d_reached))
		{
			bms_free(reached);
			reached = d_reached;
			foreach_node(RelOptInfo, cand, cands)
				rels = list_append_unique_ptr(rels, cand);
		}
		else
		{
			foreach_node(RelOptInfo, cand, cands)
				if (!bms_is_member(cand->relid, reached))
					map[cand->relid] = 0;
			bms_free(d_reached);
		}
		bms_free(d_base);
		list_free(cands);
	}
	bms_free(reached);
	pfree(map);
	return rels;
}

/*
 * the keys the sub-select is run for: the rows of the first relation (the fact table) its own conditions keep (not those of the joins above it), crossed with the rows of any lateral /
 * set-returning relations, at most the distinct values of the columns cols
 */
double
sift_agg_keys_rows(PlannerInfo *root, List *rels, List *cols)
{
	const RelOptInfo *fact = linitial_node(RelOptInfo, rels);
	double		keys = 1;
	double		rows = clamp_row_est(fact->tuples * clauselist_selectivity(root, fact->baserestrictinfo, 0, JOIN_INNER, NULL));

	foreach_node(RelOptInfo, rel, rels)
	{
		if (rel == fact)
			continue;
		if (rel->lateral_relids != NULL || rel->rtekind == RTE_FUNCTION)
			rows *= Max(rel->rows, 1.0);
		else if (rel->rtekind == RTE_RELATION && rel->tuples > 0)
			rows *= Min(Max(rel->rows, 1.0) / rel->tuples, 1.0);
	}
	foreach_node(Var, c, cols)
	{
		Var		   *v = copyObject(c);
		VariableStatData vd;
		bool		isdefault;

		if (v->varno >= (Index) root->simple_rel_array_size || root->simple_rel_array[v->varno] == NULL)
		{
			keys *= DEFAULT_NUM_DISTINCT;
			continue;
		}
		v->varlevelsup = 0;
		examine_variable(root, (Node *) v, 0, &vd);
		keys *= get_variable_numdistinct(&vd, &isdefault);
		ReleaseVariableStats(vd);
	}
	return Min(rows, keys);
}

static bool
filter_rte_ok(PlannerInfo *root, const RangeTblEntry *rte)
{
	if (rte->tablesample != NULL || rte->securityQuals != NIL || agg_rte_has_rls(root, rte))
		return false;
	switch (rte->rtekind)
	{
		case RTE_RELATION:
			return true;
		case RTE_CTE:
			{
				const PlannerInfo *owner = root;
				const CommonTableExpr *cte = NULL;

				if (rte->self_reference)
					return false;
				for (Index up = 0; up < rte->ctelevelsup && owner != NULL; up++)
					owner = owner->parent_root;
				if (owner == NULL || owner->parse == NULL)
					return false;
				foreach_node(CommonTableExpr, c, owner->parse->cteList)
					if (strcmp(c->ctename, rte->ctename) == 0)
						cte = c;
				return cte != NULL && !cte->cterecursive && IsA(cte->ctequery, Query) &&
					!contain_volatile_functions(cte->ctequery) && !agg_node_may_raise(cte->ctequery);
			}
		case RTE_SUBQUERY:
			return rte->subquery != NULL && !rte->security_barrier && !rte->lateral &&
				!rte->subquery->hasModifyingCTE && rte->subquery->rowMarks == NIL &&
				!contain_volatile_functions((Node *) rte->subquery) &&
				!contain_vars_of_level((Node *) rte->subquery, 1) && !agg_node_may_raise((Node *) rte->subquery);
		case RTE_VALUES:
			return !contain_volatile_functions((Node *) rte->values_lists) &&
				!agg_node_may_raise((Node *) rte->values_lists) &&
				!contain_vars_of_level((Node *) rte->values_lists, 1) &&
				!contain_subplans((Node *) rte->values_lists) &&
				!agg_node_has_param((Node *) rte->values_lists);
		default:
			return false;
	}
}

static void
add_joininfo_key(RelOptInfo *rel, Relids have, const RestrictInfo *ri, SiftAggKey *keys, int *nkeys)
{
	bool		ns = false;
	const OpExpr *op = sift_agg_join_key_op(ri, &ns);
	Node	   *a,
			   *b,
			   *k = NULL;

	if (op == NULL || ns || *nkeys >= SIFT_STAR_MAX_KEYS)
		return;
	a = linitial(op->args);
	b = lsecond(op->args);
	if (bms_is_subset(pull_varnos(NULL, a), rel->relids) && bms_is_subset(pull_varnos(NULL, b), have))
		k = a;
	else if (bms_is_subset(pull_varnos(NULL, b), rel->relids) && bms_is_subset(pull_varnos(NULL, a), have))
		k = b;
	if (k != NULL)
		keys[(*nkeys)++] = (SiftAggKey) {.expr = k,.opno = op->opno,.collid = op->inputcollid};
}

static void
add_ec_keys(PlannerInfo *root, RelOptInfo *rel, Relids have, SiftAggKey *keys, int *nkeys)
{
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		const Node *probe = NULL,
				   *kexpr = NULL;
		Oid			eq = InvalidOid;

		if (ec->ec_has_const || ec->ec_has_volatile || ec->ec_broken || !sift_agg_ec_equates(ec) || !sift_agg_std_ec_ops(ec))
			continue;
		foreach_node(EquivalenceMember, em, ec->ec_members)
		{
			Relids		vr = em->em_is_child ? NULL : pull_varnos(root, (Node *) em->em_expr);

			if (em->em_is_child || bms_is_empty(vr) || agg_node_may_raise((Node *) em->em_expr) ||
				contain_volatile_functions((Node *) em->em_expr))
				continue;
			if (bms_is_subset(vr, rel->relids) && kexpr == NULL)
				kexpr = (const Node *) em->em_expr;
			else if (bms_is_subset(vr, have) && probe == NULL)
				probe = (const Node *) em->em_expr;
		}
		if (probe == NULL || kexpr == NULL || *nkeys >= SIFT_STAR_MAX_KEYS)
			continue;
		foreach_oid(opf, ec->ec_opfamilies)
			if (opf < FirstNormalObjectId && OidIsValid(eq = get_opfamily_member(opf, exprType(probe), exprType(kexpr), BTEqualStrategyNumber)))
				break;
		if (OidIsValid(eq) && eq < FirstNormalObjectId)
			keys[(*nkeys)++] = (SiftAggKey) {.expr = kexpr,.opno = eq,.collid = ec->ec_collation};
	}
}

static bool
filter_dim_ok(PlannerInfo *root, const SiftAggJoinDim *d, Relids have)
{
	RelOptInfo *rel;
	const RangeTblEntry *rte;
	Relids		both;
	SiftAggKey	keys[SIFT_STAR_MAX_KEYS];
	int			nkeys = 0,
				h = -1;

	if (bms_membership(d->rels) != BMS_SINGLETON)
		return false;
	{
		const int	r = bms_singleton_member(d->rels);

		rel = r > 0 && r < root->simple_rel_array_size ? root->simple_rel_array[r] : NULL;
	}
	if (rel == NULL || rel->reloptkind != RELOPT_BASEREL || rel->lateral_relids != NULL)
		return false;
	rte = planner_rt_fetch(rel->relid, root);
	if (!filter_rte_ok(root, rte))
		return false;
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		if (agg_node_may_raise((Node *) ri->clause) || contain_volatile_functions((Node *) ri->clause))
			return false;
	both = bms_union(have, rel->relids);
	while ((h = bms_next_member(both, h)) >= 0)
	{
		const RelOptInfo *hr = h < root->simple_rel_array_size ? root->simple_rel_array[h] : NULL;

		if (hr == NULL)
			continue;
		foreach_node(RestrictInfo, ri, hr->joininfo)
		{
			if (!bms_overlap(ri->required_relids, rel->relids))
				continue;
			if (!bms_is_subset(ri->required_relids, both) || agg_node_may_raise((Node *) ri->clause) ||
				contain_volatile_functions((Node *) ri->clause))
				return false;
			add_joininfo_key(rel, have, ri, keys, &nkeys);
		}
	}
	add_ec_keys(root, rel, have, keys, &nkeys);
	if (nkeys == 0)
		return false;
	return d->mode == SAGG_J_SEMI_EQUI || (rte->rtekind == RTE_RELATION && sift_agg_rel_unique_on(rel, nkeys, keys));
}

List *
sift_agg_keys_filter_dims(PlannerInfo *root, const SiftAggJoinShape *sh, int at, List *rels)
{
	Relids		have = NULL;
	bool		added = true;

	for (int j = 0; j < sh->nd; j++)
		if (sift_star_preserves_dim(sh->dim[j].mode))
			return rels;
	foreach_node(RelOptInfo, rel, rels)
		have = bms_add_members(have, rel->relids);
	while (added)
	{
		added = false;
		for (int i = 0; i < sh->nd; i++)
		{
			const SiftAggJoinDim *d = &sh->dim[i];
			const int	r = bms_membership(d->rels) == BMS_SINGLETON ? bms_singleton_member(d->rels) : 0;
			RelOptInfo *rel = r > 0 && r < root->simple_rel_array_size ? root->simple_rel_array[r] : NULL;

			if (i == at || d->lateral || rel == NULL || list_member_ptr(rels, rel) ||
				(d->mode != SAGG_J_SEMI_EQUI && !(i < at && d->mode == SAGG_J_INNER_EQUI)) ||
				!filter_dim_ok(root, d, have))
				continue;
			rels = lappend(rels, rel);
			have = bms_add_members(have, rel->relids);
			added = true;
		}
	}
	return rels;
}

static RelOptInfo *
elem_key_rel(const SiftAggJoinShape *sh, Index relid)
{
	if (sh->elem != NULL && sh->elem->relid == relid)
		return sh->elem;
	foreach_ptr(SiftAggExistsTestDim, td, sh->test_dims)
		if (td->elem_rel != NULL && td->elem_rel->relid == relid)
			return td->elem_rel;
	return NULL;
}

/* the relation of the probes of the column: the fact table, the element of its rows (a function of them) or an earlier non-lateral dimension; NULL for any other */
static RelOptInfo *
key_rel(PlannerInfo *root, const SiftAggJoinShape *sh, int at, const Var *col)
{
	const int	role = sift_agg_join_role(sh, col);
	const RangeTblEntry *rte = planner_rt_fetch(col->varno, root);
	RelOptInfo *rel;

	if (role == ROLE_ELEM)
	{
		rel = elem_key_rel(sh, col->varno);
		return rel != NULL && rte->rtekind == RTE_FUNCTION ? rel : NULL;
	}
	if (col->varno >= (Index) root->simple_rel_array_size || root->simple_rel_array[col->varno] == NULL)
		return NULL;
	rel = find_base_rel(root, col->varno);
	if (role == ROLE_FACT)
		return rel;
	return role >= 0 && role < at && !sh->dim[role].lateral && rel->lateral_relids == NULL &&
		(rte->rtekind == RTE_RELATION || rte->rtekind == RTE_SUBQUERY ||
		 rte->rtekind == RTE_CTE || rte->rtekind == RTE_VALUES) ? rel : NULL;
}

List *
sift_agg_key_rels(PlannerInfo *root, const SiftAggJoinShape *sh, int at, List *cols)
{
	List	   *rels = list_make1(sh->fact);

	foreach_node(Var, c, cols)
	{
		RelOptInfo *rel = key_rel(root, sh, at, c);

		if (rel == NULL)
			return NIL;
		rels = list_append_unique_ptr(rels, rel);
	}
	rels = sift_agg_keys_filter_dims(root, sh, at, rels);
	rels = sift_agg_key_filter_rels(root, sh, at, rels);
	for (int d = 0; d < at; d++)
	{
		const SiftAggJoinDim *jd = &sh->dim[d];
		int			r = -1;

		if (!jd->lateral && (jd->mode == SAGG_J_INNER_EQUI || jd->mode == SAGG_J_SEMI_EQUI || jd->mode == SAGG_J_RANGE_SMALL || jd->mode == SAGG_J_RANGE_SEMI))
			while ((r = bms_next_member(jd->rels, r)) >= 0)
				sift_agg_keys_add_scope_rel(root, r, &rels);
	}
	return rels;
}

List *
sift_agg_key_ties(PlannerInfo *root, List *rels)
{
	Relids		all = NULL;
	List	   *ties = NIL;

	foreach_node(RelOptInfo, rel, rels)
		if (rel->relid < (Index) root->simple_rel_array_size && root->simple_rel_array[rel->relid] != NULL)
			all = bms_add_members(all, rel->relids);
	foreach_node(RelOptInfo, rel, rels)
	{
		List	   *joins;

		if (rel->relid >= (Index) root->simple_rel_array_size || root->simple_rel_array[rel->relid] == NULL)
			continue;
		joins = list_concat(generate_join_implied_equalities(root, all, bms_difference(all, rel->relids), rel, NULL), rel->joininfo);
		foreach_node(RestrictInfo, ri, joins)
			if (bms_is_subset(ri->required_relids, all) && !agg_node_may_raise((Node *) ri->clause) && !contain_volatile_functions((Node *) ri->clause))
				ties = list_append_unique_ptr(ties, ri->clause);
	}
	return ties;
}

const Node *
sift_agg_gated_probe(const Node *probe, List *gates)
{
	CaseExpr   *c = makeNode(CaseExpr);
	CaseWhen   *w = makeNode(CaseWhen);

	w->expr = make_ands_explicit(gates);
	w->result = (Expr *) copyObject(probe);
	w->location = -1;
	c->casetype = exprType(probe);
	c->casecollid = exprCollation(probe);
	c->args = list_make1(w);
	c->defresult = (Expr *) makeNullConst(c->casetype, exprTypmod(probe), c->casecollid);
	c->location = -1;
	return (const Node *) c;
}
