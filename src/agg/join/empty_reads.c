/*
 * agg/join/empty_reads.c - analyzes what PostgreSQL's retained paths read of the fact table (or evaluate join probes on) when an inner or semi dimension has no rows.
 */
#include "postgres.h"

#include "catalog/pg_class_d.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parsetree.h"

#include "agg/agg.h"
#include "agg/join/pairs.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/unnest.h"
#include "agg/safety.h"
#include "agg/unique_key.h"
#include "core/compat.h"

#define EMPTY_NEVER ((int) SAGG_EMPTY_UNKNOWN + 1)	/* no join of the path is emptied by a dimension of no row */

/* the reads of the fact table two cases give: one when they agree (or one case cannot happen), else unknown */
static int
same_reads(int a, int b)
{
	return a == EMPTY_NEVER ? b : b == EMPTY_NEVER || a == b ? a : SAGG_EMPTY_UNKNOWN;
}

/*
 * the plans of out PostgreSQL may run (before a path of sift is added): its cheapest, each one in an order (a later ORDER BY may take it over a sort of the cheapest), and under a LIMIT or
 * a fraction of its rows (an EXISTS, a cursor) the cheapest to start and the cheapest for that fraction (get_cheapest_fractional_path); NIL when out has none
 */
List *
sift_agg_join_own_paths(PlannerInfo *root, RelOptInfo *out)
{
	Path	   *total = NULL,
			   *startup = NULL,
			   *part = NULL;
	List	   *sorted = NIL;
	double		fraction = root->tuple_fraction;

	foreach_ptr(Path, p, out->pathlist)
		if (!sift_agg_join_has_opaque_custom_path(p))
		{
			total = total == NULL || compare_path_costs(p, total, TOTAL_COST) < 0 ? p : total;
			startup = startup == NULL || compare_path_costs(p, startup, STARTUP_COST) < 0 ? p : startup;
			if (p->pathkeys != NIL)
				sorted = lappend(sorted, p);
		}
	if (total == NULL || (root->parse->limitCount == NULL && fraction <= 0.0))
		return total == NULL ? NIL : lcons(total, sorted);
	fraction = fraction >= 1.0 && total->rows > 0 ? Min(fraction / total->rows, 1.0) : fraction;
	foreach_ptr(Path, p, out->pathlist)
		if (!sift_agg_join_has_opaque_custom_path(p) && (part == NULL || compare_fractional_path_costs(p, part, fraction) < 0))
			part = p;
	return list_concat(list_make3(total, startup, part), sorted);
}

/* A private hash join beneath Gather can prefetch one qualifying tuple per participant. */
static bool
fact_serial_seq_scan(const Path *p, Index fact)
{
	return IsA(p, Path) && p->pathtype == T_SeqScan && !p->parallel_aware && p->parent->reloptkind == RELOPT_BASEREL && p->parent->relid == fact;
}

typedef struct RescanWalk
{
	PlannerInfo *root;
	int			depth;
} RescanWalk;

/* True if root (or any SubPlan inside it) has top-level PARAM_EXEC or a SubPlan that may vary across rescans. */
static bool
subplan_may_vary_walker(Node *n, RescanWalk *w)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC &&
		(w->depth == 0 || initplan_of(w->root, (const Param *) n) == NULL))
		return true;
	if (IsA(n, SubPlan))
	{
		const SubPlan *sp = (const SubPlan *) n;
		PlannerInfo *sub;
		PlannerInfo *prev = w->root;
		bool		r;

		check_stack_depth();
		if (w->root->glob == NULL || sp->plan_id < 1 || sp->plan_id > list_length(w->root->glob->subroots))
			return true;
		sub = list_nth(w->root->glob->subroots, sp->plan_id - 1);
		if (sub == NULL || sub->parse == NULL || sub->parse->commandType != CMD_SELECT ||
			sub->parse->hasModifyingCTE || sub->parse->rowMarks != NIL ||
			sub->plan_params != NIL ||
			contain_volatile_functions((Node *) sub->parse) ||
			agg_planned_query_has_outer_refs(sub))
			return true;
		w->root = sub;
		w->depth++;
		r = subplan_may_vary_walker((Node *) sub->parse, w) ||
			subplan_may_vary_walker((Node *) sub->init_plans, w);
		w->depth--;
		w->root = prev;
		return r || expression_tree_walker(n, subplan_may_vary_walker, w);
	}
	if (IsA(n, Query))
		return query_tree_walker((Query *) n, subplan_may_vary_walker, w, 0);
	return expression_tree_walker(n, subplan_may_vary_walker, w);
}

