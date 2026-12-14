/*
 * agg/exists_plan.c - an EXISTS over the elements of an array as elements, dimensions and conditions of the join of the fact table (agg/exists_plan.h).
 */
#include "postgres.h"

#include "catalog/pg_inherits.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/fmgroids.h"

#include "agg/agg.h"
#include "agg/expr/pg.h"
#include "agg/join/pairs.h"
#include "agg/plan/join.h"
#include "agg/plan/qual.h"
#include "agg/exists_plan.h"
#include "agg/jsonb_check.h"
#include "agg/lateral_keys.h"
#include "agg/lateral_plan.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/unique_key.h"
#include "agg/unnest/exists_lookup.h"
#include "agg/unnest/jsonb.h"

typedef struct Exists
{
	PlannerInfo *root;
	PlannerInfo *sub;
	const SubPlan *sp;
	Index	   *map;			/* the relation of the statement each relation of the sub-select becomes (0: none) */
	bool		ok;
} Exists;

const SubPlan *
sift_agg_exists_subplan(const Expr *clause)
{
	const SubPlan *sp = (const SubPlan *) clause;

	return IsA(clause, SubPlan) && sp->subLinkType == EXISTS_SUBLINK ? sp : NULL;
}

bool
sift_agg_exists_join_clause(PlannerInfo *root, const SiftAggJoinShape *sh, const RestrictInfo *ri)
{
	const SiftAggJoinDim *d = &sh->dim[1];

	return sift_agg_exists_subplan(sift_agg_guarded_qual(root, sh->fact, ri)) != NULL &&
		ri->is_pushed_down && !ri->is_clone &&
		(bms_is_empty(ri->outer_relids) || (sh->nd == 2 && d->closing && d->mode == SAGG_J_RIGHT_EQUI &&
		 bms_equal(ri->outer_relids, d->rels) && bms_is_subset(ri->required_relids, d->under)));
}

/* a sub-select of relations and conditions only: no grouping, limit, set operation or sub-select, no volatile call, and no equality of two of its columns that a class of equal columns leaves unsaid */
static bool
plain_sub(const PlannerInfo *sub)
{
	const Query *q = sub->parse;

	if (q->hasAggs || q->hasWindowFuncs || q->hasTargetSRFs || q->hasSubLinks || q->hasForUpdate || q->groupClause != NIL || q->havingQual != NULL || q->limitCount != NULL ||
		q->limitOffset != NULL || q->setOperations != NULL || q->cteList != NIL || q->rowMarks != NIL || q->distinctClause != NIL || sub->placeholder_list != NIL)
		return false;
	foreach_node(EquivalenceClass, ec, sub->eq_classes)
		if (!ec->ec_has_const && list_length(ec->ec_members) > 1)
			return false;
	return !contain_volatile_functions((Node *) q);
}

/* the function scan of the sub-select over an array of the fact table, which the sub-plan passes it in its arguments */
static bool
elem_function(const Exists *x, const RelOptInfo *elem, const RelOptInfo *fact, SiftAggElemRte *out)
{
	return elem->lateral_relids == NULL && sift_agg_unnest_exists_rte(planner_rt_fetch(elem->relid, x->sub), x->sp, out) && sift_agg_unnest_array_ok(x->root, fact, out->array);
}

/* the relations of the sub-select: its one function scan, and the lateral sub-selects each a lookup of one row (lateral, in the order of their numbers) */
static bool
sub_rels(const PlannerInfo *sub, RelOptInfo **elem, List **lateral)
{
	for (int r = 1; r < sub->simple_rel_array_size; r++)
	{
		RelOptInfo *rel = sub->simple_rel_array[r];

		if (rel == NULL || rel->reloptkind != RELOPT_BASEREL)
			continue;
		if (rel->rtekind == RTE_FUNCTION && *elem == NULL)
			*elem = rel;
		else if ((rel->rtekind == RTE_SUBQUERY && rel->lateral_relids != NULL) ||
				 (rel->rtekind == RTE_RELATION && rel->lateral_relids == NULL))
			*lateral = lappend(*lateral, rel);
		else
			return false;
	}
	return *elem != NULL;
}

/* the left joins of the sub-select are those of its lateral sub-selects */
static bool
left_joins(const PlannerInfo *sub, bool *left)
{
	foreach_node(SpecialJoinInfo, sj, sub->join_info_list)
	{
		if (sj->jointype != JOIN_LEFT || bms_membership(sj->min_righthand) != BMS_SINGLETON || !bms_is_empty(sj->commute_above_l) || !bms_is_empty(sj->commute_above_r) ||
			!bms_is_empty(sj->commute_below_l) || !bms_is_empty(sj->commute_below_r))
			return false;
		left[bms_singleton_member(sj->min_righthand)] = true;
	}
	return true;
}

/* a new relation of the range table of the statement */
static Index
add_rte(PlannerInfo *root, RangeTblEntry *rte)
{
	expand_planner_arrays(root, 1);
	root->parse->rtable = lappend(root->parse->rtable, rte);
	root->simple_rte_array[list_length(root->parse->rtable)] = rte;
	return list_length(root->parse->rtable);
}

