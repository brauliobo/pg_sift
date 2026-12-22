/*
 * agg/join/shape.c - the dimensions of a join the planner of the other joins (agg/join/plan.c) reads: the relations each inner, left, RIGHT, FULL, semi or anti join adds (agg/join/shape.h).
 */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/pathnodes.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/joininfo.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"

#include "agg/cost/card.h"
#include "agg/dim_keys.h"
#include "agg/join/pairs.h"
#include "agg/join/push.h"
#include "agg/join/series_plan.h"
#include "agg/exists_plan.h"
#include "agg/join/shape.h"
#include "agg/plan/ast.h"
#include "agg/plan/join.h"
#include "agg/safety.h"
#include "agg/source_rel.h"
#include "parser/parsetree.h"

bool
sift_agg_join_add_dim(SiftAggJoinShape *sh, Relids rels, SiftAggJoinMode mode)
{
	if (sh->nd == SIFT_STAR_MAX_DIMS)
		return false;
	for (int i = 0; i < sh->nd; i++)
		if (bms_overlap(sh->dim[i].rels, rels))
			return false;
	sh->dim[sh->nd++] = (SiftAggJoinDim) {.rels = rels,.mode = mode};
	return true;
}

static bool
single_in(Relids r, Relids rest)
{
	return bms_membership(r) == BMS_SINGLETON && bms_is_subset(r, rest);
}

/* the relations a RIGHT or FULL join keeps for the fact table: one of them, or all of them (a join of them is then the dimension) */
static bool
kept_in(Relids l, Relids rest)
{
	return single_in(l, rest) || bms_equal(l, rest);
}

/*
 * a dimension a RIGHT or FULL join keeps; closing: of the join of all the other relations, the last join of the statement. The pairs of an unnest go through the join as its fact side does:
 * a lateral relation the statement joins above it (f RIGHT JOIN d .. CROSS JOIN LATERAL x) runs after the join, on its rows of no fact row too, and is no such side
 */
static bool
preserved_dim(SiftAggJoinShape *sh, Relids rels, SiftAggJoinMode mode, const SpecialJoinInfo *sj, Relids under, bool closing)
{
	if ((sh->elem != NULL && !bms_is_member(sh->elem->relid, bms_union(sj->syn_lefthand, sj->syn_righthand))) || !sift_agg_join_add_dim(sh, rels, mode))
		return false;
	sh->dim[sh->nd - 1].closing = closing;
	sh->dim[sh->nd - 1].ojrelid = sj->ojrelid;
	sh->dim[sh->nd - 1].under = under;
	return true;
}

/* the relations read nothing of a relation outside within, as the arguments of a lateral function do */
static bool
lateral_within(PlannerInfo *root, Relids rels, Relids within)
{
	int			r = -1;

	while ((r = bms_next_member(rels, r)) >= 0)
		if (root->simple_rel_array[r] != NULL && !bms_is_subset(root->simple_rel_array[r]->lateral_relids, within))
			return false;
	return true;
}

/* the nullable side of a LEFT join is an inner join of relations of the statement (f LEFT JOIN (d1 JOIN d2 ON ..) ON ..): no other special join is within it */
static bool
inner_join_in(PlannerInfo *root, const SpecialJoinInfo *sj, Relids rest)
{
	if (bms_membership(sj->min_righthand) != BMS_MULTIPLE || !bms_is_subset(sj->min_righthand, rest) || !bms_equal(sj->min_righthand, sj->syn_righthand) ||
		!lateral_within(root, sj->min_righthand, sj->min_righthand))
		return false;
	foreach_node(SpecialJoinInfo, o, root->join_info_list)
		if (o != sj && bms_overlap(bms_union(o->min_lefthand, o->min_righthand), sj->syn_righthand))
			return false;
	return true;
}

static bool dim_function_left_join(PlannerInfo *root, const SpecialJoinInfo *sj, Relids rest);

/* the nullable side of sj plus the right sides of JOIN_LEFT dims that commute below sj into its nullable side */
static Relids
commuted_rhs(PlannerInfo *root, const SpecialJoinInfo *sj, Relids rest)
{
	Relids		rhs = bms_copy(sj->syn_righthand);

	if (bms_is_empty(sj->commute_above_l) && bms_is_empty(sj->commute_above_r))
		return rhs;
	foreach_node(SpecialJoinInfo, o, root->join_info_list)
		if ((bms_is_member(o->ojrelid, sj->commute_above_l) || bms_is_member(o->ojrelid, sj->commute_above_r)) &&
			o->jointype == JOIN_LEFT && bms_is_empty(o->commute_below_r) && !dim_function_left_join(root, o, rest) &&
			(single_in(o->min_righthand, rest) || inner_join_in(root, o, rest)) && bms_is_subset(o->min_lefthand, rhs))
			rhs = bms_add_members(rhs, o->min_righthand);
	return rhs;
}

