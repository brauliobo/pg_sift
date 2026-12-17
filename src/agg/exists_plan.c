/*
 * agg/exists_plan.c - an EXISTS over the elements of an array as elements, dimensions and conditions of the join of the fact table (agg/exists_plan.h).
 */
#include "postgres.h"

#include "catalog/pg_inherits.h"
#include "catalog/pg_type_d.h"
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
#include "utils/rangetypes.h"
#include "utils/typcache.h"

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

static const SiftAggJoinDim *
closing_right_dim(const SiftAggJoinShape *sh)
{
	const int	ci = sift_agg_join_closing_dim(sh);

	return ci >= 0 && sh->dim[ci].mode == SAGG_J_RIGHT_EQUI ? &sh->dim[ci] : NULL;
}

bool
sift_agg_exists_join_clause(PlannerInfo *root, const SiftAggJoinShape *sh, const RestrictInfo *ri)
{
	const SiftAggJoinDim *d = closing_right_dim(sh);

	return sift_agg_exists_subplan(sift_agg_guarded_qual(root, sh->fact, ri)) != NULL &&
		ri->is_pushed_down && !ri->is_clone &&
		(bms_is_empty(ri->outer_relids) || (d != NULL &&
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
	{
		if (ec->ec_has_const || list_length(ec->ec_members) <= 1)
			continue;
		if (ec->ec_sources == NIL)
			return false;
		foreach_node(RestrictInfo, ri, ec->ec_sources)
		{
			bool		has_plain = false;
			int			r = -1;

			while ((r = bms_next_member(ri->clause_relids, r)) >= 0)
				if (r < sub->simple_rel_array_size && sub->simple_rel_array[r] != NULL &&
					sub->simple_rel_array[r]->rtekind == RTE_RELATION)
					has_plain = true;
			if (!has_plain)
				return false;
		}
	}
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

		if (pr->paramkind == PARAM_EXTERN)
			return (Node *) copyObject(unconstify(Param *, pr));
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

		if (rel->rtekind == RTE_RELATION)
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
			if (bms_overlap(plain_relids, ri->required_relids))
			{
				bool		inner_plain = false;
				int			pr = -1;

				while ((pr = bms_next_member(plain_relids, pr)) >= 0)
					if (bms_is_member(pr, ri->required_relids) && !left[pr])
						inner_plain = true;
				if (inner_plain)
					continue;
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
collect_rel_on_clauses(Exists *x, const RelOptInfo *rel, bool is_left, List **out, List **base_out)
{
	ListCell   *lc;
	List	   *seen = NIL;

	*out = NIL;
	*base_out = NIL;
	foreach(lc, rel->joininfo)
	{
		const RestrictInfo *ri = lfirst_node(RestrictInfo, lc);
		RestrictInfo *c;

		if (is_left && ri->is_pushed_down)
			continue;
		if (list_member_ptr(seen, ri))
			continue;
		seen = lappend(seen, unconstify(RestrictInfo *, ri));
		if ((c = in_root(x, ri)) == NULL)
			return false;
		*out = lappend(*out, c);
	}
	if (!is_left)
		foreach_node(EquivalenceClass, ec, x->sub->eq_classes)
			if (!ec->ec_has_const && list_length(ec->ec_members) > 1)
				foreach_node(RestrictInfo, ri, ec->ec_sources)
				{
					RestrictInfo *c;

					if (!bms_is_member(rel->relid, ri->clause_relids) || list_member_ptr(seen, ri))
						continue;
					seen = lappend(seen, ri);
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
	list_free(seen);
	return true;
}

static bool
add_dims(Exists *x, SiftAggJoinShape *sh, List *lateral, const bool *left, int outer_resid_len, List **resid_out)
{
	const int	ndims = sh->nd + list_length(lateral);
	ListCell   *lc;

	foreach(lc, lateral)
	{
		RelOptInfo *rel = lfirst(lc);
		const Index relid = x->map[rel->relid];

		if (!sift_agg_join_add_dim(sh, bms_make_singleton(relid), left[rel->relid] ? SAGG_J_LEFT_EQUI : SAGG_J_INNER_EQUI))
		{
			sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JOIN, SAGG_RCAT_BUDGET, "EXISTS lookup dimensions exceed max dimensions");
			return false;
		}
		if (agg_rinfos_may_raise(rel->baserestrictinfo))
		{
			sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JSON_ORDER, SAGG_RCAT_EVAL_ORDER, "EXISTS lookup filter may raise");
			return false;
		}
		if (rel->rtekind == RTE_RELATION)
		{
			List	   *on_clauses = NIL, *base_clauses = NIL;

			if (!collect_rel_on_clauses(x, rel, left[rel->relid], &on_clauses, &base_clauses) ||
				!sift_agg_exists_plain_rel_dim(x->root, x->sub, rel, relid, on_clauses, base_clauses, resid_out, sh, sh->nd - 1, left[rel->relid], ndims))
				return false;
			continue;
		}
		if (rel->subroot != NULL && agg_planned_query_may_raise(rel->subroot))
		{
			sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JSON_ORDER, SAGG_RCAT_EVAL_ORDER, "EXISTS lookup subquery may raise");
			return false;
		}
		if (!sift_agg_lateral_join_exists_dim(x->root, x->sub, x->map, rel, relid, sh, sh->nd - 1, x->sp, outer_resid_len, ndims))
		{
			sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JOIN, SAGG_RCAT_CHILD_UNAVAIL, "EXISTS lateral lookup child is unavailable");
			return false;
		}
		if (!sh->dim[sh->nd - 1].probed && sh->dim[sh->nd - 1].rel->subroot != NULL && agg_planned_query_may_raise(sh->dim[sh->nd - 1].rel->subroot))
		{
			sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JSON_ORDER, SAGG_RCAT_EVAL_ORDER, "EXISTS lookup dimension may raise");
			return false;
		}
		if (!sift_agg_dim_rel_ok(x->root, sh->dim[sh->nd - 1].rel, ndims))
		{
			sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JOIN, SAGG_RCAT_BUDGET, "EXISTS lookup dimension exceeds memory budget");
			return false;
		}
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
	if (quals_of(&x, sh->elem, &sh->resid, elem, lateral, left) && add_dims(&x, sh, lateral, left, outer_resid_len, &sh->resid))
		return true;
	sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_WHERE, SAGG_RCAT_SHAPE, "EXISTS subquery over JSONB expansion could not be pushed into the aggregate scan");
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