static RangeTblEntry *
dimension_rte(const RangeTblEntry *rte)
{
	RangeTblEntry *copy = makeNode(RangeTblEntry);

	*copy = *rte;
	copy->eref = copyObject(rte->eref);
	if (rte->rtekind == RTE_RELATION)
	{
		copy->rtekind = RTE_SUBQUERY;
		copy->relid = InvalidOid;
	}
	copy->perminfoindex = 0;
	copy->subquery = NULL;
	copy->lateral = false;
	return copy;
}

static Node *to_root(Node *n, Exists *x);

/* the relation the element of the sub-select is in the statement: the function scan of the sub-select, with its size and its plan, which price the call of the function for a row */
static RelOptInfo *
element_rel(Exists *x, const RangeTblEntry *sub_rte, const RelOptInfo *sub_rel)
{
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	RelOptInfo *rel = makeNode(RelOptInfo);

	if (sub_rte->rtekind == RTE_FUNCTION)
	{
		Exists		fx = *x;
		List	   *fns = (List *) to_root((Node *) sub_rte->functions, &fx);

		if (fx.ok)
		{
			*rte = *sub_rte;
			rte->eref = copyObject(sub_rte->eref);
			rte->lateral = true;
			rte->securityQuals = NIL;
			rte->functions = fns;
			rel->rtekind = RTE_FUNCTION;
			rel->lateral_relids = pull_varnos(x->root, (Node *) fns);
		}
	}
	if (rel->rtekind != RTE_FUNCTION)
	{
		rte->rtekind = RTE_RESULT;
		rte->eref = makeAlias(sub_rte->eref->aliasname, NIL);
		rte->inFromCl = true;
		rel->rtekind = RTE_RESULT;
	}
	rel->reloptkind = RELOPT_BASEREL;
	rel->relid = add_rte(x->root, rte);
	rel->relids = bms_make_singleton(rel->relid);
	rel->reltarget = create_empty_pathtarget();
	rel->rows = sub_rel->rows;
	rel->tuples = sub_rel->tuples;
	rel->cheapest_total_path = sub_rel->cheapest_total_path;
	return rel;
}

/* an expression of the sub-select in the terms of the statement: its columns are the relations they became, the arguments its sub-plan passes are the expressions they stand for */
static Node *
to_root(Node *n, Exists *x)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		x->ok &= v->varlevelsup == 0 && v->varno < (Index) x->sub->simple_rel_array_size && x->map[v->varno] != 0;
		if (x->ok)
		{
			v->varno = v->varnosyn = x->map[v->varno];
			v->varnullingrels = NULL;
		}
		return (Node *) v;
	}
	if (IsA(n, Param))
	{
		const Param *pr = (const Param *) n;
		int			k = 0;

		foreach_int(id, x->sp->parParam)
		{
			if (pr->paramkind == PARAM_EXEC && pr->paramid == id)
				return copyObject(list_nth(x->sp->args, k));
			k++;
		}
		x->ok = false;
		return n;
	}
	if (IsA(n, SubPlan) || IsA(n, AlternativeSubPlan) || IsA(n, PlaceHolderVar))
	{
		x->ok = false;
		return n;
	}
	return expression_tree_mutator(n, to_root, x);
}

/* a clause of the sub-select in the terms of the statement; NULL for one that may raise, which the scan would run on the elements past the first that passes, where EXISTS stops */
static RestrictInfo *
in_root(Exists *x, const RestrictInfo *ri)
{
	Node	   *clause = to_root((Node *) ri->clause, x);
	RestrictInfo *c;

	if (!x->ok || ri->has_clone || ri->is_clone || agg_node_may_raise(clause))
		return NULL;
	c = make_simple_restrictinfo(x->root, (Expr *) clause);
	c->is_pushed_down = ri->is_pushed_down;
	c->pseudoconstant = ri->pseudoconstant;
	return c;
}

/* the tests of the element alone are the quals of the elements; the others, with the conditions of the join of the sub-select, run on the pairs (or into elem_quals_out/resid_out for test dims) */
static bool
quals_of(Exists *x, RelOptInfo *elem_out, List **resid_out, const RelOptInfo *elem, List *lateral, const bool *left)
{
	List	   *seen = NIL;
	List	   *rels = lcons((void *) elem, list_copy(lateral));
	Bitmapset  *plain_relids = NULL;
	ListCell   *lc;

	foreach(lc, lateral)
	{
		const RelOptInfo *rel = lfirst(lc);

		if (rel->rtekind == RTE_RELATION && left[rel->relid])
			plain_relids = bms_add_member(plain_relids, rel->relid);
	}
	foreach_node(RestrictInfo, ri, elem->baserestrictinfo)
	{
		RestrictInfo *c = in_root(x, ri);

		if (c == NULL)
			return false;
		if (bms_is_subset(pull_varnos(x->root, (Node *) c->clause), elem_out->relids))
			elem_out->baserestrictinfo = lappend(elem_out->baserestrictinfo, c);
		else
			*resid_out = lappend(*resid_out, c);
	}
	foreach(lc, rels)
	{
		const RelOptInfo *rel = lfirst(lc);
		ListCell   *jlc;

		foreach(jlc, rel->joininfo)
		{
			const RestrictInfo *ri = lfirst_node(RestrictInfo, jlc);
			RestrictInfo *c;

			if (list_member_ptr(seen, ri))
				continue;
			seen = lappend(seen, unconstify(RestrictInfo *, ri));
			if (!ri->is_pushed_down)
			{
				if (bms_overlap(plain_relids, ri->required_relids))
					continue;
				return false;
			}
			if ((c = in_root(x, ri)) == NULL)
				return false;
			*resid_out = lappend(*resid_out, c);
		}
	}
	bms_free(plain_relids);
	return true;
}