/* the special join of the statement as a dimension: a left join to a relation or an inner join of relations (including folded dimension functions), the relation a RIGHT or FULL join keeps, the relations under a semi or anti join; false for any other */
static bool
special_dim(PlannerInfo *root, SiftAggJoinShape *sh, const SpecialJoinInfo *sj, Relids rest, Relids funcs, Relids func_ojs)
{
	Relids		fact = bms_make_singleton(sh->fact->relid);
	Relids		l = sj->min_lefthand,
				r = sj->min_righthand,
				r_clean = bms_del_members(bms_del_members(bms_copy(r), funcs), func_ojs),
				rest_clean = bms_del_members(bms_copy(rest), funcs);
	Relids		before = bms_add_members(bms_copy(rest), fact);	/* the relations of the statement: a FULL join of a dimension is the last join, of all the others */

	switch (sj->jointype)
	{
		case JOIN_LEFT:
			if (single_in(r_clean, rest_clean) || inner_join_in(root, sj, rest))
			{
				if (!sift_agg_join_add_dim(sh, r_clean, SAGG_J_LEFT_EQUI))
					return false;
				sh->dim[sh->nd - 1].ojrelid = sj->ojrelid;
				return true;
			}
			if (single_in(l, rest) && bms_equal(bms_intersect(commuted_rhs(root, sj, rest), before), bms_del_members(bms_copy(before), l)))
				return preserved_dim(sh, l, SAGG_J_RIGHT_EQUI, sj, sj->syn_righthand, true);
			return bms_equal(r, fact) && kept_in(l, rest) && preserved_dim(sh, l, SAGG_J_RIGHT_EQUI, sj, sj->syn_righthand, false);
		case JOIN_FULL:
			if (single_in(r, rest) && bms_equal(bms_intersect(sj->syn_lefthand, before), bms_del_members(bms_copy(before), r)))
				return preserved_dim(sh, r, SAGG_J_FULL_EQUI, sj, sj->syn_lefthand, true);
			return bms_equal(r, fact) && kept_in(l, rest) && preserved_dim(sh, l, SAGG_J_FULL_EQUI, sj, sj->syn_righthand, false);
		case JOIN_ANTI:
			if (bms_equal(bms_difference(r, root->outer_join_rels), fact) && single_in(l, rest))
				return preserved_dim(sh, l, SAGG_J_RIGHT_ANTI, sj, sj->syn_righthand, false);
			sift_fallthrough;
		case JOIN_SEMI:
			return bms_is_subset(bms_difference(r, root->outer_join_rels), rest) && sift_agg_join_add_dim(sh, r, sj->jointype == JOIN_SEMI ? SAGG_J_SEMI_EQUI : SAGG_J_ANTI_EQUI);
		default:
			return false;
	}
}

/* a join under the right side of a semi or anti join: the plan of that dimension makes it */
static bool
under_semi(const SpecialJoinInfo *sj, const List *joins)
{
	Relids		rels = bms_union(sj->min_lefthand, sj->min_righthand);

	foreach_node(SpecialJoinInfo, o, joins)
		if (o != sj && (o->jointype == JOIN_SEMI || o->jointype == JOIN_ANTI) && bms_is_subset(rels, o->min_righthand))
			return true;
	return false;
}

/*
 * the LEFT JOIN of the element: its nullable side is the element, or the element and the relations of LEFT JOINs nested in that side after it (the lookups of the element), which are dimensions
 * of the pairs: a pair with no element matches none of them as long as their keys read the element (the caller's to check)
 */
static bool
elem_left_join(PlannerInfo *root, SiftAggJoinShape *sh, const SpecialJoinInfo *sj)
{
	Relids		rest;

	if (sh->elem == NULL || sj->jointype != JOIN_LEFT || !bms_is_member(sh->elem->relid, sj->min_righthand))
		return false;
	rest = bms_del_member(bms_copy(sj->min_righthand), sh->elem->relid);
	foreach_node(SpecialJoinInfo, o, root->join_info_list)
		if (o != sj && o->jointype == JOIN_LEFT && bms_is_subset(o->syn_righthand, sj->min_righthand) && bms_is_subset(o->min_lefthand, sj->min_righthand))
			rest = bms_del_members(bms_del_member(rest, o->ojrelid), o->syn_righthand);
	if (!bms_is_empty(rest))
		return false;
	sh->elem_nest = bms_del_member(bms_difference(sj->min_righthand, root->outer_join_rels), sh->elem->relid);
	return true;
}

/*
 * a semi or anti join of one dimension to relations that read nothing else (`d.k IN (SELECT ..)`): the join PostgreSQL makes of them is that dimension, with the rows the filter keeps; an EXISTS over
 * the elements of an array of the fact table is no such filter
 */
static bool
dim_filter(PlannerInfo *root, const SpecialJoinInfo *sj, Relids rest)
{
	return (sj->jointype == JOIN_SEMI || sj->jointype == JOIN_ANTI) && single_in(sj->min_lefthand, rest) && bms_is_subset(sj->min_righthand, rest) &&
		lateral_within(root, sj->min_righthand, bms_union(sj->min_lefthand, sj->min_righthand));
}

/* the relations of the inner dimension of relation r: its own and those joined to it */
static Relids
filtered_rels(int r, const List *filters)
{
	Relids		rels = bms_make_singleton(r);

	foreach_node(SpecialJoinInfo, sj, filters)
		if (bms_is_member(r, sj->min_lefthand))
			rels = bms_add_members(rels, sj->min_righthand);
	return rels;
}

/* every filter is of an inner dimension that no filter is of in turn, and the relations it reads are no other dimension's */
static bool
filters_ok(const List *filters, Relids filtering, Relids rest)
{
	foreach_node(SpecialJoinInfo, sj, filters)
		if (!bms_is_subset(sj->min_lefthand, rest) || bms_overlap(sj->min_lefthand, filtering))
			return false;
	return bms_is_subset(filtering, rest);
}