const SubPlan *
sift_agg_exists_test_subplan(PlannerInfo *root, const SiftAggJoinShape *sh, const RestrictInfo *ri)
{
	const Expr *q = sift_agg_guarded_qual(root, sh->fact, ri);

	if (q != NULL && bms_is_empty(ri->outer_relids))
	{
		if (IsA(q, BooleanTest) && ((const BooleanTest *) q)->booltesttype == IS_TRUE)
			q = ((const BooleanTest *) q)->arg;
		if (IsA(q, BoolExpr) && ((const BoolExpr *) q)->boolop == NOT_EXPR)
			q = (const Expr *) linitial(((const BoolExpr *) q)->args);
	}
	return sift_agg_exists_subplan(q);
}

static bool
extend_test_dim(PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri, const SubPlan *sp_in, SiftAggTestMode mode)
{
	const SubPlan *sp = ri != NULL ? sift_agg_exists_test_subplan(root, sh, ri) : sp_in;
	Exists		x = {.root = root,.sp = sp,.ok = true};
	RelOptInfo *elem = NULL;
	List	   *lateral = NIL;
	bool	   *left;
	SiftAggExistsTestDim *td;

	const SiftAggJoinDim *cdim = closing_right_dim(sh);
	const int	nmain = sift_agg_join_nmain(sh);
	int			nl;
	bool		has_inner = false;

	if (sp == NULL || sh->semi || sp->useHashTable || sp->testexpr != NULL ||
		list_length(sp->args) != list_length(sp->parParam) || sp->plan_id < 1)
		return false;
	if (ri != NULL)
	{
		if (!ri->is_pushed_down || ri->is_clone || sh->elem == NULL ||
			(!bms_is_empty(ri->outer_relids) &&
			 !(cdim != NULL && bms_equal(ri->outer_relids, cdim->rels) && bms_is_subset(ri->required_relids, cdim->under))))
			return false;
	}
	for (int d = 0; d < nmain; d++)
		if (sift_star_preserves_dim(sh->dim[d].mode) && &sh->dim[d] != cdim)
			return false;
	x.sub = list_nth(root->glob->subroots, sp->plan_id - 1);
	left = palloc0(x.sub->simple_rel_array_size * sizeof(bool));
	x.map = palloc0(x.sub->simple_rel_array_size * sizeof(Index));
	if (!plain_sub(x.sub) || !sub_rels(x.sub, &elem, &lateral) || (nl = list_length(lateral)) < 1 || !left_joins(x.sub, left) || left[elem->relid])
		return false;
	if (sh->nd + nl > SIFT_STAR_MAX_DIMS)
	{
		sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JOIN, SAGG_RCAT_BUDGET, "EXISTS lookup dimensions exceed max dimensions");
		return false;
	}
	td = palloc0(sizeof(*td));
	if (!elem_function(&x, elem, sh->fact, &td->rte))
		return false;
	td->ri = ri;
	td->sp = sp;
	td->sub = x.sub;
	td->mode = mode;
	td->dim = sh->nd;
	td->ndims = nl;
	td->stage = -1;
	x.map[elem->relid] = (td->elem_rel = element_rel(&x, planner_rt_fetch(elem->relid, x.sub), elem))->relid;
	foreach_ptr(RelOptInfo, rel, lateral)
		x.map[rel->relid] = add_rte(root, dimension_rte(planner_rt_fetch(rel->relid, x.sub)));
	if (sh->test_dims == NIL)
		sh->nmain = sh->nd;
	sh->test_dims = lappend(list_copy(sh->test_dims), td);
	if (!quals_of(&x, td->elem_rel, &td->resid, elem, lateral, left) ||
		!add_dims(&x, sh, lateral, left, list_length(sh->resid), &td->resid))
		return false;
	for (int d = td->dim; d < td->dim + td->ndims; d++)
	{
		if (sh->dim[d].ranked)
			return false;
		foreach_node(RestrictInfo, oni, sh->dim[d].on)
			if (agg_node_may_raise((Node *) oni->clause) || contain_volatile_functions((Node *) oni->clause) ||
				!sift_agg_pgexpr_plan_ok(root, oni->clause))
				return false;
		has_inner |= sh->dim[d].mode == SAGG_J_INNER_EQUI;
		for (int k = 0; k < sh->dim[d].nkeys; k++)
		{
			const Node *probe = sh->dim[d].probe[k];

			if (probe == NULL)
				return false;
			if (sh->dim[d].kexpr[k] != NULL &&
				(agg_node_may_raise(unconstify(Node *, sh->dim[d].kexpr[k])) ||
				 contain_volatile_functions(unconstify(Node *, sh->dim[d].kexpr[k])) ||
				 !sift_agg_pgexpr_plan_ok(root, (const Expr *) sh->dim[d].kexpr[k])))
				return false;
			if (IsA(probe, Var))
			{
				const Var  *v = (const Var *) probe;
				const int	role = sift_agg_join_role(sh, v);

				if (v->varlevelsup != 0 || v->varattno <= 0 ||
					(v->varno != sh->fact->relid && v->varno != td->elem_rel->relid &&
					 !(role >= 0 && role < sh->nmain) && !(role >= td->dim && role < d)))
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
						(v->varno != sh->fact->relid && v->varno != td->elem_rel->relid &&
						 !(role >= 0 && role < sh->nmain) && !(role >= td->dim && role < d)))
						return false;
				}
			}
		}
	}
	return td->resid != NIL || has_inner;
}