/* True if a subquery root may vary across rescans (outer exec params, outer refs, volatile calls, or writable/row-marked enclosing query). */
static bool
subquery_may_vary_on_rescan(PlannerInfo *root)
{
	RescanWalk	w = {root, 0};

	for (const PlannerInfo *r = root; r != NULL; r = r->parent_root)
		if (r->parse == NULL || r->parse->commandType != CMD_SELECT ||
			r->parse->hasModifyingCTE || r->parse->rowMarks != NIL)
			return true;
	return root->plan_params != NIL ||
		agg_planned_query_has_outer_refs(root) ||
		contain_volatile_functions((Node *) root->parse) ||
		subplan_may_vary_walker((Node *) root->parse, &w) ||
		subplan_may_vary_walker((Node *) root->init_plans, &w);
}

static bool
dim_var_not_null(PlannerInfo *root, const Node *expr)
{
	while (IsA(expr, RelabelType))
		expr = (const Node *) ((const RelabelType *) expr)->arg;
	const Var  *v = IsA(expr, Var) ? (const Var *) expr : NULL;
	const RangeTblEntry *rte = v != NULL && v->varlevelsup == 0 ? planner_rt_fetch(v->varno, root) : NULL;

	return rte != NULL && v->varattno > 0 && bms_is_empty(v->varnullingrels) && rte->rtekind == RTE_RELATION &&
		!rte->inh && (rte->relkind == RELKIND_RELATION || rte->relkind == RELKIND_MATVIEW) &&
		sift_agg_att_not_null(rte->relid, v->varattno) && sift_att_notnull_validated(rte->relid, v->varattno);
}

static bool
join_outer_keys_non_null(PlannerInfo *root, const List *clauses, Relids o_rels)
{
	const bool	values_non_null = sift_agg_dim_provably_non_empty(root, o_rels, false);

	if (clauses == NIL)
		return false;
	foreach_node(RestrictInfo, ri, clauses)
	{
		const OpExpr *op = (const OpExpr *) ri->clause;
		const Node *l, *r, *dim_arg = NULL;
		Relids		lv, rv;

		if (!IsA(op, OpExpr) || list_length(op->args) != 2)
			return false;
		l = linitial(op->args);
		r = lsecond(op->args);
		lv = pull_varnos(root, unconstify(Node *, l));
		rv = pull_varnos(root, unconstify(Node *, r));
		if (bms_is_subset(lv, o_rels) && !bms_overlap(rv, o_rels) && (!bms_is_empty(lv) || !bms_is_empty(rv)))
			dim_arg = l;
		else if (bms_is_subset(rv, o_rels) && !bms_overlap(lv, o_rels) && (!bms_is_empty(lv) || !bms_is_empty(rv)))
			dim_arg = r;
		bms_free(lv);
		bms_free(rv);
		if (dim_arg == NULL || agg_planned_expr_may_raise(root, unconstify(Node *, dim_arg)) ||
			!(dim_var_not_null(root, dim_arg) || (values_non_null && sift_agg_dim_expr_non_null(root, dim_arg, o_rels))))
			return false;
	}
	return true;
}

typedef struct EmptyReads
{
	int			reads;
	Relids		none_rels;
	Relids		merge_preserved;
} EmptyReads;

static EmptyReads empty_reads(PlannerInfo *root, Path *p, Index fact, Relids elem_rels, bool for_probe, bool key_raises, bool track_none);

static EmptyReads
same_state(EmptyReads a, int b)
{
	a.reads = same_reads(a.reads, b);
	return a.reads == SAGG_EMPTY_UNKNOWN ? (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL} : a;
}