/* a function of the columns of dimension relations only (unnest(d.labels)): the plan of their dimension joins it to them, as the statement does */
static bool
dim_function(PlannerInfo *root, Relids rest, int r)
{
	const RelOptInfo *rel = root->simple_rel_array[r];

	return rel != NULL && rel->rtekind == RTE_FUNCTION && !bms_is_empty(rel->lateral_relids) && bms_is_subset(rel->lateral_relids, rest);
}

/* the LEFT JOIN LATERAL of a function of dimension relations; its ON clause is checked where the shape places it (a condition of a relation outside the dimension has no place) */
static bool
dim_function_left_join(PlannerInfo *root, const SpecialJoinInfo *sj, Relids rest)
{
	return sj->jointype == JOIN_LEFT && single_in(sj->min_righthand, rest) && dim_function(root, rest, bms_singleton_member(sj->min_righthand));
}

/*
 * the join of the relations dim of an inner dimension and the function a LEFT JOIN LATERAL adds to them. Joined to the fact table, it is the statement's join: an inner join then a left join of
 * relations of its one side is that side's left join, inner joined. PostgreSQL makes no such join when the ON clause names no relation (its min_lefthand is then the whole left side): it is made
 * here, as make_join_rel would with that side's relations as min_lefthand
 */
static bool
left_function_rel(PlannerInfo *root, Relids dim, SpecialJoinInfo *sj)
{
	RelOptInfo *outer = bms_membership(dim) == BMS_SINGLETON ? root->simple_rel_array[bms_singleton_member(dim)] : find_join_rel(root, dim);
	RelOptInfo *inner = root->simple_rel_array[bms_singleton_member(sj->min_righthand)];
	const Relids joinrelids = bms_add_member(bms_union(dim, inner->relids), sj->ojrelid);
	SpecialJoinInfo *own;
	RelOptInfo *rel;
	List	   *restrictlist;

	if (outer == NULL || find_join_rel(root, joinrelids) != NULL)
		return outer != NULL;
	own = copyObject(sj);
	own->min_lefthand = bms_copy(outer->relids);
	own->syn_lefthand = bms_copy(outer->relids);
	rel = build_join_rel(root, joinrelids, outer, inner, own, NIL, &restrictlist);
	add_paths_to_joinrel(root, rel, outer, inner, JOIN_LEFT, own, restrictlist);
	set_cheapest(rel);
	return true;
}

/* the special join that adds relation r: a LEFT JOIN of a function of dimension relations, or NULL for an inner one */
static SpecialJoinInfo *
function_join(PlannerInfo *root, Relids ojs, int r)
{
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		if (bms_is_member(foreach_current_index(sj), ojs) && bms_is_member(r, sj->min_righthand))
			return sj;
	return NULL;
}

/* each function of dimension relations joins the inner or left dimension of the relations it reads, in the join of the two PostgreSQL planned or left_function_rel makes */
static bool
fold_dim_functions(PlannerInfo *root, SiftAggJoinShape *sh, Relids funcs, Relids ojs)
{
	int			r = -1;

	while ((r = bms_next_member(funcs, r)) >= 0)
	{
		SpecialJoinInfo *sj = function_join(root, ojs, r);
		SiftAggJoinDim *d = sh->dim;

		while (d < sh->dim + sh->nd && !bms_is_subset(root->simple_rel_array[r]->lateral_relids, d->rels))
			d++;
		if (d == sh->dim + sh->nd || (d->mode != SAGG_J_INNER_EQUI && d->mode != SAGG_J_LEFT_EQUI) ||
			(sj != NULL && !bms_is_empty(sj->commute_below_r) && (d->ojrelid == 0 || !bms_equal(sj->commute_below_r, bms_make_singleton(d->ojrelid)))) ||
			(sj != NULL && !left_function_rel(root, d->rels, sj)))
			return false;
		d->rels = bms_add_member(bms_copy(d->rels), r);
		if (sj != NULL)
			d->rels = bms_add_member(d->rels, sj->ojrelid);
	}
	return true;
}

/* a clause or an equivalence joins relation r to one of the relations reached */
static bool
joined_to(PlannerInfo *root, int r, Relids reached)
{
	int			m = -1;

	while ((m = bms_next_member(reached, m)) >= 0)
		if (root->simple_rel_array[m] != NULL && have_relevant_joinclause(root, root->simple_rel_array[r], root->simple_rel_array[m]))
			return true;
	return false;
}

/*
 * the inner dimensions in the order their joins reach them from the fact table (a snowflake's d1 before the d2 it joins), whatever the order of the FROM list: a key is probed by the
 * relations before its dimension. Of those reached at once, and of those no join reaches, the order of the relations
 */
static void
order_by_reach(PlannerInfo *root, const SiftAggJoinShape *sh, const int *rs, int n, int *out)
{
	Relids		reached = bms_make_singleton(sh->fact->relid);
	bool		taken[SIFT_STAR_MAX_DIMS] = {0};

	if (sh->elem != NULL)
		reached = bms_add_member(reached, sh->elem->relid);
	for (int i = 0; i < n; i++)
	{
		int			pick = -1;

		for (int j = 0; j < n && (pick < 0 || !joined_to(root, rs[pick], reached)); j++)
			if (!taken[j] && (pick < 0 || joined_to(root, rs[j], reached)))
				pick = j;
		taken[pick] = true;
		out[i] = rs[pick];
		reached = bms_add_member(reached, rs[pick]);
	}
}

