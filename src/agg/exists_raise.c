/*
 * agg/exists_raise.c - keyed lookup dimension raise-safety analysis for EXISTS subplans (agg/exists_plan.h).
 */
#include "postgres.h"

#include "catalog/pg_inherits.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/fmgroids.h"

#include "agg/agg.h"
#include "agg/exists_plan.h"
#include "agg/join/pairs.h"
#include "agg/jsonb_check.h"
#include "agg/lateral_keys.h"
#include "agg/plan/join.h"
#include "agg/plan/qual.h"
#include "agg/safety.h"
#include "agg/unnest/jsonb.h"

static bool
is_union_collapse_values(const PlannerInfo *root, const SiftAggJoinDim *jd)
{
	const RangeTblEntry *rte;

	if (jd->mode != SAGG_J_RANGE_SMALL || jd->lateral || bms_membership(jd->rels) != BMS_SINGLETON)
		return false;
	rte = planner_rt_fetch(bms_singleton_member(jd->rels), root);
	return rte->rtekind == RTE_VALUES && rte->eref != NULL && rte->eref->aliasname != NULL &&
		strcmp(rte->eref->aliasname, "_sift_ub") == 0;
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
is_test_dim_elem(const List *test_dims, const RelOptInfo *rel)
{
	foreach_ptr(SiftAggExistsTestDim, td, test_dims)
		if (td->elem_rel == rel)
			return true;
	return false;
}

static bool
same_srf_contract(const SiftAggElemRte *outer, const SiftAggElemRte *inner)
{
	if (outer->fn != inner->fn || !equal(outer->array, inner->array))
		return false;
	if (outer->fn != SAGG_E_RECORDSET)
		return true;
	for (int i = 0; i < list_length(inner->names); i++)
	{
		const char *iname = strVal(list_nth(inner->names, i));
		const Oid	itype = list_nth_oid(inner->types, i);
		bool		found = false;

		if (itype == TEXTOID || itype == JSONBOID)
			continue;
		for (int j = 0; j < list_length(outer->names); j++)
			if (strcmp(iname, strVal(list_nth(outer->names, j))) == 0 &&
				list_nth_oid(outer->types, j) == itype)
			{
				found = true;
				break;
			}
		if (!found)
			return false;
	}
	return true;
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
		er1 != NULL && er2 != NULL && er1->rtekind == RTE_FUNCTION && er2->rtekind == RTE_FUNCTION &&
		er1->funcordinality == er2->funcordinality && same_srf_contract(&sh->rte, &td->rte);
	Index	   *map;
	Relids		included = NULL;
	Relids		ub_rels = NULL;
	int			idx = 0;

	if (!elem_last_in_keys_plan(keys_root, fn_rti))
		return false;
	if (frte->rtekind != RTE_RELATION || (frte->inh && has_subclass(frte->relid)) ||
		agg_rte_has_rls(root, frte) || frte->securityQuals != NIL || frte->tablesample != NULL)
		return false;
	if (sh->splits != NIL || (sh->semi && sh->test_dims != NIL))
		return false;
	if (!sh->semi && sh->elem != NULL && !same_srf && (sh->elem->baserestrictinfo != NIL || sh->elem->joininfo != NIL))
		return false;
	map = palloc0(Max(root->simple_rel_array_size, list_length(root->parse->rtable) + 1) * sizeof(Index));
	foreach_node(RelOptInfo, rel, rels)
	{
		map[rel->relid] = ++idx;
		if (rel->rtekind != RTE_FUNCTION)
			included = bms_add_member(included, rel->relid);
	}
	if (outer_resid_len > 0)
	{
		for (int i = 0; i < outer_resid_len && i < list_length(sh->resid); i++)
		{
			const RestrictInfo *ri = list_nth_node(RestrictInfo, sh->resid, i);

			if (same_srf && !ri->pseudoconstant && bms_is_member(sh->elem->relid, ri->clause_relids))
				continue;
			if (!clause_in_keys(ri, map, included))
				return false;
		}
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

			if ((this_sp != NULL && (ri->clause == (Expr *) this_sp || sift_agg_guarded_qual(root, sh->fact, ri) == (Expr *) this_sp)) || ri->is_clone)
				continue;
			(void) sift_agg_remap_columns((Node *) ri->clause, map, &ok);
			if (!ok)
				return false;
		}
	}

	for (int d = 0; d < Min(at, sh->nmain); d++)
	{
		const SiftAggJoinDim *jd = &sh->dim[d];

		if (sift_star_preserves_dim(jd->mode))
		{
			if (jd->closing && jd->mode == SAGG_J_RIGHT_EQUI && d == sh->nmain - 1)
			{
				ub_rels = bms_add_members(ub_rels, jd->rels);
				continue;
			}
			return false;
		}
		if (sift_star_anti(jd->mode))
			return false;
		if (sift_star_keeps_fact(jd->mode))
		{
			if (left_dim_referenced_by_emptying(root, sh, jd->rels))
				return false;
			continue;
		}
		if (is_union_collapse_values(root, jd))
		{
			ub_rels = bms_add_members(ub_rels, jd->rels);
			continue;
		}
		if (jd->lateral ||
			!bms_is_subset(bms_difference(jd->rels, root->outer_join_rels), included))
			return false;
		foreach_node(RestrictInfo, ri, jd->on)
			if (!clause_in_keys(ri, map, included))
				return false;
	}
	for (int r = 1; r < root->simple_rel_array_size; r++)
	{
		const RelOptInfo *rel = root->simple_rel_array[r];

		if (rel == NULL || rel->reloptkind != RELOPT_BASEREL)
			continue;
		if (!bms_is_member(rel->relid, included) && !bms_is_member(rel->relid, ub_rels) &&
			rel != sh->elem && !is_test_dim_elem(sh->test_dims, rel))
		{
			foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
				if (ri->is_pushed_down && (this_sp == NULL || (ri->clause != (Expr *) this_sp && sift_agg_guarded_qual(root, sh->fact, ri) != (Expr *) this_sp)))
					return false;
		}
		foreach_node(RestrictInfo, ri, rel->joininfo)
		{
			if ((this_sp != NULL && (ri->clause == (Expr *) this_sp || sift_agg_guarded_qual(root, sh->fact, ri) == (Expr *) this_sp)) || ri->is_clone)
				continue;
			if (same_srf && !ri->pseudoconstant && bms_is_member(sh->elem->relid, ri->clause_relids))
				continue;
			if (bms_overlap(ri->clause_relids, ub_rels) &&
				bms_is_subset(bms_difference(ri->clause_relids, ub_rels), included))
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
		if (bms_is_subset(ec->ec_relids, ub_rels))
			continue;
		if (ec->ec_has_volatile)
			return false;
		foreach_node(RestrictInfo, ri, ec->ec_sources)
		{
			if ((this_sp != NULL && (ri->clause == (Expr *) this_sp || sift_agg_guarded_qual(root, sh->fact, ri) == (Expr *) this_sp)) || ri->is_clone)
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
		if (!sh->semi && sh->test_dims != NIL)
			((SiftAggExistsTestDim *) llast(sh->test_dims))->outer_covered = true;
		else
			sh->outer_covered = true;
		return false;
	}
	return true;
}