/*
 * When for_probe is false: what PostgreSQL reads of the fact table (baserestrictinfo) when an inner/semi dimension has no row.
 * When for_probe is true: what PostgreSQL evaluates join probes or filters on when a dimension has no row (an unparameterized NestPath never runs Join Filter on an empty inner side).
 */
static EmptyReads
join_empty_reads(PlannerInfo *root, const JoinPath *jp, Index fact, Relids elem_rels, bool for_probe, bool key_raises, bool track_none)
{
	Relids		outer_rels = sift_agg_join_rels_of(jp->outerjoinpath);
	const bool	outer = bms_is_member(fact, outer_rels);
	Path	   *s = outer ? jp->outerjoinpath : jp->innerjoinpath;
	Path	   *o = outer ? jp->innerjoinpath : jp->outerjoinpath;
	const bool	outer_first = !IsA(jp, HashPath) || sift_agg_join_hash_outer_first((const HashPath *) jp);
	const bool	keeps_o = sift_agg_join_keeps_side(jp->jointype, !outer);
	const bool	keeps_s = sift_agg_join_keeps_side(jp->jointype, outer);
	const bool	preserved_merge = !outer && keeps_o && !keeps_s && IsA(jp, MergePath);
	EmptyReads	in_s;
	int			reads;

	bms_free(outer_rels);
	if (!outer)
	{
		Relids		s_rels = sift_agg_join_rels_of(s);
		const bool	has_fact = bms_is_member(fact, s_rels);

		bms_free(s_rels);
		if (!has_fact)
			return (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL};
	}
	in_s = empty_reads(root, s, fact, elem_rels, for_probe, key_raises, track_none);
	if (IsA(jp, NestPath) && outer && elem_rels != NULL)
	{
		Relids		o_rels = sift_agg_join_rels_of(o);
		const bool	is_elem = bms_equal(o_rels, elem_rels);
		const bool	rescans_probe = for_probe && key_raises && !is_elem && bms_overlap(o_rels, elem_rels);

		bms_free(o_rels);
		if (is_elem)
			return in_s;
		if (rescans_probe)
			return (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL};
	}
	if (for_probe)
	{
		if (!key_raises)
			return same_state(in_s, SAGG_EMPTY_NONE);
		if (IsA(jp, NestPath) && outer)
			return same_state(in_s, o->param_info != NULL && agg_rinfos_may_raise(o->param_info->ppi_clauses) ? SAGG_EMPTY_ALL : SAGG_EMPTY_NONE);
		if (IsA(jp, MergePath))
			return same_state(in_s, ((outer && sift_agg_join_merge_sorts_outer((const MergePath *) jp)) ||
									 (!outer && keeps_s && ((const MergePath *) jp)->innersortkeys != NIL)) ? SAGG_EMPTY_ALL : SAGG_EMPTY_NONE);
		if (IsA(jp, HashPath) && (keeps_s || (!outer && !outer_first)))
			return same_state(in_s, SAGG_EMPTY_ALL);
		if (keeps_o && (IsA(jp, HashPath) || s->param_info == NULL))
		{
			const List *keys = IsA(jp, HashPath) ? ((const HashPath *) jp)->path_hashclauses : jp->joinrestrictinfo;
			Relids		o_rels = sift_agg_join_rels_of(o);
			const bool	keys_non_null = join_outer_keys_non_null(root, keys, o_rels);

			bms_free(o_rels);
			return same_state(in_s, keys_non_null ? SAGG_EMPTY_NONE : SAGG_EMPTY_NULLS);
		}
		return same_state(in_s, SAGG_EMPTY_NONE);
	}
	if (keeps_o && (in_s.none_rels != NULL ||
					(in_s.reads != EMPTY_NEVER && in_s.reads != SAGG_EMPTY_ALL && !(preserved_merge && in_s.merge_preserved != NULL))))
		return (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL};
	if (keeps_s)
		return in_s;
	if (outer && outer_first)
		reads = IsA(jp, NestPath) || (IsA(jp, MergePath) && sift_agg_join_merge_sorts_outer((const MergePath *) jp)) ? SAGG_EMPTY_ALL :
			fact_serial_seq_scan(s, fact) ? SAGG_EMPTY_FIRST : SAGG_EMPTY_UNKNOWN;
	else
		reads = outer_first || outer ? SAGG_EMPTY_NONE : SAGG_EMPTY_ALL;
	{
		Relids		o_rels = sift_agg_join_rels_of(o);
		const bool	non_empty = o->param_info == NULL && sift_agg_join_dim_provably_non_empty(root, jp, o_rels);
		const bool	any_row = !non_empty && !outer && outer_first && o->param_info == NULL &&
			sift_agg_dim_provably_non_empty(root, o_rels, true);

		if (preserved_merge && bms_membership(o_rels) == BMS_SINGLETON)
		{
			const List *clauses = ((const MergePath *) jp)->path_mergeclauses;

			if (clauses == NIL || o->param_info != NULL)
				return bms_free(o_rels), (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL};
			foreach_node(RestrictInfo, ri, jp->joinrestrictinfo)
				if (!RINFO_IS_PUSHED_DOWN(ri, jp->path.parent->relids) && !list_member_ptr(clauses, ri))
					return bms_free(o_rels), (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL};
			if (non_empty)
				return bms_free(o_rels), in_s;
			if (join_outer_keys_non_null(root, clauses, o_rels))
				bms_free(o_rels);
			else
				in_s.merge_preserved = bms_join(in_s.merge_preserved, o_rels);
			return same_state(in_s, SAGG_EMPTY_NONE);
		}
		if (non_empty)
		{
			bms_free(o_rels);
			return in_s;
		}
		if (any_row)
		{
			bool		ok = true;

			if (IsA(jp, MergePath))
				ok = ((const MergePath *) jp)->innersortkeys != NIL &&
					join_outer_keys_non_null(root, ((const MergePath *) jp)->path_mergeclauses, o_rels);
			else if (IsA(jp, HashPath) && !sift_agg_join_keeps_side(jp->jointype, true))
				ok = join_outer_keys_non_null(root, ((const HashPath *) jp)->path_hashclauses, o_rels);
			bms_free(o_rels);
			return ok ? same_state(in_s, SAGG_EMPTY_ALL) : (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL};
		}
		if (bms_membership(o_rels) != BMS_SINGLETON)
		{
			EmptyReads	res = same_state(in_s, reads);

			bms_free(o_rels);
			return res.reads == SAGG_EMPTY_ALL && res.none_rels == NULL ? res : (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL};
		}
		if (!outer && !keeps_o && outer_first && track_none && (IsA(jp, NestPath) || IsA(jp, HashPath)))
		{
			if (o->param_info == NULL)
			{
				in_s.none_rels = bms_join(in_s.none_rels, o_rels);
				return in_s;
			}
			bms_free(o_rels);
			return (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL};
		}
		bms_free(o_rels);
	}
	return same_state(in_s, reads);
}