static bool
collect_rel_on_clauses(Exists *x, const RelOptInfo *rel, List **out, List **base_out)
{
	ListCell   *lc;

	*out = NIL;
	*base_out = NIL;
	foreach(lc, rel->joininfo)
	{
		const RestrictInfo *ri = lfirst_node(RestrictInfo, lc);
		RestrictInfo *c;

		if (ri->is_pushed_down)
			continue;
		if ((c = in_root(x, ri)) == NULL)
			return false;
		*out = lappend(*out, c);
	}
	foreach(lc, rel->baserestrictinfo)
	{
		RestrictInfo *ri = lfirst_node(RestrictInfo, lc);
		RestrictInfo *c;

		if (sift_agg_exists_has_subplan_param((const Node *) ri->clause, x->sp))
		{
			if ((c = in_root(x, ri)) == NULL)
				return false;
			*out = lappend(*out, c);
		}
		else
			*base_out = lappend(*base_out, ri);
	}
	return true;
}

static bool
add_dims(Exists *x, SiftAggJoinShape *sh, List *lateral, const bool *left, int outer_resid_len)
{
	const int	ndims = sh->nd + list_length(lateral);
	ListCell   *lc;

	foreach(lc, lateral)
	{
		RelOptInfo *rel = lfirst(lc);
		const Index relid = x->map[rel->relid];

		if (!sift_agg_join_add_dim(sh, bms_make_singleton(relid), left[rel->relid] ? SAGG_J_LEFT_EQUI : SAGG_J_INNER_EQUI) ||
			agg_rinfos_may_raise(rel->baserestrictinfo))
			return false;
		if (rel->rtekind == RTE_RELATION)
		{
			List	   *on_clauses = NIL, *base_clauses = NIL;

			if (!collect_rel_on_clauses(x, rel, &on_clauses, &base_clauses) ||
				!sift_agg_exists_plain_rel_dim(x->root, x->sub, rel, relid, on_clauses, base_clauses, sh, sh->nd - 1, left[rel->relid], ndims))
				return false;
			continue;
		}
		if ((rel->subroot != NULL && agg_planned_query_may_raise(rel->subroot)) ||
			!sift_agg_lateral_join_exists_dim(x->root, x->sub, x->map, rel, relid, sh, sh->nd - 1, x->sp, outer_resid_len, ndims) ||
			(!sh->dim[sh->nd - 1].probed && sh->dim[sh->nd - 1].rel->subroot != NULL && agg_planned_query_may_raise(sh->dim[sh->nd - 1].rel->subroot)) ||
			!sift_agg_dim_rel_ok(x->root, sh->dim[sh->nd - 1].rel, ndims))
			return false;
	}
	return true;
}

static bool
extend_shape(PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri)
{
	const SubPlan *sp = sift_agg_exists_subplan(sift_agg_guarded_qual(root, sh->fact, ri));
	Exists		x = {.root = root,.sp = sp,.ok = true};
	RelOptInfo *elem = NULL;
	List	   *lateral = NIL;
	bool	   *left;
	int			outer_resid_len;

	if (!sift_agg_exists_join_clause(root, sh, ri) || sp == NULL ||
		sh->elem != NULL || sp->useHashTable || sp->testexpr != NULL || list_length(sp->args) != list_length(sp->parParam) || sp->plan_id < 1)
		return false;
	x.sub = list_nth(root->glob->subroots, sp->plan_id - 1);
	left = palloc0(x.sub->simple_rel_array_size * sizeof(bool));
	x.map = palloc0(x.sub->simple_rel_array_size * sizeof(Index));
	if (!plain_sub(x.sub) || !sub_rels(x.sub, &elem, &lateral) || (sh->nd == 0 && lateral == NIL) || !elem_function(&x, elem, sh->fact, &sh->rte) || !left_joins(x.sub, left) || left[elem->relid])
		return false;
	x.map[elem->relid] = (sh->elem = element_rel(&x, planner_rt_fetch(elem->relid, x.sub), elem))->relid;
	foreach_ptr(RelOptInfo, rel, lateral)
		x.map[rel->relid] = add_rte(root, dimension_rte(planner_rt_fetch(rel->relid, x.sub)));
	sh->semi = true;
	sh->nmain = sh->nd;
	outer_resid_len = list_length(sh->resid);
	if (quals_of(&x, sh->elem, &sh->resid, elem, lateral, left) && add_dims(&x, sh, lateral, left, outer_resid_len))
		return true;
	if (sift_explain_refusals)
		sift_agg_refuse("single", AGG_REFUSE_WHERE, "EXISTS subquery over JSONB expansion could not be pushed into the aggregate scan", 0, -1);
	return false;
}