bool
sift_agg_exists_test_dim(PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri)
{
	SiftAggJoinShape trial = *sh;

	if (!extend_test_dim(root, &trial, ri, NULL, SAGG_TEST_ROW_FILTER))
		return false;
	*sh = trial;
	return true;
}

bool
sift_agg_exists_test_dim_expr(PlannerInfo *root, SiftAggJoinShape *sh, const SubPlan *sp, SiftAggTestMode mode)
{
	SiftAggJoinShape trial = *sh;

	if (!extend_test_dim(root, &trial, NULL, sp, mode))
		return false;
	*sh = trial;
	return true;
}

const SiftAggExistsTestDim *
sift_agg_exists_test_dim_of(const List *test_dims, const RestrictInfo *where)
{
	foreach_ptr(SiftAggExistsTestDim, td, test_dims)
		if (td->ri != NULL && td->ri == where)
			return td;
	return NULL;
}

const SiftAggExistsTestDim *
sift_agg_exists_test_dim_of_sp(const List *test_dims, const SubPlan *sp)
{
	foreach_ptr(SiftAggExistsTestDim, td, test_dims)
		if (td->sp == sp)
			return td;
	return NULL;
}

static bool
exists_subplan_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	if (IsA(n, SubPlan) && ((const SubPlan *) n)->subLinkType == EXISTS_SUBLINK)
		return true;
	return expression_tree_walker(n, exists_subplan_walker, cx);
}