/* what a path of PostgreSQL reads of the fact table when a dimension of an inner join in it has no row */
static EmptyReads
empty_reads(PlannerInfo *root, Path *p, Index fact, Relids elem_rels, bool for_probe, bool key_raises, bool track_none)
{
	Path	   *in = sift_agg_join_whole_input(p);
	EmptyReads	res;

	if (in != NULL)
	{
		res = empty_reads(root, in, fact, elem_rels, for_probe, key_raises, track_none);
		if ((IsA(p, GatherPath) || IsA(p, GatherMergePath)) && res.reads == SAGG_EMPTY_FIRST)
			return (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL};
		return res;
	}
	if (IsA(p, NestPath) || IsA(p, HashPath) || IsA(p, MergePath))
		return join_empty_reads(root, (const JoinPath *) p, fact, elem_rels, for_probe, key_raises, track_none);
	return (EmptyReads) {sift_agg_join_scan_path(p) ? EMPTY_NEVER : SAGG_EMPTY_UNKNOWN, NULL};
}

static EmptyReads
merge_empty_reads(EmptyReads a, EmptyReads b)
{
	if (!bms_equal(a.merge_preserved, b.merge_preserved) || !bms_equal(a.none_rels, b.none_rels))
		return (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL};
	return same_state(a, b.reads);
}