static void
move_closing_last(SiftAggJoinShape *sh)
{
	int			p = 0;

	while (p + 1 < sh->nd && !(sift_star_preserves_dim(sh->dim[p].mode) && sh->dim[p].closing))
		p++;
	if (p + 1 < sh->nd)
	{
		SiftAggJoinDim keep = sh->dim[p];

		memmove(&sh->dim[p], &sh->dim[p + 1], (sh->nd - 1 - p) * sizeof(SiftAggJoinDim));
		sh->dim[sh->nd - 1] = keep;
	}
}

bool
sift_agg_join_make_dims(PlannerInfo *root, Relids base, SiftAggJoinShape *sh)
{
	Relids		rest = bms_del_member(bms_copy(base), sh->fact->relid);
	Relids		funcs = NULL,
				ojs = NULL,
				func_ojs = NULL;
	SiftAggJoinDim		inner[SIFT_STAR_MAX_DIMS];
	int			rs[SIFT_STAR_MAX_DIMS],
				order[SIFT_STAR_MAX_DIMS];
	List	   *filters = NIL;
	Relids		filtering = NULL;
	int			ni = 0,
				r = -1;

	if (sh->elem != NULL)
		rest = bms_del_member(rest, sh->elem->relid);
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
	{
		if (!bms_is_empty(sj->commute_below_r))
			return false;
		if (dim_function_left_join(root, sj, rest))
		{
			if (!bms_is_empty(sj->commute_above_r))
				return false;
			ojs = bms_add_member(ojs, foreach_current_index(sj));
			func_ojs = bms_add_member(func_ojs, sj->ojrelid);
			funcs = bms_add_member(funcs, bms_singleton_member(sj->min_righthand));
		}
	}
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
	{
		if (bms_is_member(foreach_current_index(sj), ojs))
			continue;
		if (sj->jointype != JOIN_LEFT && !bms_is_subset(sj->commute_above_r, func_ojs))
			return false;
		if (elem_left_join(root, sh, sj))
		{
			if (sh->elem_left)
				return false;
			sh->elem_left = true;
		}
		else if (under_semi(sj, root->join_info_list))
			continue;
		else if (!sh->split_semi && dim_filter(root, sj, rest))
		{
			filters = lappend(filters, sj);
			filtering = bms_add_members(filtering, sj->min_righthand);
		}
		else if (!special_dim(root, sh, sj, rest, funcs, func_ojs))
			return false;
	}
	for (int i = 0; i < sh->nd; i++)
		rest = bms_del_members(rest, sh->dim[i].rels);
	if (filters != NIL)
	{
		List	   *rem = NIL;
		Relids		rem_f = NULL;

		for (int fi = 0; fi < list_length(filters); fi++)
		{
			SpecialJoinInfo *sj = list_nth_node(SpecialJoinInfo, filters, fi);
			bool		attached = false;

			for (int i = 0; i < sh->nd && !attached; i++)
				if (sift_star_preserves_dim(sh->dim[i].mode) && bms_is_subset(sj->min_lefthand, sh->dim[i].rels) &&
					bms_is_subset(sj->min_righthand, rest) && !bms_overlap(sj->min_lefthand, filtering))
				{
					sh->dim[i].rels = bms_union(sh->dim[i].rels, sj->min_righthand);
					rest = bms_del_members(rest, sj->min_righthand);
					attached = true;
				}
			if (!attached)
			{
				rem = lappend(rem, sj);
				rem_f = bms_add_members(rem_f, sj->min_righthand);
			}
		}
		filters = rem;
		filtering = rem_f;
	}
	if (!filters_ok(filters, filtering, rest))
		return false;
	rest = bms_del_members(rest, filtering);
	rest = bms_del_members(rest, funcs);
	while ((r = bms_next_member(rest, r)) >= 0)
		if (dim_function(root, rest, r))
			funcs = bms_add_member(funcs, r);
	rest = bms_del_members(rest, funcs);
	r = -1;
	while ((r = bms_next_member(rest, r)) >= 0)
	{
		if (sh->nd + ni >= SIFT_STAR_MAX_DIMS)
			return false;
		rs[ni++] = r;
	}
	order_by_reach(root, sh, rs, ni, order);
	for (int i = 0; i < ni; i++)
		inner[i] = (SiftAggJoinDim) {.rels = filtered_rels(order[i], filters),.mode = SAGG_J_INNER_EQUI};
	memmove(&sh->dim[ni], &sh->dim[0], sh->nd * sizeof(SiftAggJoinDim));
	memcpy(&sh->dim[0], inner, ni * sizeof(SiftAggJoinDim));
	sh->nd += ni;
	move_closing_last(sh);
	return (sh->nd > 0 || sh->elem != NULL) && fold_dim_functions(root, sh, funcs, ojs);
}

bool
sift_agg_join_one_dim(PlannerInfo *root, Relids rels, SiftAggJoinShape *sh)
{
	Relids		rest = bms_del_member(bms_copy(rels), sh->fact->relid);

	if (sh->elem != NULL || root->join_info_list == NIL)
		return false;
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		if (bms_is_member(sh->fact->relid, sj->min_lefthand) || bms_is_member(sh->fact->relid, sj->min_righthand))
			return false;
	return sift_agg_join_add_dim(sh, rest, SAGG_J_INNER_EQUI);
}