bool
sift_agg_exists_in_stmt(const RelOptInfo *rel, const RelOptInfo *out, const GroupPathExtraData *extra)
{
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		if (sift_agg_exists_subplan(ri->clause) != NULL)
			return true;
	if (out != NULL && exists_subplan_walker((Node *) out->reltarget->exprs, NULL))
		return true;
	if (extra != NULL && exists_subplan_walker(extra->havingQual, NULL))
		return true;
	return false;
}

typedef struct FilterDimWalk
{
	PlannerInfo *root;
	SiftAggJoinShape *sh;
	SiftAggTestMode mode;
} FilterDimWalk;

static void
collect_clause_filter_dims(FilterDimWalk *w, Node *clause)
{
	foreach_ptr(Node, conjunct, make_ands_implicit((Expr *) clause))
	{
		const Node *c = conjunct;

		if (is_orclause(c))
		{
			foreach_ptr(Node, arm, ((const BoolExpr *) c)->args)
				collect_clause_filter_dims(w, arm);
			continue;
		}
		if (IsA(c, BooleanTest) && ((const BooleanTest *) c)->booltesttype == IS_TRUE)
			c = (const Node *) ((const BooleanTest *) c)->arg;
		if (IsA(c, BoolExpr) && ((const BoolExpr *) c)->boolop == NOT_EXPR)
			c = linitial(((const BoolExpr *) c)->args);
		if (IsA(c, SubPlan) && ((const SubPlan *) c)->subLinkType == EXISTS_SUBLINK &&
			sift_agg_exists_test_dim_of_sp(w->sh->test_dims, (const SubPlan *) c) == NULL)
			(void) sift_agg_exists_test_dim_expr(w->root, w->sh, (const SubPlan *) c, w->mode);
	}
}

static bool
filter_dim_walker(Node *n, FilterDimWalk *w)
{
	if (n == NULL)
		return false;
	if (IsA(n, Aggref))
	{
		const Aggref *agg = (const Aggref *) n;

		if (agg->aggfilter != NULL)
		{
			w->mode = SAGG_TEST_AGG_FILTER;
			collect_clause_filter_dims(w, (Node *) agg->aggfilter);
		}
		w->mode = SAGG_TEST_BOOL_EXPR;
		return expression_tree_walker((Node *) agg->args, filter_dim_walker, w);
	}
	if (IsA(n, CaseExpr))
	{
		w->mode = SAGG_TEST_BOOL_EXPR;
		foreach_node(CaseWhen, when, ((const CaseExpr *) n)->args)
			collect_clause_filter_dims(w, (Node *) when->expr);
	}
	return expression_tree_walker(n, filter_dim_walker, w);
}