static SiftAggEmptyReads
empty_reads_of(PlannerInfo *root, const List *paths, const List *partial, Index fact, Relids elem_rels, bool for_probe, bool key_raises, Relids *none_rels_out, Relids *merge_preserved)
{
	const bool	track_none = none_rels_out != NULL;
	EmptyReads	acc = paths == NIL ? (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL} :
		empty_reads(root, linitial(paths), fact, elem_rels, for_probe, key_raises, track_none);
	ListCell   *lc;

	if (track_none)
		*none_rels_out = NULL;
	if (merge_preserved != NULL)
		*merge_preserved = NULL;
	for_each_from(lc, paths, 1)
		acc = merge_empty_reads(acc, empty_reads(root, lfirst(lc), fact, elem_rels, for_probe, key_raises, track_none));
	foreach_ptr(Path, p, partial)
		if (!sift_agg_join_has_opaque_custom_path(p))
		{
			EmptyReads	pr = empty_reads(root, p, fact, elem_rels, for_probe, key_raises, track_none);

			if (pr.reads == SAGG_EMPTY_FIRST)
				pr = (EmptyReads) {SAGG_EMPTY_UNKNOWN, NULL};
			acc = merge_empty_reads(acc, pr);
		}
	if (acc.reads == SAGG_EMPTY_FIRST && root->parent_root != NULL && subquery_may_vary_on_rescan(root))
		return SAGG_EMPTY_UNKNOWN;
	if (acc.reads == EMPTY_NEVER)
		acc.reads = SAGG_EMPTY_NONE;
	if (merge_preserved != NULL && acc.reads == SAGG_EMPTY_NONE)
		*merge_preserved = acc.merge_preserved;
	if (track_none && acc.reads != SAGG_EMPTY_UNKNOWN)
		*none_rels_out = acc.none_rels;
	return (SiftAggEmptyReads) acc.reads;
}

static const List *
empty_reads_partial_paths(const RelOptInfo *out)
{
	return out->consider_parallel && max_parallel_workers_per_gather > 0 ? out->partial_pathlist : NIL;
}

SiftAggEmptyReads
sift_agg_join_empty_reads_dims(PlannerInfo *root, RelOptInfo *out, Index fact, Relids elem_rels, Relids *none_rels_out)
{
	return empty_reads_of(root, sift_agg_join_own_paths(root, out), empty_reads_partial_paths(out), fact, elem_rels, false, false, none_rels_out, NULL);
}

SiftAggEmptyReads
sift_agg_join_empty_reads(PlannerInfo *root, RelOptInfo *out, Index fact, Relids elem_rels)
{
	return sift_agg_join_empty_reads_dims(root, out, fact, elem_rels, NULL);
}

SiftAggEmptyReads
sift_agg_join_empty_reads_paths_dims(PlannerInfo *root, const List *paths, Path *partial, Index fact, Relids elem_rels, Relids *none_rels_out)
{
	return empty_reads_of(root, paths, partial != NULL ? list_make1(partial) : NIL, fact, elem_rels, false, false, none_rels_out, NULL);
}

SiftAggEmptyReads
sift_agg_join_empty_reads_paths(PlannerInfo *root, const List *paths, Path *partial, Index fact, Relids elem_rels)
{
	return sift_agg_join_empty_reads_paths_dims(root, paths, partial, fact, elem_rels, NULL);
}

uint32
sift_agg_join_dim_null_skip_mask(PlannerInfo *root, RelOptInfo *out, const SiftAggJoinShape *sh)
{
	const int	nmain = (sh->semi || sh->test_dims != NIL) ? sh->nmain : sh->nd;
	Relids		preserved;
	uint32		mask = 0;

	(void) empty_reads_of(root, sift_agg_join_own_paths(root, out), empty_reads_partial_paths(out),
						  sh->fact->relid, sh->elem != NULL ? sh->elem->relids : NULL, false, false, NULL, &preserved);
	for (int d = 0; preserved != NULL && d < nmain; d++)
		if (sift_star_preserves_only_dim(sh->dim[d].mode) && bms_is_subset(sh->dim[d].rels, preserved))
			mask |= UINT32_C(1) << d;
	return mask;
}

bool
sift_agg_join_dim_null_skip_supported(const SiftAggJoinShape *sh, uint32 mask)
{
	for (int d = 0; d < sh->nd; d++)
		if ((mask & (UINT32_C(1) << d)) && (sh->dim[d].nkeys == 0 || sh->dim[d].on != NIL))
			return false;
	return true;
}