bool
sift_agg_exists_join(PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri)
{
	SiftAggJoinShape trial = *sh;

	trial.resid = list_copy(sh->resid);
	if (!extend_shape(root, &trial, ri))
		return false;
	if (!bms_is_empty(ri->outer_relids))
	{
		if (trial.nd != trial.nmain)
			return false;
		trial.sub_qual = ri;
	}
	*sh = trial;
	return true;
}

static bool
extend_test_dim(PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri)
{
	const SubPlan *sp = sift_agg_exists_subplan(sift_agg_guarded_qual(root, sh->fact, ri));
	Exists		x = {.root = root,.sp = sp,.ok = true};
	RelOptInfo *elem = NULL;
	List	   *lateral = NIL;
	bool	   *left;
	SiftAggExistsTestDim *td;

	if (sp == NULL || !ri->is_pushed_down || ri->is_clone || !bms_is_empty(ri->outer_relids) ||
		sh->elem == NULL || sh->semi || sp->useHashTable || sp->testexpr != NULL || list_length(sp->args) != list_length(sp->parParam) || sp->plan_id < 1)
		return false;
	for (int d = 0; d < sh->nd; d++)
		if (sift_star_preserves_dim(sh->dim[d].mode))
			return false;
	x.sub = list_nth(root->glob->subroots, sp->plan_id - 1);
	left = palloc0(x.sub->simple_rel_array_size * sizeof(bool));
	x.map = palloc0(x.sub->simple_rel_array_size * sizeof(Index));
	if (!plain_sub(x.sub) || !sub_rels(x.sub, &elem, &lateral) || list_length(lateral) != 1 || sh->nd + 1 > SIFT_STAR_MAX_DIMS || !left_joins(x.sub, left) || left[elem->relid])
		return false;
	td = palloc0(sizeof(*td));
	if (!elem_function(&x, elem, sh->fact, &td->rte))
		return false;
	td->ri = ri;
	td->sp = sp;
	td->sub = x.sub;
	td->dim = sh->nd;
	x.map[elem->relid] = (td->elem_rel = element_rel(&x, planner_rt_fetch(elem->relid, x.sub), elem))->relid;
	foreach_ptr(RelOptInfo, rel, lateral)
		x.map[rel->relid] = add_rte(root, dimension_rte(planner_rt_fetch(rel->relid, x.sub)));
	if (sh->test_dims == NIL)
		sh->nmain = sh->nd;
	sh->test_dims = lappend(list_copy(sh->test_dims), td);
	if (!quals_of(&x, td->elem_rel, &td->resid, elem, lateral, left) || td->resid == NIL || !add_dims(&x, sh, lateral, left, list_length(sh->resid)) ||
		sh->dim[td->dim].on != NIL || sh->dim[td->dim].ranked)
		return false;
	for (int k = 0; k < sh->dim[td->dim].nkeys; k++)
	{
		const Node *probe = sh->dim[td->dim].probe[k];

		if (sh->dim[td->dim].kexpr[k] != NULL || probe == NULL)
			return false;
		if (IsA(probe, Var))
		{
			const Var  *v = (const Var *) probe;
			const int	role = sift_agg_join_role(sh, v);

			if (v->varlevelsup != 0 || v->varattno <= 0 ||
				(v->varno != sh->fact->relid && v->varno != td->elem_rel->relid && !(role >= 0 && role < sh->nmain)))
				return false;
		}
		else
		{
			List	   *vars;

			if (contain_agg_clause(unconstify(Node *, probe)) ||
				contain_window_function(unconstify(Node *, probe)) ||
				!sift_agg_pgexpr_plan_ok(root, (const Expr *) probe))
				return false;
			vars = pull_var_clause(unconstify(Node *, probe), PVC_RECURSE_PLACEHOLDERS);
			foreach_node(Var, v, vars)
			{
				const int	role = sift_agg_join_role(sh, v);

				if (v->varlevelsup != 0 || v->varattno <= 0 ||
					(v->varno != sh->fact->relid && v->varno != td->elem_rel->relid && !(role >= 0 && role < sh->nmain)))
					return false;
			}
		}
	}
	return true;
}

bool
sift_agg_exists_test_dim(PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri)
{
	SiftAggJoinShape trial = *sh;

	if (!extend_test_dim(root, &trial, ri))
		return false;
	*sh = trial;
	return true;
}

const SiftAggExistsTestDim *
sift_agg_exists_test_dim_of(const List *test_dims, const RestrictInfo *where)
{
	foreach_ptr(SiftAggExistsTestDim, td, test_dims)
		if (td->ri == where)
			return td;
	return NULL;
}