static AttrNumber
fact_probe_att(const SiftAggJoinShape *sh, const Var *v)
{
	for (int hops = 0; hops <= sh->nd && v != NULL; hops++)
	{
		int			r;

		if (v->varno == sh->fact->relid)
			return v->varattno;
		r = sift_agg_join_role(sh, v);
		if (r < 0 || r >= sh->nd || sh->dim[r].nkeys != 1 || sh->dim[r].kexpr[0] != NULL ||
			(sh->dim[r].mode != SAGG_J_INNER_EQUI && sh->dim[r].mode != SAGG_J_SEMI_EQUI) ||
			sh->dim[r].key[0] == NULL || sh->dim[r].key[0]->varno != v->varno || sh->dim[r].key[0]->varattno != v->varattno)
			return 0;
		v = sift_agg_plain_var(sh->dim[r].probe[0]);
	}
	return 0;
}

double
sift_agg_join_guessed_keys(PlannerInfo *root, const SiftAggJoinShape *sh, double input_rows)
{
	AttrNumber	atts[SIFT_STAR_MAX_DIMS];
	RelOptInfo *rels[SIFT_STAR_MAX_DIMS];

	for (int d = 0; d < sh->nd; d++)
	{
		const SiftAggJoinDim *jd = &sh->dim[d];
		const Var  *v = jd->nkeys == 1 && jd->kexpr[0] == NULL ? sift_agg_plain_var(jd->probe[0]) : NULL;

		atts[d] = (jd->mode == SAGG_J_INNER_EQUI || jd->mode == SAGG_J_SEMI_EQUI ||
				   jd->mode == SAGG_J_RANGE_SMALL || jd->mode == SAGG_J_RANGE_SEMI) &&
			jd->rel != NULL ? fact_probe_att(sh, v) : 0;
		rels[d] = jd->rel;
	}
	return sift_agg_lookups_guess(root, sh->fact, atts, rels, sh->nd, input_rows);
}

double
sift_agg_join_skew_keys(PlannerInfo *root, const SiftAggJoinShape *sh, double input_rows)
{
	double		most = 1.0;

	for (int d = 0; d < sh->nd; d++)
	{
		const SiftAggJoinDim *jd = &sh->dim[d];
		const Var  *v = jd->nkeys == 1 && jd->kexpr[0] == NULL ? sift_agg_plain_var(jd->probe[0]) : NULL;
		const AttrNumber att = (jd->mode == SAGG_J_INNER_EQUI || jd->mode == SAGG_J_SEMI_EQUI) ? fact_probe_att(sh, v) : 0;

		if (att > 0)
			most = Max(most, sift_agg_skew_charge(root, sh->fact, att, jd->rel, input_rows));
	}
	return most;
}

/*
 * the pairs the keys match, which the conditions no key says are tested on: the rows of the join over the share those of the inner joins keep, at most every pair of the relations. A condition
 * of the statement is counted only when every join is inner: over an outer or lateral one, PostgreSQL's share of a test of the nullable side is not what the join keeps
 */
static double
sift_agg_join_key_pairs(PlannerInfo *root, const SiftAggJoinShape *sh, double probes)
{
	List	   *conds = NIL;
	double		most = sh->fact->rows;
	bool		inner = true;
	const int	nmain = sift_agg_join_nmain(sh);

	for (int d = 0; d < nmain; d++)
	{
		const bool	in = sh->dim[d].mode == SAGG_J_INNER_EQUI && !sh->dim[d].lateral;

		most *= Max(sh->dim[d].path->rows, 1.0);
		conds = in ? list_concat_copy(conds, sh->dim[d].on) : conds;
		inner &= in || sh->dim[d].mode == SAGG_J_SEMI_EQUI;
	}
	if (inner && sh->elem == NULL)
		conds = list_concat_copy(conds, sh->resid);
	else if (sh->elem_resid != NIL)
		conds = list_concat_copy(conds, sh->elem_resid);
	return Max(probes / Max(clauselist_selectivity(root, conds, 0, JOIN_INNER, NULL), probes / most), probes);
}

/* the probe is NULL for the pair a LEFT JOIN keeps without an element: it reads the element, through functions that are NULL for a NULL (a gate's CASE keeps the probe or NULL) */
static bool
null_without_elem(const SiftAggJoinShape *sh, const Node *probe)
{
	const CaseExpr *c = (const CaseExpr *) probe;

	if (IsA(probe, CaseExpr) && list_length(c->args) == 1 && c->arg == NULL && IsA(c->defresult, Const) && ((const Const *) c->defresult)->constisnull)
		probe = (const Node *) linitial_node(CaseWhen, c->args)->result;
	return !agg_node_nonstrict((Node *) probe) && bms_is_member(sh->elem->relid, pull_varnos(NULL, (Node *) probe));
}

/*
 * the lookups inside the nullable side of the LEFT JOIN of the element match no row for a pair without one, as the statement's join gives them none (each has a key that reads the element),
 * and no condition but their keys joins them there (a condition of that side would empty it for a row the scan keeps)
 */
bool
sift_agg_join_elem_nest_ok(const SiftAggJoinShape *sh)
{
	for (int d = 0; d < sh->nd; d++)
	{
		bool		keyed = false;

		if (!bms_is_subset(sh->dim[d].rels, sh->elem_nest))
			continue;
		for (int k = 0; k < sh->dim[d].nkeys; k++)
			keyed |= !sh->dim[d].null_safe[k] && null_without_elem(sh, sh->dim[d].probe[k]);
		if (!keyed || sh->dim[d].on != NIL)
			return false;
	}
	foreach_node(RestrictInfo, ri, sh->resid)
		if (bms_overlap(ri->clause_relids, sh->elem_nest))
			return false;
	return true;
}