bool
sift_agg_join_dim_none_mask(const SiftAggJoinShape *sh, Relids none_rels, uint32 *mask_out)
{
	const int	nmain = (sh->semi || sh->test_dims != NIL) ? sh->nmain : sh->nd;
	Relids		covered = NULL;
	uint32		mask = 0;

	*mask_out = 0;
	if (bms_is_empty(none_rels))
		return true;
	for (int d = 0; d < nmain; d++)
	{
		const SiftAggJoinMode mode = sh->dim[d].mode;

		if ((sift_star_emptied_by_dim(mode) || sift_star_preserves_only_dim(mode)) && bms_is_subset(sh->dim[d].rels, none_rels))
		{
			mask |= UINT32_C(1) << d;
			covered = bms_add_members(covered, sh->dim[d].rels);
		}
	}
	if (!bms_equal(covered, none_rels))
		return bms_free(covered), false;
	bms_free(covered);
	*mask_out = mask;
	return true;
}

SiftAggEmptyReads
sift_agg_join_probe_empty_reads(PlannerInfo *root, RelOptInfo *out, Index fact, Relids elem_rels, bool key_raises)
{
	return empty_reads_of(root, sift_agg_join_own_paths(root, out), empty_reads_partial_paths(out), fact, elem_rels, true, key_raises, NULL, NULL);
}

List *
sift_agg_join_first_quals(PlannerInfo *root, const RelOptInfo *fact)
{
	List	   *quals = NIL;

	foreach_node(RestrictInfo, ri, sift_agg_quals_in_order(root, fact->baserestrictinfo))
		quals = lappend(quals, ri->clause);
	fix_opfuncids((Node *) quals);
	return quals;
}