void
sift_agg_exists_collect_filter_dims(PlannerInfo *root, const RelOptInfo *out, const GroupPathExtraData *extra, SiftAggJoinShape *sh)
{
	FilterDimWalk w = {.root = root,.sh = sh,.mode = SAGG_TEST_AGG_FILTER};

	if (sh->semi || out == NULL)
		return;
	(void) filter_dim_walker((Node *) out->reltarget->exprs, &w);
	if (extra != NULL && extra->havingQual != NULL)
		(void) filter_dim_walker(extra->havingQual, &w);
}

static bool
disjoint_values_ranges(const RangeTblEntry *rte, const Var *kvar)
{
	TypeCacheEntry *tc;
	int			n, col;
	RangeType **ranges;

	if (rte->rtekind != RTE_VALUES || kvar == NULL || kvar->varattno < 1 || kvar->vartype != DATERANGEOID)
		return false;
	n = list_length(rte->values_lists);
	if (n < 1 || n > 64)
		return false;
	col = kvar->varattno - 1;
	tc = lookup_type_cache(DATERANGEOID, TYPECACHE_RANGE_INFO);
	ranges = palloc_array(RangeType *, n);
	for (int i = 0; i < n; i++)
	{
		const List *row = list_nth_node(List, rte->values_lists, i);
		const Node *e;
		const Const *c;

		if (col >= list_length(row))
			return false;
		e = list_nth(row, col);
		if (!IsA(e, Const))
			return false;
		c = (const Const *) e;
		if (c->constisnull || c->consttype != DATERANGEOID)
			return false;
		ranges[i] = DatumGetRangeTypeP(c->constvalue);
		for (int j = 0; j < i; j++)
			if (range_overlaps_internal(tc, ranges[j], ranges[i]))
				return false;
	}
	return true;
}

bool
sift_agg_exists_main_unique(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	for (int d = 0; sh->semi && d < sh->nmain; d++)
	{
		const SiftAggJoinDim *jd = &sh->dim[d];
		SiftAggKey	keys[SIFT_STAR_MAX_KEYS];
		const RangeTblEntry *rte;

		if ((jd->lateral && !jd->ranked) || sift_star_filters(jd->mode) || sift_star_preserves_dim(jd->mode))
			continue;
		if (jd->mode == SAGG_J_RANGE_SMALL && bms_membership(jd->rels) == BMS_SINGLETON && jd->nkeys == 1)
		{
			rte = planner_rt_fetch(bms_singleton_member(jd->rels), root);
			if (disjoint_values_ranges(rte, jd->key[0]))
				continue;
		}
		if (jd->mode != SAGG_J_INNER_EQUI && jd->mode != SAGG_J_LEFT_EQUI)
			return false;
		if (jd->key_relid != 0 && sift_agg_join_unique_on_keys(root, jd))
			continue;
		if (bms_membership(jd->rels) != BMS_SINGLETON)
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
	{
		if (((const Param *) n)->paramkind == PARAM_EXTERN)
			return false;
		w->ok &= bms_is_subset(pull_varnos(w->root, outer_of(n, w->sp)), w->sh->fact->relids);
	}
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
	return n != NULL && ((IsA(n, CaseExpr) || IsA(n, CoalesceExpr)) ? contain_subplans(n) : expression_tree_walker(n, case_subplans, cx));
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

/* the COALESCE holds a sub-plan in a fallback argument after the first */
static bool
coalesce_arms_late(const CoalesceExpr *c)
{
	bool		late = false;

	foreach_ptr(Node, arg, c->args)
		late |= foreach_current_index(arg) > 0 && contain_subplans(arg);
	return late;
}

/* an argument of an aggregate that is a CASE/COALESCE holds a sub-plan out of its first arm, or one that is not holds a CASE/COALESCE with one; any sub-plan of the arguments of an aggregate with a FILTER,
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
		late |= IsA(te->expr, CaseExpr) ? case_arms_late((const CaseExpr *) te->expr) :
			IsA(te->expr, CoalesceExpr) ? coalesce_arms_late((const CoalesceExpr *) te->expr) :
			case_subplans((Node *) te->expr, NULL);
	return late;
}

bool
sift_agg_exists_filters_late(const List *filters, Node *exprs)
{
	return contain_subplans((Node *) filters) && (raises_beside_exists(exprs, NULL) || case_late(exprs, NULL));
}
