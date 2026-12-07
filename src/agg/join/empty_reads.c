/*
 * agg/join/empty_reads.c - analyzes what PostgreSQL's retained paths read of the fact table (or evaluate join probes on) when an inner or semi dimension has no rows.
 */
#include "postgres.h"

#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"

#include "agg/agg.h"
#include "agg/join/pairs.h"
#include "agg/plan/unnest.h"
#include "agg/safety.h"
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
		if (!sift_agg_join_has_custom_path(p))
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
		if (!sift_agg_join_has_custom_path(p) && (part == NULL || compare_fractional_path_costs(p, part, fraction) < 0))
			part = p;
	return list_concat(list_make3(total, startup, part), sorted);
}

/* the plain scan of the fact table in the order of the table, its quals tested on each row, which a hash join reads up to the first row they keep */
static bool
fact_seq_scan(const Path *p, Index fact)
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
join_outer_keys_non_null(PlannerInfo *root, const List *clauses, Relids o_rels)
{
	if (clauses == NIL || !sift_agg_dim_provably_non_empty(root, o_rels, false))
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
			!sift_agg_dim_expr_non_null(root, dim_arg, o_rels))
			return false;
	}
	return true;
}

static int	empty_reads(PlannerInfo *root, Path *p, Index fact, Relids elem_rels, bool for_probe, bool key_raises);

/*
 * When for_probe is false: what PostgreSQL reads of the fact table (baserestrictinfo) when an inner/semi dimension has no row.
 * When for_probe is true: what PostgreSQL evaluates join probes or filters on when a dimension has no row (an unparameterized NestPath never runs Join Filter on an empty inner side).
 */
static int
join_empty_reads(PlannerInfo *root, const JoinPath *jp, Index fact, Relids elem_rels, bool for_probe, bool key_raises)
{
	Relids		outer_rels = sift_agg_join_rels_of(jp->outerjoinpath);
	const bool	outer = bms_is_member(fact, outer_rels);
	Path	   *s = outer ? jp->outerjoinpath : jp->innerjoinpath;
	Path	   *o = outer ? jp->innerjoinpath : jp->outerjoinpath;
	const bool	outer_first = !IsA(jp, HashPath) || sift_agg_join_hash_outer_first((const HashPath *) jp);
	const bool	keeps_o = sift_agg_join_keeps_side(jp->jointype, !outer);
	int			in_s;

	bms_free(outer_rels);
	if (!outer)
	{
		Relids		s_rels = sift_agg_join_rels_of(s);
		const bool	has_fact = bms_is_member(fact, s_rels);

		bms_free(s_rels);
		if (!has_fact)
			return SAGG_EMPTY_UNKNOWN;
	}
	in_s = empty_reads(root, s, fact, elem_rels, for_probe, key_raises);
	if (IsA(jp, NestPath) && outer && elem_rels != NULL)
	{
		Relids		o_rels = sift_agg_join_rels_of(o);
		const bool	is_elem = bms_equal(o_rels, elem_rels);

		bms_free(o_rels);
		if (is_elem)
			return in_s;
	}
	if (for_probe)
	{
		if (IsA(jp, NestPath))
			return same_reads(in_s, (outer && key_raises && o->param_info != NULL && agg_rinfos_may_raise(o->param_info->ppi_clauses)) ? SAGG_EMPTY_ALL : SAGG_EMPTY_NONE);
		if (IsA(jp, HashPath))
			return same_reads(in_s, (sift_agg_join_keeps_side(jp->jointype, outer) || (!outer && (sift_agg_join_keeps_side(jp->jointype, false) || !outer_first))) && key_raises ? SAGG_EMPTY_ALL : SAGG_EMPTY_NONE);
		return same_reads(in_s, key_raises && ((outer && sift_agg_join_merge_sorts_outer((const MergePath *) jp)) ||
											   (!outer && sift_agg_join_keeps_side(jp->jointype, false) && ((const MergePath *) jp)->innersortkeys != NIL)) ? SAGG_EMPTY_ALL : SAGG_EMPTY_NONE);
	}
	if (keeps_o && in_s != EMPTY_NEVER && in_s != SAGG_EMPTY_ALL)
		return SAGG_EMPTY_UNKNOWN;
	if (sift_agg_join_keeps_side(jp->jointype, outer))
		return in_s;
	{
		Relids		o_rels = sift_agg_join_rels_of(o);
		const bool	non_empty = o->param_info == NULL && sift_agg_join_dim_provably_non_empty(root, jp, o_rels);
		const bool	any_row = !non_empty && !outer && outer_first && o->param_info == NULL &&
			sift_agg_dim_provably_non_empty(root, o_rels, true);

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
			return ok ? same_reads(in_s, SAGG_EMPTY_ALL) : SAGG_EMPTY_UNKNOWN;
		}
		bms_free(o_rels);
	}
	if (outer && outer_first)
		return same_reads(in_s, IsA(jp, NestPath) || (IsA(jp, MergePath) && sift_agg_join_merge_sorts_outer((const MergePath *) jp)) ? SAGG_EMPTY_ALL :
						  fact_seq_scan(s, fact) ? SAGG_EMPTY_FIRST : SAGG_EMPTY_UNKNOWN);
	if (outer_first || outer)
		return same_reads(in_s, SAGG_EMPTY_NONE);
	return same_reads(in_s, SAGG_EMPTY_ALL);
}