static bool
path_probe_key_first(PlannerInfo *root, const Path *p, Index fact, Relids dim_rels)
{
	const Path *in;

	if (p == NULL || p->param_info != NULL)
		return false;
	if ((in = sift_agg_join_whole_input(unconstify(Path *, p))) != NULL)
		return path_probe_key_first(root, in, fact, dim_rels);
	if (IsA(p, AppendPath) || IsA(p, MergeAppendPath))
	{
		List	   *subs = IsA(p, AppendPath) ? ((const AppendPath *) p)->subpaths : ((const MergeAppendPath *) p)->subpaths;

		if (subs == NIL)
			return false;
		foreach_ptr(Path, sub, subs)
			if (!path_probe_key_first(root, sub, fact, dim_rels))
				return false;
		return true;
	}
	if (IsA(p, NestPath) || IsA(p, HashPath) || IsA(p, MergePath))
	{
		const JoinPath *jp = (const JoinPath *) p;
		Relids		or = sift_agg_join_rels_of(jp->outerjoinpath),
					ir = sift_agg_join_rels_of(jp->innerjoinpath);
		bool		fact_outer = bms_is_member(fact, or) && bms_equal(ir, dim_rels),
					fact_inner = bms_is_member(fact, ir) && bms_equal(or, dim_rels),
					ok = false;

		if (fact_outer || fact_inner)
		{
			Relids		fside = fact_outer ? or : ir;

			if (bms_membership(fside) != BMS_SINGLETON)
				ok = false;
			else if (IsA(p, HashPath))
			{
				const HashPath *hp = (const HashPath *) p;
				const Node *c = hp->path_hashclauses != NIL ? (const Node *) linitial_node(RestrictInfo, hp->path_hashclauses)->clause : NULL;

				ok = jp->outerjoinpath->param_info == NULL && jp->innerjoinpath->param_info == NULL &&
					c != NULL && IsA(c, OpExpr) && agg_planned_expr_may_raise(root, unconstify(Node *, c));
			}
			else if (IsA(p, MergePath))
			{
				const MergePath *mp = (const MergePath *) p;
				const Node *c = mp->path_mergeclauses != NIL ? (const Node *) linitial_node(RestrictInfo, mp->path_mergeclauses)->clause : NULL;

				ok = jp->outerjoinpath->param_info == NULL && jp->innerjoinpath->param_info == NULL &&
					((fact_outer && sift_agg_join_merge_sorts_outer(mp)) || (fact_inner && mp->innersortkeys != NIL)) &&
					c != NULL && IsA(c, OpExpr) && agg_planned_expr_may_raise(root, unconstify(Node *, c));
			}
			else if (fact_outer && jp->outerjoinpath->param_info == NULL)
			{
				const Path *inner = jp->innerjoinpath;

				if (IsA(inner, MemoizePath))
				{
					const MemoizePath *mp = (const MemoizePath *) inner;

					if (mp->param_exprs != NIL && agg_planned_expr_may_raise(root, linitial(mp->param_exprs)))
						inner = mp->subpath;
				}
				if (IsA(inner, IndexPath) && inner->param_info != NULL)
				{
					const IndexPath *ip = (const IndexPath *) inner;
					const IndexClause *ic = ip->indexclauses != NIL ? linitial_node(IndexClause, ip->indexclauses) : NULL;

					ok = ic != NULL && IsA(ic->rinfo->clause, OpExpr) &&
						bms_is_member(fact, ic->rinfo->clause_relids) &&
						agg_planned_qual_may_raise(root, (Node *) ic->rinfo->clause);
				}
				else if (inner->param_info == NULL &&
						 (sift_agg_join_scan_path(inner) ||
						  (IsA(inner, MaterialPath) && sift_agg_join_scan_path(((const MaterialPath *) inner)->subpath))) &&
						 list_length(jp->joinrestrictinfo) == 1)
				{
					const Node *c = (const Node *) linitial_node(RestrictInfo, jp->joinrestrictinfo)->clause;

					ok = IsA(c, OpExpr) && agg_planned_expr_may_raise(root, unconstify(Node *, c));
				}
			}
		}
		else if (jp->outerjoinpath->param_info == NULL && jp->innerjoinpath->param_info == NULL)
		{
			if (bms_is_member(fact, or) && bms_is_subset(dim_rels, or) && !bms_overlap(ir, dim_rels) &&
				(IsA(p, NestPath) || (IsA(p, HashPath) && sift_agg_join_hash_outer_first((const HashPath *) p)) ||
				 (IsA(p, MergePath) && sift_agg_join_merge_sorts_outer((const MergePath *) p))))
				ok = path_probe_key_first(root, jp->outerjoinpath, fact, dim_rels);
			else if (bms_is_member(fact, ir) && bms_is_subset(dim_rels, ir) && !bms_overlap(or, dim_rels) &&
					 IsA(p, HashPath) && !sift_agg_join_hash_outer_first((const HashPath *) p))
				ok = path_probe_key_first(root, jp->innerjoinpath, fact, dim_rels);
		}
		bms_free(or);
		bms_free(ir);
		return ok;
	}
	return false;
}

bool
sift_agg_join_probe_key_first(PlannerInfo *root, RelOptInfo *out, Index fact, Relids dim_rels)
{
	List	   *paths = sift_agg_join_own_paths(root, out);

	if (paths == NIL)
		return false;
	foreach_ptr(Path, p, paths)
		if (sift_agg_join_has_custom_path(p) || !path_probe_key_first(root, p, fact, dim_rels))
			return false;
	if (out != NULL && out->consider_parallel && out->partial_pathlist != NIL)
		foreach_ptr(Path, p, out->partial_pathlist)
			if (!sift_agg_join_has_opaque_custom_path(p) &&
				(sift_agg_join_has_custom_path(p) || !path_probe_key_first(root, p, fact, dim_rels)))
				return false;
	return true;
}

typedef struct CoveredArmCtx { PlannerInfo *root; const CaseExpr *rcx; } CoveredArmCtx;