bool
sift_agg_exists_main_unique(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	for (int d = 0; sh->semi && d < sh->nmain; d++)
	{
		const SiftAggJoinDim *jd = &sh->dim[d];
		SiftAggKey	keys[SIFT_STAR_MAX_KEYS];
		const RangeTblEntry *rte;

		if (jd->lateral || sift_star_filters(jd->mode) || sift_star_preserves_dim(jd->mode))
			continue;
		if ((jd->mode != SAGG_J_INNER_EQUI && jd->mode != SAGG_J_LEFT_EQUI) || bms_membership(jd->rels) != BMS_SINGLETON)
			return false;
		rte = planner_rt_fetch(bms_singleton_member(jd->rels), root);
		for (int k = 0; k < jd->nkeys; k++)
			keys[k] = (SiftAggKey) {.expr = jd->kexpr[k] != NULL ? jd->kexpr[k] : (const Node *) jd->key[k],.opno = jd->kopno[k],.collid = jd->kcoll[k],.null_safe = jd->null_safe[k]};
		if (rte->rtekind != RTE_RELATION || !sift_agg_unique_key(rte->relid, bms_singleton_member(jd->rels), jd->nkeys, 0, keys))
			return false;
	}
	return true;
}

typedef struct SplitWalk
{
	PlannerInfo *root;
	const SiftAggJoinShape *sh;
	const SubPlan *sp;
	const CaseExpr *inner;		/* the CASE found, as the sub-select has it */
	bool		ok;
} SplitWalk;

/* the expression of the sub-select in the terms of the statement: each parameter the argument the sub-plan passes for it */
static Node *
outer_of(Node *n, const SubPlan *sp)
{
	if (n != NULL && IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC)
	{
		int			k = 0;

		foreach_int(id, sp->parParam)
		{
			if (id == ((const Param *) n)->paramid)
				return copyObject(list_nth(sp->args, k));
			k++;
		}
	}
	return expression_tree_mutator(n, outer_of, unconstify(SubPlan *, sp));
}

/* a CASE of the sub-select whose results are constants and which reads a joined relation: the one the walk takes, the parameters outside it columns of the fact table */
static bool
split_walk(Node *n, SplitWalk *w)
{
	if (n == NULL)
		return false;
	if (IsA(n, CaseExpr))
	{
		const CaseExpr *cx = (const CaseExpr *) n;
		Node	   *e = outer_of(n, w->sp);
		bool		consts = cx->defresult == NULL || IsA(cx->defresult, Const);

		foreach_node(CaseWhen, cw, cx->args)
			consts &= IsA(cw->result, Const);
		if (consts && !bms_is_subset(pull_varnos(w->root, e), w->sh->fact->relids))
		{
			w->ok &= (w->inner == NULL || equal(w->inner, cx)) && agg_node_quiet(e);
			w->inner = cx;
			return false;
		}
	}
	if (IsA(n, Param))
		w->ok &= bms_is_subset(pull_varnos(w->root, outer_of(n, w->sp)), w->sh->fact->relids);
	return expression_tree_walker(n, split_walk, w);
}

bool
sift_agg_exists_split(PlannerInfo *root, SiftAggJoinShape *sh, const RestrictInfo *ri)
{
	const SubPlan *sp = (const SubPlan *) ri->clause;
	SplitWalk	w = {.root = root,.sh = sh,.sp = sp,.ok = true};
	const PlannerInfo *sub;
	SiftAggExistsSplit *sx;

	if (!ri->is_pushed_down || ri->is_clone || !bms_is_empty(ri->outer_relids) ||
		sh->semi || sp->useHashTable || sp->testexpr != NULL || list_length(sp->args) != list_length(sp->parParam) || sp->plan_id < 1)
		return false;
	for (int d = 0; d < sh->nd; d++)
		if (sift_star_preserves_dim(sh->dim[d].mode))
			return false;
	sub = list_nth(root->glob->subroots, sp->plan_id - 1);
	for (int r = 1; r < sub->simple_rel_array_size; r++)
		if (sub->simple_rel_array[r] != NULL)
			foreach_node(RestrictInfo, q, sub->simple_rel_array[r]->baserestrictinfo)
				(void) split_walk((Node *) q->clause, &w);
	if (!w.ok || w.inner == NULL)
		return false;
	sx = palloc(sizeof(SiftAggExistsSplit));
	*sx = (SiftAggExistsSplit) {.sp = sp,.inner = w.inner,.cx = (const CaseExpr *) outer_of((Node *) w.inner, sp)};
	sh->splits = lappend(sh->splits, sx);
	return true;
}

List *
sift_agg_exists_split_values(const SiftAggExistsSplit *sx)
{
	List	   *out = NIL;

	foreach_node(CaseWhen, w, sx->cx->args)
		out = list_append_unique(out, w->result);
	return list_append_unique(out, unconstify(Const *, sift_agg_exists_split_else(sx)));
}