/* what a path of PostgreSQL reads of the fact table when a dimension of an inner join in it has no row */
static int
empty_reads(PlannerInfo *root, Path *p, Index fact, Relids elem_rels, bool for_probe, bool key_raises)
{
	Path	   *in = sift_agg_join_whole_input(p);
	int			reads;

	if (in != NULL)
	{
		reads = empty_reads(root, in, fact, elem_rels, for_probe, key_raises);
		return (IsA(p, GatherPath) || IsA(p, GatherMergePath)) && reads == SAGG_EMPTY_FIRST ? SAGG_EMPTY_UNKNOWN : reads;
	}
	if (IsA(p, NestPath) || IsA(p, HashPath) || IsA(p, MergePath))
		return join_empty_reads(root, (const JoinPath *) p, fact, elem_rels, for_probe, key_raises);
	return sift_agg_join_scan_path(p) ? EMPTY_NEVER : SAGG_EMPTY_UNKNOWN;
}

static SiftAggEmptyReads
empty_reads_of(PlannerInfo *root, const List *paths, Index fact, Relids elem_rels, bool for_probe, bool key_raises)
{
	int			reads = paths == NIL ? SAGG_EMPTY_UNKNOWN : EMPTY_NEVER;

	foreach_ptr(Path, p, paths)
		reads = same_reads(reads, empty_reads(root, p, fact, elem_rels, for_probe, key_raises));
	if (reads == SAGG_EMPTY_FIRST && root->parent_root != NULL && subquery_may_vary_on_rescan(root))
		return SAGG_EMPTY_UNKNOWN;
	return reads == EMPTY_NEVER ? SAGG_EMPTY_NONE : (SiftAggEmptyReads) reads;
}

SiftAggEmptyReads
sift_agg_join_empty_reads(PlannerInfo *root, RelOptInfo *out, Index fact, Relids elem_rels)
{
	return empty_reads_of(root, sift_agg_join_own_paths(root, out), fact, elem_rels, false, false);
}

SiftAggEmptyReads
sift_agg_join_empty_reads_paths(PlannerInfo *root, const List *paths, Path *partial, Index fact, Relids elem_rels)
{
	int			r = empty_reads_of(root, paths, fact, elem_rels, false, false);

	if (partial != NULL)
	{
		int			pr = empty_reads(root, partial, fact, elem_rels, false, false);

		if (pr == SAGG_EMPTY_FIRST)
			pr = SAGG_EMPTY_UNKNOWN;
		else if (pr == EMPTY_NEVER)
			pr = SAGG_EMPTY_NONE;
		r = same_reads(r, pr);
	}
	return (SiftAggEmptyReads) r;
}

SiftAggEmptyReads
sift_agg_join_probe_empty_reads(PlannerInfo *root, RelOptInfo *out, Index fact, Relids elem_rels, bool key_raises)
{
	return empty_reads_of(root, sift_agg_join_own_paths(root, out), fact, elem_rels, true, key_raises);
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
