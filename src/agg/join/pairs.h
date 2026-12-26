/*
 * agg/join/pairs.h - the expressions of a statement over the pairs of a join (agg/pipe.h): its Vars as the columns of the pairs (SiftAggExt.rcol, the columns of the fact table, of the
 * element of its unnest and the payload of its dimensions), each one the virtual attribute 1.. of its place there, which PostgreSQL's evaluator reads from the slot of the column.
 */
#ifndef SIFT_AGG_JOIN_PAIRS_H
#define SIFT_AGG_JOIN_PAIRS_H

#include "postgres.h"

#include "nodes/primnodes.h"

#include "agg/join/shape.h"
#include "agg/plan/int.h"
#include "core/compat.h"

/* e over the columns of the pairs of p->xseed, which gets those it lacks; NULL when a Var of e is none of them, or e holds what the evaluator of the pipe cannot run (a sub-plan, a placeholder
 * that is not its expression) */
extern Node *sift_agg_pair_expr(AggPlan *p, Node *e);

/* The placeholder is its expression in every row: a strict expression of columns of the relations it is evaluated at, all NULL in a row an outer join nulls it in (PostgreSQL wraps the
 * outputs of a sub-select pulled up under grouping sets so) */
extern bool sift_agg_placeholder_is_expr(PlannerInfo *root, PlaceHolderVar *phv);
/*
 * The base relations PostgreSQL's own plan of the stage out (its cheapest path, and under a LIMIT or a fraction of its rows its cheapest to start and its cheapest for the
 * fraction, before a path of sift is added) may not test every row of before a join
 * drops it: one it scans parameterized or as the inner side of a nested loop, a side of a merge join it does not fill, or one below a node not known here; all of them when out has no such path
 */
extern Relids sift_agg_join_cut_rels(PlannerInfo *root, RelOptInfo *out);
/* Retained PG paths of out (cheapest total, plus sorted paths, plus startup/fractional under LIMIT/tuple_fraction) */
extern List *sift_agg_join_own_paths(PlannerInfo *root, RelOptInfo *out);
/* The conditions of the fact table, in the order PostgreSQL's scan of it tests them (SiftAggExt.first_quals; a pseudo-constant beside one that may raise keeps the normal plan) */
extern List *sift_agg_join_first_quals(PlannerInfo *root, const RelOptInfo *fact);

static inline Relids
sift_agg_join_rels_of(const Path *p)
{
	return bms_copy(IS_OTHER_REL(p->parent) ? p->parent->top_parent_relids : p->parent->relids);
}

static inline int
sift_agg_join_type_code(JoinType jt)
{
	switch (jt)
	{
		case JOIN_INNER: return 0;
		case JOIN_LEFT: return 1;
		case JOIN_FULL: return 2;
		case JOIN_RIGHT: return 3;
		case JOIN_SEMI: return 4;
		case JOIN_ANTI: return 5;
#if PG_VERSION_NUM >= 180000
		case JOIN_RIGHT_SEMI: return 6;
#endif
		case JOIN_RIGHT_ANTI: return 7;
		case JOIN_UNIQUE_OUTER: return 8;
		case JOIN_UNIQUE_INNER: return 9;
		default: return (int) jt;
	}
}

static inline bool
sift_agg_join_keeps_side(JoinType jt, bool outer)
{
	return outer ? jt == JOIN_LEFT || jt == JOIN_FULL || jt == JOIN_ANTI : jt == JOIN_RIGHT || jt == JOIN_FULL || jt == JOIN_RIGHT_ANTI;
}

static inline bool
sift_agg_join_hash_outer_first(const HashPath *h)
{
	const JoinType jt = h->jpath.jointype;

	return !sift_agg_join_keeps_side(jt, false) && !h->jpath.path.parallel_aware &&
		(sift_agg_join_keeps_side(jt, true) || h->jpath.outerjoinpath->startup_cost < h->jpath.innerjoinpath->total_cost);
}

static inline bool
sift_agg_join_merge_sorts_outer(const MergePath *m)
{
	return m->outersortkeys != NIL && sift_merge_outer_presorted(m) == 0;
}
/* Fact reads for a star with raising quals, including relations that must be physically empty to skip fact. */
extern SiftAggEmptyReads sift_agg_join_fact_empty_reads(PlannerInfo *root, RelOptInfo *out, Relids cut, const RelOptInfo *fact,
														const struct SiftAggJoinShape *sh, Relids *none_rels, bool *cut_equi_only);
/* A condition of a relation of rels, or what its sub-select, VALUES, function or CTE computes, may raise: the node reads a dimension before the first fact row, where PostgreSQL may never read it */
extern bool sift_agg_join_dim_quals_raise(PlannerInfo *root, Relids rels);
extern bool sift_agg_join_eclasses_raise(PlannerInfo *root, Relids rels);
extern Node *sift_agg_join_fact_probe_quals(const PlannerInfo *root, const SiftAggJoinShape *sh);
extern bool sift_agg_join_dim_raises(PlannerInfo *root, const SiftAggJoinDim *d, Node *pquals);
extern bool sift_agg_join_rel_raises(PlannerInfo *root, const RelOptInfo *rel, Relids rels);
extern bool sift_agg_join_path_always_read_first(PlannerInfo *root, Path *p, Relids dim_rels, bool need_block);
/* Every PG path of out executes the single base relation dim_rels strictly first and in full before any other relation */
extern bool sift_agg_join_dim_always_read(PlannerInfo *root, RelOptInfo *out, Relids dim_rels);
typedef struct SiftAggGuardDim
{
	Relids		rels;
	SiftAggJoinMode mode;
	bool		has_on;
	int			nkeys;
	const Node *keys[SIFT_STAR_MAX_KEYS];
	uint32		null_safe;
} SiftAggGuardDim;
/* Every PG path of out executes dim_rels either first or guarded by the same bitmask of quiet emptying dimensions; sets *guards and *any_row_guards */
extern bool sift_agg_join_dim_guards(PlannerInfo *root, RelOptInfo *out, Relids dim_rels, const SiftAggGuardDim *dims, int nd, int nmain, uint32 *guards, uint32 *any_row_guards);
/* Helpers for path_always_read_first and dim_guard: whole-input unwrapping, nested CustomPath detection, whether a PathTarget or Path subtree may raise, whether root has post-join raising/limit, and whether a SubqueryScanPath is self-blocking */
extern Path *sift_agg_join_whole_input(Path *p);
extern bool sift_agg_join_scan_path(const Path *p);
extern bool sift_agg_join_is_sip_path(const Path *p);
extern bool sift_agg_join_has_custom_path(const Path *p);
extern bool sift_agg_join_path_raises(PlannerInfo *root, const Path *p, const List *joinquals);
extern bool sift_agg_join_need_block(PlannerInfo *root);
extern bool sift_agg_join_whole_input_block(PlannerInfo *root, const Path *p, bool need_block);
extern bool sift_agg_join_subquery_blocking(PlannerInfo *root, const Path *p);

#endif							/* SIFT_AGG_JOIN_PAIRS_H */