const Const *
sift_agg_exists_split_else(const SiftAggExistsSplit *sx)
{
	return sx->cx->defresult != NULL ? (const Const *) sx->cx->defresult : makeNullConst(sx->cx->casetype, -1, sx->cx->casecollid);
}

/* a sub-plan as the constant false: the scan tests it as its FILTER reaches it */
static Node *
no_subplans(Node *n, void *cx)
{
	return n != NULL && IsA(n, SubPlan) ? (Node *) makeBoolConst(false, false) : expression_tree_mutator(n, no_subplans, cx);
}

static bool
raises_beside_exists(Node *n, void *cx)
{
	if (n != NULL && (IsA(n, Aggref) || !contain_agg_clause(n)))
		return agg_node_may_raise(no_subplans(n, NULL));
	return n != NULL && expression_tree_walker(n, raises_beside_exists, cx);
}

static bool
case_subplans(Node *n, void *cx)
{
	return n != NULL && (IsA(n, CaseExpr) ? contain_subplans(n) : expression_tree_walker(n, case_subplans, cx));
}

/* the CASE holds a sub-plan out of the condition of its first WHEN */
static bool
case_arms_late(const CaseExpr *c)
{
	bool		late = contain_subplans((Node *) c->arg) || contain_subplans((Node *) c->defresult);

	foreach_node(CaseWhen, w, c->args)
		late |= (foreach_current_index(w) > 0 && contain_subplans((Node *) w->expr)) || contain_subplans((Node *) w->result);
	return late;
}

/* an argument of an aggregate that is a CASE holds a sub-plan out of its first WHEN, or one that is not holds a CASE with one; any sub-plan of the arguments of an aggregate with a FILTER,
 * which PostgreSQL tests before it computes them */
static bool
case_late(Node *n, void *cx)
{
	bool		late = false;

	if (n == NULL || !IsA(n, Aggref))
		return n != NULL && expression_tree_walker(n, case_late, cx);
	if (((Aggref *) n)->aggfilter != NULL)
		return contain_subplans((Node *) ((Aggref *) n)->args);
	foreach_node(TargetEntry, te, ((Aggref *) n)->args)
		late |= IsA(te->expr, CaseExpr) ? case_arms_late((const CaseExpr *) te->expr) : case_subplans((Node *) te->expr, NULL);
	return late;
}

bool
sift_agg_exists_filters_late(const List *filters, Node *exprs)
{
	return contain_subplans((Node *) filters) && (raises_beside_exists(exprs, NULL) || case_late(exprs, NULL));
}

static bool
elem_last_in_keys_plan(PlannerInfo *keys_root, Index fn_rti)
{
	RelOptInfo *final = fetch_upper_rel(keys_root, UPPERREL_FINAL, NULL);
	Path	   *p = final != NULL ? final->cheapest_total_path : NULL;
	const NestPath *np;
	Path	   *in;

	while (p != NULL && sift_agg_join_whole_input(p) != NULL)
		p = sift_agg_join_whole_input(p);
	if (p != NULL && IsA(p, CustomPath))
		return true;
	if (p == NULL || !IsA(p, NestPath))
		return false;
	np = (const NestPath *) p;
	if (np->jpath.jointype != JOIN_INNER || np->jpath.joinrestrictinfo != NIL)
		return false;
	in = np->jpath.innerjoinpath;
	while (in != NULL && (IsA(in, MemoizePath) || sift_agg_join_whole_input(in) != NULL))
		in = IsA(in, MemoizePath) ? ((const MemoizePath *) in)->subpath : sift_agg_join_whole_input(in);
	return in != NULL && in->parent != NULL &&
		bms_equal(in->parent->relids, bms_make_singleton(fn_rti)) &&
		np->jpath.outerjoinpath != NULL && np->jpath.outerjoinpath->parent != NULL &&
		!bms_is_member(fn_rti, np->jpath.outerjoinpath->parent->relids);
}

static bool
clause_in_keys(const RestrictInfo *ri, const Index *map, Relids included)
{
	bool		ok;

	if (!bms_is_subset(ri->required_relids, included) ||
		agg_node_may_raise((Node *) ri->clause) ||
		contain_volatile_functions((Node *) ri->clause))
		return false;
	ok = true;
	(void) sift_agg_remap_columns((Node *) ri->clause, map, &ok);
	return ok;
}

static bool
left_dim_referenced_by_emptying(PlannerInfo *root, const SiftAggJoinShape *sh, Relids left_rels)
{
	for (int d = 0; d < sh->nmain; d++)
	{
		const SiftAggJoinDim *jd = &sh->dim[d];

		if (sift_star_keeps_fact(jd->mode) || sift_star_preserves_dim(jd->mode) || sift_star_anti(jd->mode))
			continue;
		for (int k = 0; k < jd->nkeys; k++)
			if (bms_overlap(pull_varnos(root, unconstify(Node *, jd->probe[k])), left_rels))
				return true;
		foreach_node(RestrictInfo, ri, jd->on)
			if (bms_overlap(ri->clause_relids, left_rels))
				return true;
	}
	return false;
}