/* a plain inner dimension joined by its keys alone, or by none: one relation, or the join of the ones chained to it */
static bool
chainable_dim(const SiftAggJoinDim *d)
{
	for (int k = 0; k < d->nkeys; k++)
		if (d->kexpr[k] != NULL)
			return false;
	return d->mode == SAGG_J_INNER_EQUI && !d->lateral && d->on == NIL;
}

/* a semi dimension joined by its keys alone (a list of ids an EXISTS tests): PostgreSQL joins it to another relation only as the distinct keys of its rows, so the join keeps each row of the other once */
static bool
scoping_dim(const SiftAggJoinDim *d)
{
	return d->mode == SAGG_J_SEMI_EQUI && !d->lateral && d->on == NIL && d->nkeys > 0;
}

/* the column of the relations of d that the key of e is probed by; NULL for none */
static const Var *
probed_by(const SiftAggJoinDim *e, int i, const SiftAggJoinDim *d)
{
	const Var  *v = sift_agg_plain_var(e->probe[i]);

	return v != NULL && bms_is_member(v->varno, d->rels) ? v : NULL;
}

/* every key of dimension e is probed by a column of d: e is reached through d alone (a table of the sets the rows of d name), which no lookup of the fact table reads */
static bool
reached_through(const SiftAggJoinDim *e, const SiftAggJoinDim *d)
{
	for (int i = 0; i < e->nkeys; i++)
		if (probed_by(e, i, d) == NULL)
			return false;
	return true;
}

/*
 * every key of dimension e is probed by a column of d, or by a column a key of d is probed by too (a list of ids joined to the table of their rows, both to one column of the fact table):
 * the join of the two on those keys is what the statement says of e
 */
static bool
keys_within(const SiftAggJoinDim *e, const SiftAggJoinDim *d)
{
	for (int i = 0; i < e->nkeys; i++)
	{
		bool		found = probed_by(e, i, d) != NULL;

		for (int k = 0; k < d->nkeys && !found; k++)
			found = equal(e->probe[i], d->probe[k]);
		if (!found)
			return false;
	}
	return true;
}

static Path *
read_path(const SiftAggJoinDim *d)
{
	return d->path != NULL ? d->path : d->rel->cheapest_total_path;
}

/* a 0-key SEMI/ANTI dimension with no ON clause is a 1-bit existence gate, not a Cartesian cross */
static inline bool
existence_dim(const SiftAggJoinDim *d)
{
	return d->nkeys == 0 && d->on == NIL && (d->mode == SAGG_J_SEMI_EQUI || d->mode == SAGG_J_ANTI_EQUI);
}

/* the load of the dimension read with path at the price read: its rows put in the table, and the crossing of every fact row with them when it has no key */
static Cost
load_at(const SiftAggJoinShape *sh, const SiftAggJoinDim *d, const Path *path, Cost read)
{
	const bool	exist = existence_dim(d);
	const Cost	cross = d->nkeys == 0 && !exist ? sh->fact->rows * path->rows * cpu_operator_cost * 2.0 : 0;
	const double load_rows = exist ? Min(path->rows, 1.0) : path->rows;

	return read + load_rows * cpu_operator_cost * 2.0 + cross;
}

static Cost
sift_agg_join_dim_load(PlannerInfo *root, const SiftAggJoinShape *sh, const SiftAggJoinDim *d, const Path *path)
{
	return load_at(sh, d, path, sift_agg_dim_cost(root, path, sh->fact));
}

static Cost
choice_load(PlannerInfo *root, const SiftAggJoinShape *sh, const SiftAggJoinDim *d, const Path *path, bool rows)
{
	return load_at(sh, d, path, rows ? path->total_cost : sift_agg_read_cost(root, path, sh->fact));
}

/* a pair the conditions of a dimension check: its tuple is built (sift_agg_resid_filter), then its ON and the statement's conditions run on it */
static Cost
check_cost(PlannerInfo *root, const SiftAggJoinShape *sh, int d)
{
	QualCost	on, resid;

	cost_qual_eval(&on, sh->dim[d].on, root);
	cost_qual_eval(&resid, sh->resid, root);
	return cpu_tuple_cost + on.per_tuple + resid.per_tuple;
}

Cost
sift_agg_join_dim_lookup_cost(PlannerInfo *root, const SiftAggJoinShape *sh, const RelOptInfo *input_rel, int d, Cost *startup)
{
	const double kept = sh->elem != NULL && !sh->semi ? input_rel->rows / Max(sh->elem->tuples, 1.0) : input_rel->rows;
	const bool	exist = existence_dim(&sh->dim[d]);
	const double probes = sift_star_only_marks(sh->dim[d].mode) ? sh->fact->rows : kept;
	const double pairs = sh->dim[d].nkeys == 0 ? (exist ? probes : sh->fact->rows * sh->dim[d].path->rows) : sift_agg_join_key_pairs(root, sh, probes);
	Cost		total;

	*startup = sift_agg_dim_cost(root, sh->dim[d].path, sh->fact);
	total = sift_agg_join_dim_load(root, sh, &sh->dim[d], sh->dim[d].path) + (exist ? 0.0 : probes * cpu_operator_cost);
	if (sh->dim[d].on != NIL || sh->resid != NIL || sh->splits != NIL)
		total += pairs * check_cost(root, sh, d);
	return total;
}