static bool
uncond_contains_equal(const Node *h, const Node *needle)
{
	if (h == NULL)
		return false;
	if (equal(h, needle))
		return true;
	if (IsA(h, DistinctExpr) || IsA(h, OpExpr) || IsA(h, FuncExpr))
	{
		foreach_ptr(Node, a, IsA(h, FuncExpr) ? ((const FuncExpr *) h)->args : ((const OpExpr *) h)->args)
			if (uncond_contains_equal(a, needle))
				return true;
		return false;
	}
	if (is_notclause(h))
		return uncond_contains_equal((const Node *) get_notclausearg((Expr *) h), needle);
	if (IsA(h, BooleanTest))
		return uncond_contains_equal((const Node *) ((const BooleanTest *) h)->arg, needle);
	if (is_andclause(h) || is_orclause(h))
		return ((const BoolExpr *) h)->args != NIL && uncond_contains_equal(linitial(((const BoolExpr *) h)->args), needle);
	if (IsA(h, RelabelType) || IsA(h, CoerceViaIO))
		return uncond_contains_equal(IsA(h, RelabelType) ? (const Node *) ((const RelabelType *) h)->arg : (const Node *) ((const CoerceViaIO *) h)->arg, needle);
	return false;
}

static bool
arm_case_covered(PlannerInfo *root, const CaseExpr *cx, const CaseExpr *rcx)
{
	ListCell   *cc, *rc;

	if (!sift_agg_is_lateral_arm_case(root, cx) || list_length(cx->args) != list_length(rcx->args) ||
		!equal(linitial_node(CaseWhen, cx->args)->expr, linitial_node(CaseWhen, rcx->args)->expr) ||
		agg_planned_expr_may_raise(root, (Node *) linitial_node(CaseWhen, cx->args)->result))
		return false;
	forboth(cc, cx->args, rc, rcx->args)
		if (foreach_current_index(cc) > 0 && agg_planned_expr_may_raise(root, (Node *) lfirst_node(CaseWhen, cc)->result) &&
			!uncond_contains_equal((const Node *) lfirst_node(CaseWhen, rc)->result, (const Node *) lfirst_node(CaseWhen, cc)->result))
			return false;
	return !agg_planned_expr_may_raise(root, (Node *) cx->defresult) ||
		uncond_contains_equal((const Node *) rcx->defresult, (const Node *) cx->defresult);
}

static Node *
strip_covered_arms_mutator(Node *n, const CoveredArmCtx *ctx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, CaseExpr) && arm_case_covered(ctx->root, (const CaseExpr *) n, ctx->rcx))
	{
		const CaseExpr *cx = (const CaseExpr *) n;
		Param	   *pa = makeNode(Param);

		pa->paramkind = PARAM_EXTERN;
		pa->paramid = 1;
		pa->paramtype = cx->casetype;
		pa->paramtypmod = exprTypmod((const Node *) cx);
		pa->paramcollid = cx->casecollid;
		pa->location = -1;
		return (Node *) pa;
	}
	return expression_tree_mutator(n, strip_covered_arms_mutator, unconstify(CoveredArmCtx *, ctx));
}

bool
sift_agg_join_lateral_arm_post_join_safe(const AggPlan *p, const SiftAggJoinShape *sh)
{
	const Node *rclause = sh->nd == 1 && sh->dim[0].nkeys == 0 && sh->dim[0].on == NIL && list_length(sh->resid) == 1 ?
		(const Node *) linitial_node(RestrictInfo, sh->resid)->clause : NULL;
	const CaseExpr *rcx = rclause != NULL && IsA(rclause, CaseExpr) && sift_agg_is_lateral_arm_case(p->root, (const CaseExpr *) rclause) ?
		(const CaseExpr *) rclause : NULL;
	CoveredArmCtx ctx = {p->root, rcx};

	if (rcx == NULL || agg_planned_expr_may_raise(p->root, (Node *) linitial_node(CaseWhen, rcx->args)->result) ||
		sift_agg_gen_raises(p->spec.gen_written) || sift_agg_gen_raises(p->spec.genref) || p->derive_raises ||
		agg_planned_expr_may_raise(p->root, (Node *) p->spec.filter) || agg_planned_expr_may_raise(p->root, p->root->parse->havingQual))
		return false;
	for (int k = 0; k < p->spec.nderive; k++)
		if (p->spec.derive[k].kind == SVD_ARITH || p->spec.derive[k].kind == SVD_NUM_EXPR)
			return false;
	return !agg_planned_expr_may_raise(p->root, strip_covered_arms_mutator((Node *) p->root->parse->targetList, &ctx));
}