static bool
keys_covers_outer_filters(PlannerInfo *root, const SiftAggJoinShape *sh, int at, const List *rels,
						  PlannerInfo *keys_root, Index fn_rti, const SubPlan *this_sp, int outer_resid_len)
{
	const RangeTblEntry *frte = planner_rt_fetch(sh->fact->relid, root);
	const SiftAggExistsTestDim *td = !sh->semi && sh->test_dims != NIL ? (const SiftAggExistsTestDim *) llast(sh->test_dims) : NULL;
	const RangeTblEntry *er1 = !sh->semi && sh->elem != NULL ? planner_rt_fetch(sh->elem->relid, root) : NULL;
	const RangeTblEntry *er2 = td != NULL && td->elem_rel != NULL ? planner_rt_fetch(td->elem_rel->relid, root) : NULL;
	const bool	same_srf = !sh->semi && sh->elem != NULL && !sh->elem_left && td != NULL &&
		sh->rte.fn == td->rte.fn && equal(sh->rte.array, td->rte.array) &&
		er1 != NULL && er2 != NULL && er1->rtekind == RTE_FUNCTION && er2->rtekind == RTE_FUNCTION &&
		er1->funcordinality == er2->funcordinality && equal(er1->functions, er2->functions);
	Index	   *map;
	Relids		included = NULL;
	int			idx = 0;

	if (!elem_last_in_keys_plan(keys_root, fn_rti))
		return false;
	if (frte->rtekind != RTE_RELATION || (frte->inh && has_subclass(frte->relid)) ||
		agg_rte_has_rls(root, frte) || frte->securityQuals != NIL || frte->tablesample != NULL)
		return false;
	if (sh->splits != NIL || list_length(sh->test_dims) > (sh->semi ? 0 : 1))
		return false;
	if (outer_resid_len > 0)
	{
		if (!same_srf)
			return false;
		foreach_node(RestrictInfo, ri, sh->resid)
			if (ri->pseudoconstant || !bms_is_member(sh->elem->relid, ri->clause_relids))
				return false;
	}
	if (!sh->semi && sh->elem != NULL && !same_srf && (sh->elem->baserestrictinfo != NIL || sh->elem->joininfo != NIL))
		return false;
	map = palloc0(Max(root->simple_rel_array_size, list_length(root->parse->rtable) + 1) * sizeof(Index));
	foreach_node(RelOptInfo, rel, rels)
	{
		map[rel->relid] = ++idx;
		if (rel->rtekind != RTE_FUNCTION)
			included = bms_add_member(included, rel->relid);
	}
	foreach_node(RelOptInfo, rel, rels)
	{
		const RangeTblEntry *rte;

		if (rel->rtekind == RTE_FUNCTION)
			continue;
		rte = planner_rt_fetch(rel->relid, root);
		if (rte->tablesample != NULL || rte->securityQuals != NIL ||
			(rte->rtekind == RTE_RELATION && (agg_rte_has_rls(root, rte) || has_subclass(rte->relid))))
			return false;
		foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		{
			bool		ok = true;

			if ((this_sp != NULL && ri->clause == (Expr *) this_sp) || ri->is_clone)
				continue;
			(void) sift_agg_remap_columns((Node *) ri->clause, map, &ok);
			if (!ok)
				return false;
		}
	}
	for (int d = 0; d < Min(at, sh->nmain); d++)
	{
		const SiftAggJoinDim *jd = &sh->dim[d];

		if (sift_star_preserves_dim(jd->mode) || sift_star_anti(jd->mode))
			return false;
		if (sift_star_keeps_fact(jd->mode))
		{
			if (left_dim_referenced_by_emptying(root, sh, jd->rels))
				return false;
			continue;
		}
		if (jd->on != NIL || jd->lateral ||
			!bms_is_subset(bms_difference(jd->rels, root->outer_join_rels), included))
			return false;
	}
	for (int r = 1; r < root->simple_rel_array_size; r++)
	{
		const RelOptInfo *rel = root->simple_rel_array[r];

		if (rel == NULL || rel->reloptkind != RELOPT_BASEREL)
			continue;
		if (!bms_is_member(rel->relid, included) && rel != sh->elem &&
			(td == NULL || rel != td->elem_rel))
		{
			foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
				if (ri->is_pushed_down && (this_sp == NULL || ri->clause != (Expr *) this_sp))
					return false;
		}
		foreach_node(RestrictInfo, ri, rel->joininfo)
		{
			if ((this_sp != NULL && ri->clause == (Expr *) this_sp) || ri->is_clone)
				continue;
			if (same_srf && !ri->pseudoconstant && bms_is_member(sh->elem->relid, ri->clause_relids))
				continue;
			if ((ri->is_pushed_down || bms_overlap(ri->required_relids, root->outer_join_rels) ||
				 (!ri->pseudoconstant && bms_is_subset(ri->required_relids, included))) &&
				((ri->pseudoconstant && !bms_is_member(rel->relid, included)) ||
				 !clause_in_keys(ri, map, included)))
				return false;
		}
	}
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		if (ec->ec_merged != NULL || ec->ec_sources == NIL)
			continue;
		if (ec->ec_has_volatile)
			return false;
		foreach_node(RestrictInfo, ri, ec->ec_sources)
		{
			if ((this_sp != NULL && ri->clause == (Expr *) this_sp) || ri->is_clone)
				continue;
			if ((ri->pseudoconstant && !bms_is_subset(ec->ec_relids, included)) ||
				!clause_in_keys(ri, map, included))
				return false;
		}
		foreach_node(EquivalenceMember, em, ec->ec_members)
		{
			bool		ok = true;

			if (em->em_is_child)
				continue;
			if (!bms_is_subset(em->em_relids, included) ||
				agg_node_may_raise((Node *) em->em_expr) ||
				contain_volatile_functions((Node *) em->em_expr))
				return false;
			(void) sift_agg_remap_columns((Node *) em->em_expr, map, &ok);
			if (!ok)
				return false;
		}
	}
	foreach_node(RelOptInfo, rel, rels)
	{
		Relids		outer;
		List	   *eqs;

		if (rel->rtekind == RTE_FUNCTION ||
			rel->relid >= (Index) root->simple_rel_array_size ||
			root->simple_rel_array[rel->relid] == NULL)
			continue;
		outer = bms_difference(included, rel->relids);
		eqs = generate_join_implied_equalities(root, included, outer, rel, NULL);
		bms_free(outer);
		foreach_node(RestrictInfo, ri, eqs)
			if (!clause_in_keys(ri, map, included))
				return false;
	}
	return true;
}