Cost
sift_agg_join_lookup_cost(PlannerInfo *root, const SiftAggJoinShape *sh, const RelOptInfo *input_rel, Cost *startup)
{
	Cost		total = 0;

	*startup = 0;
	for (int d = 0; d < sh->nd; d++)
	{
		Cost		ds;

		total += sift_agg_join_dim_lookup_cost(root, sh, input_rel, d, &ds);
		*startup += ds;
	}
	return total;
}

/*
 * the plan of the join of dimensions e and d that loads for less than the two (the keys of the rows of one drive an index of the other, or no fact row is crossed with a table), or, of
 * an e reached through d alone, the one that fits the share of work_mem where the two do not; NULL for none
 */
static Path *
cheaper_join(PlannerInfo *root, const SiftAggJoinShape *sh, const SiftAggJoinDim *e, const SiftAggJoinDim *d, bool rows)
{
	RelOptInfo *rel = find_join_rel(root, bms_union(e->rels, d->rels));
	const bool	fit = !reached_through(e, d) || (sift_agg_dim_rel_ok(root, e->rel, sh->nd) && sift_agg_dim_rel_ok(root, d->rel, sh->nd));
	Path	   *best = NULL;
	Cost		cost = choice_load(root, sh, e, read_path(e), rows) + choice_load(root, sh, d, read_path(d), rows);
	Cost		pg_best = -1;

	if (rel == NULL || rel->lateral_relids != NULL || !sift_agg_dim_rel_readable(root, rel))
		return NULL;
	foreach_ptr(Path, p, rel->pathlist)
		if (p->param_info == NULL)
		{
			const Cost	pg_price = choice_load(root, sh, d, p, rows);

			if (pg_best < 0 || pg_price < pg_best)
				pg_best = pg_price;
		}
	foreach_ptr(Path, p, sift_agg_dim_join_paths(root, rel, read_path(e), read_path(d), !scoping_dim(e)))
	{
		const Cost	price = choice_load(root, sh, d, p, rows);

		if (pg_best >= 0 && IsA(p, NestPath) && !list_member_ptr(rel->pathlist, p) &&
			price > pg_best)
			continue;
		if (price < cost || (!fit && best == NULL))
		{
			best = p;
			cost = price;
		}
	}
	return best;
}

static bool
unplaced_fact_join(PlannerInfo *root, const SiftAggJoinShape *sh, const SiftAggJoinDim *e)
{
	Relids		base;

	if (e->nkeys > 0 || bms_membership(e->rels) != BMS_SINGLETON)
		return false;
	base = bms_make_singleton(sh->fact->relid);
	if (sh->elem != NULL)
		base = bms_add_member(base, sh->elem->relid);
	return joined_to(root, bms_singleton_member(e->rels), base);
}

/* joins one dimension not yet joined to the one it is chained to; false when none is */
static bool
chain_one(PlannerInfo *root, SiftAggJoinShape *sh, bool *joined, bool rows, bool has_raising)
{
	for (int e = 0; e < sh->nd; e++)
		for (int d = 0; d < sh->nd && !joined[e]; d++)
		{
			Path	   *path;

			if (d == e || joined[d] || ((has_raising || sh->split_semi) && sh->dim[e].mode == SAGG_J_SEMI_EQUI) ||
				unplaced_fact_join(root, sh, &sh->dim[e]) || !(chainable_dim(&sh->dim[e]) || scoping_dim(&sh->dim[e])) ||
				!(chainable_dim(&sh->dim[d]) || (scoping_dim(&sh->dim[e]) && scoping_dim(&sh->dim[d]))) ||
				sh->dim[d].nkeys == 0 || !keys_within(&sh->dim[e], &sh->dim[d]) ||
				(path = cheaper_join(root, sh, &sh->dim[e], &sh->dim[d], rows)) == NULL)
				continue;
			if (!scoping_dim(&sh->dim[e]))
				sh->dim[d].key_relid = 0;
			sh->dim[d].rels = path->parent->relids;
			sh->dim[d].rel = path->parent;
			sh->dim[d].path = path;
			joined[e] = true;
			return true;
		}
	return false;
}

void
sift_agg_join_chain_dims(PlannerInfo *root, SiftAggJoinShape *sh, bool rows)
{
	bool		joined[SIFT_STAR_MAX_DIMS] = {0};
	bool		has_raising = false;
	int			n = 0;

	for (int r = 0; r < sh->nd && !has_raising; r++)
		has_raising = sift_agg_join_dim_quals_raise(root, sh->dim[r].rels);
	while (chain_one(root, sh, joined, rows, has_raising))
		;
	for (int i = 0; i < sh->nd; i++)
		if (!joined[i])
			sh->dim[n++] = sh->dim[i];
	sh->nd = n;
}

/* key k of the dimension reads the element of the lateral relation */
static bool
elem_key(PlannerInfo *root, const SiftAggJoinShape *sh, const SiftAggJoinDim *d, int k)
{
	return bms_is_member(sh->elem->relid, pull_varnos(root, unconstify(Node *, d->probe[k])));
}