bool
sift_agg_keyed_dim_may_raise(PlannerInfo *root, SiftAggJoinShape *sh, int at, const List *rels,
							  PlannerInfo *kld_subroot, const SubPlan *this_sp, int outer_resid_len)
{
	RelOptInfo *keys_rel;
	RelOptInfo *probe_rel;
	PlannerInfo *keys_root;
	const RangeTblEntry *fn_rte = NULL;
	Index		fn_rti = 0;
	int			n_fn = 0;
	const RangeTblFunction *rtf;
	const FuncExpr *fe;
	const char *want_type;
	const Expr *arg;
	PlannerInfo keys_copy;
	Query		q_copy;
	RangeTblEntry *fn_copy;
	ListCell   *lc;

	if (kld_subroot == NULL)
		return false;
	if (kld_subroot->simple_rel_array_size < 3 ||
		(keys_rel = kld_subroot->simple_rel_array[1]) == NULL || keys_rel->subroot == NULL ||
		(probe_rel = kld_subroot->simple_rel_array[2]) == NULL || probe_rel->subroot == NULL)
		return agg_planned_query_may_raise(kld_subroot);
	keys_root = keys_rel->subroot;
	foreach_node(RangeTblEntry, rte, keys_root->parse->rtable)
		if (rte->rtekind == RTE_FUNCTION)
		{
			fn_rte = rte;
			fn_rti = foreach_current_index(rte) + 1;
			n_fn++;
		}
	if (n_fn != 1 || list_length(fn_rte->functions) != 1 || fn_rte->securityQuals != NIL)
		return agg_planned_query_may_raise(kld_subroot);
	rtf = linitial_node(RangeTblFunction, fn_rte->functions);
	if (!IsA(rtf->funcexpr, FuncExpr))
		return agg_planned_query_may_raise(kld_subroot);
	fe = (const FuncExpr *) rtf->funcexpr;
	want_type = sift_agg_jsonb_srf_want_type(fe->funcid);
	if ((want_type == NULL && fe->funcid != F_JSONB_TO_RECORDSET) || list_length(fe->args) != 1)
		return agg_planned_query_may_raise(kld_subroot);
	arg = (const Expr *) linitial(fe->args);
	if (agg_planned_expr_may_raise(keys_root, (Node *) arg) ||
		agg_planned_query_may_raise(probe_rel->subroot) ||
		agg_planned_expr_may_raise(kld_subroot, (Node *) kld_subroot->parse->targetList) ||
		contain_volatile_functions((Node *) keys_root->parse))
		return true;
	keys_copy = *keys_root;
	q_copy = *keys_root->parse;
	q_copy.rtable = list_copy(keys_root->parse->rtable);
	fn_copy = copyObject(unconstify(RangeTblEntry *, fn_rte));
	fn_copy->functions = NIL;
	lc = list_nth_cell(q_copy.rtable, fn_rti - 1);
	lfirst(lc) = fn_copy;
	keys_copy.parse = &q_copy;
	if (agg_planned_query_may_raise(&keys_copy))
		return true;
	if (want_type != NULL && sift_agg_jsonb_expr_typeof_checked(root, sh->fact, 1, arg, want_type))
		return false;
	if (keys_covers_outer_filters(root, sh, at, rels, keys_root, fn_rti, this_sp, outer_resid_len))
	{
		sh->outer_covered = true;
		return false;
	}
	return true;
}