/* key k of the dimension as the condition of its pairs it is */
static RestrictInfo *
key_condition(PlannerInfo *root, SiftAggJoinDim *d, int k)
{
	Expr	   *e = make_opclause(d->kopno[k], BOOLOID, false, (Expr *) copyObject(d->probe[k]), (Expr *) copyObject(d->kexpr[k] != NULL ? d->kexpr[k] : (const Node *) d->key[k]),
								  InvalidOid, d->kcoll[k]);

	fix_opfuncids((Node *) e);
	if (d->null_safe[k])
	{
		NodeSetTag(e, T_DistinctExpr);
		e = (Expr *) makeBoolExpr(NOT_EXPR, list_make1(e), -1);
	}
	return make_simple_restrictinfo(root, e);
}

/*
 * True iff d has a non-element join/residual condition that can drop a row
 * before the element relation is evaluated (e.g. d.score > f.id).
 */
static bool
has_non_elem_dim_qual(PlannerInfo *root, const SiftAggJoinShape *sh, const SiftAggJoinDim *d)
{
	Relids		elem = bms_make_singleton(sh->elem->relid);
	List	   *lists[2] = {d->on, sh->resid};

	for (int j = 0; j < 2; j++)
		foreach_node(RestrictInfo, ri, lists[j])
		{
			Relids		vars = pull_varnos(root, (Node *) ri->clause);

			if (bms_overlap(vars, d->rels) && !bms_overlap(vars, elem))
				return true;
		}
	return false;
}

/*
 * Demote element keys of an INNER dimension only when it is non-lateral, the
 * element relation can raise, and a non-element condition on the dimension
 * could drop rows before the element scan runs. Otherwise keeping all keys in
 * the hash table preserves the multi-key hash probe without expand().
 */
static bool
elem_keys_must_follow(PlannerInfo *root, const SiftAggJoinShape *sh, const SiftAggJoinDim *d, bool elem_raises)
{
	return d->mode == SAGG_J_INNER_EQUI && !d->lateral && elem_raises &&
		has_non_elem_dim_qual(root, sh, d);
}

void
sift_agg_join_elem_keys_late(PlannerInfo *root, SiftAggJoinShape *sh)
{
	bool		elem_raises;

	if (sh->elem == NULL || sh->semi)
		return;
	elem_raises = sift_agg_join_rel_raises(root, sh->elem, bms_make_singleton(sh->elem->relid));
	for (int i = 0; i < sh->nd; i++)
	{
		SiftAggJoinDim *d = &sh->dim[i];
		int			n = 0;

		if (!elem_keys_must_follow(root, sh, d, elem_raises))
			continue;
		for (int k = 0; k < d->nkeys; k++)
			n += !elem_key(root, sh, d, k);
		if (n == 0 || n == d->nkeys)
			continue;
		n = 0;
		for (int k = 0; k < d->nkeys; k++)
		{
			if (elem_key(root, sh, d, k))
			{
				RestrictInfo *ri = key_condition(root, d, k);

				sh->resid = lappend(sh->resid, ri);
				sh->elem_resid = lappend(sh->elem_resid, ri);
				continue;
			}
			d->probe[n] = d->probe[k];
			d->kexpr[n] = d->kexpr[k];
			d->kcoll[n] = d->kcoll[k];
			d->kopno[n] = d->kopno[k];
			d->null_safe[n] = d->null_safe[k];
			d->key[n++] = d->key[k];
		}
		d->nkeys = n;
	}
}

bool
sift_agg_join_demotes_lateral_fact(PlannerInfo *root, Relids base, const RelOptInfo *fact)
{
	int			o = -1;

	if (!root->hasLateralRTEs)
		return false;
	while ((o = bms_next_member(base, o)) >= 0)
	{
		RelOptInfo *other = root->simple_rel_array[o];
		const RangeTblEntry *rte;
		int			r = -1;

		if (other == NULL || other == fact || other->tuples <= fact->tuples * 4.0)
			continue;
		rte = planner_rt_fetch(other->relid, root);
		if (rte->rtekind != RTE_RELATION || !sift_agg_rel_scannable(rte->relid))
			continue;
		while ((r = bms_next_member(base, r)) >= 0)
		{
			RelOptInfo *elem = root->simple_rel_array[r];
			SiftAggElemRte dummy;
			const FuncExpr *fn;

			if (elem != NULL && elem != other &&
				(sift_agg_unnest_rte_joined(root, other, elem, &dummy) ||
				 sift_agg_series_rte(root, other, elem, &fn)))
				return true;
		}
	}
	return false;
}

/* a dimension of the best K rows keeps or drops a fact row and never repeats it */
static bool
rows_dim_ok(PlannerInfo *root, const SiftAggJoinDim *d)
{
	return sift_star_filters(d->mode) ||
		((d->mode == SAGG_J_INNER_EQUI || d->mode == SAGG_J_LEFT_EQUI) && d->key_relid != 0 && d->on == NIL && sift_agg_join_unique_on_keys(root, d));
}

/* the best K rows of the join are fact rows its dimensions keep, each at most once, with no condition on the pairs */
bool
sift_agg_join_rows_shape_ok(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	for (int i = 0; i < sh->nd; i++)
		if (!rows_dim_ok(root, &sh->dim[i]))
			return false;
	return sh->resid == NIL;
}

bool
sift_agg_join_outer_covered_ok(const SiftAggJoinShape *sh)
{
	if (sh->outer_covered && (sh->splits != NIL || sh->test_dims != NIL)) return false;
	foreach_ptr(SiftAggExistsTestDim, td, sh->test_dims)
		if (td->outer_covered && sh->splits != NIL) return false;
	return true;
}
