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
/* A placeholder other than a strict expression in a condition of the join of base: the keys and conditions of the pairs read columns */
extern bool sift_agg_join_placeholder_in_quals(PlannerInfo *root, Relids base);
/* The conditions of the join of sh the pairs run (its residual quals, the CASE of each split over the flags of its tests, the ON clause of each dimension) into p->xseed; false when one
 * reads what the pairs do not carry */
extern bool sift_agg_join_seed_resid(AggPlan *p, const SiftAggJoinShape *sh);
/* The Ext of p for the join of sh (seed.c): the unnest of the join, or the tests of the elements of the arrays of its rows, and its dimensions; false when a key is not one the pipe probes */
extern bool sift_agg_join_seed_dims(AggPlan *p, const SiftAggJoinShape *sh, GroupPathExtraData *extra, bool allow_tests);
/*
 * The join of sh keeps no condition that may raise where PostgreSQL may compute it for rows other than the pairs (an equality it hashes or merges by, an Index Cond), nor a key, ON clause
 * or condition that may raise beside a join of another dimension that drops fact rows or whose key or ON clause may raise too, which PostgreSQL may run before or after it, nor a condition
 * of the fact table that may raise where PostgreSQL's plan does not test every fact row (sift_agg_join_fact_empty_reads over cut), nor a key computed from the columns of a dimension that
 * may raise; else the refusal of p
 */
extern bool sift_agg_join_raise_order_ok(AggPlan *p, const SiftAggJoinShape *sh, Relids cut);
/*
 * The base relations PostgreSQL's own plan of the stage out (its cheapest path, and under a LIMIT or a fraction of its rows its cheapest to start and its cheapest for the
 * fraction, before a path of sift is added) may not test every row of before a join
 * drops it: one it scans parameterized or as the inner side of a nested loop, a side of a merge join it does not fill, or one below a node not known here; all of them when out has no such path
 */
extern Relids sift_agg_join_cut_rels(PlannerInfo *root, RelOptInfo *out);
/* What PostgreSQL's own plan of out reads of the fact table fact when a dimension of an inner or semi join has no row (SiftAggEmptyReads, unknown for a plan not known here) */
extern SiftAggEmptyReads sift_agg_join_empty_reads(PlannerInfo *root, RelOptInfo *out, Index fact, Relids elem_rels);
extern SiftAggEmptyReads sift_agg_join_empty_reads_dims(PlannerInfo *root, RelOptInfo *out, Index fact, Relids elem_rels, Relids *none_rels_out);
extern SiftAggEmptyReads sift_agg_join_empty_reads_paths_dims(PlannerInfo *root, const List *paths, Path *partial, Index fact, Relids elem_rels, Relids *none_rels_out);
extern bool sift_agg_join_dim_null_skip_supported(const SiftAggJoinShape *sh, uint32 mask);
extern uint32 sift_agg_join_dim_null_skip_mask(PlannerInfo *root, RelOptInfo *out, const SiftAggJoinShape *sh);
extern bool sift_agg_join_dim_none_mask(const SiftAggJoinShape *sh, Relids none_rels, uint32 *mask_out);
/* What PostgreSQL's own plan of out evaluates join probes or filters on when a dimension has no row */
extern SiftAggEmptyReads sift_agg_join_probe_empty_reads(PlannerInfo *root, RelOptInfo *out, Index fact, Relids elem_rels, bool key_raises);
/* True if every candidate PG path of out evaluates dim_rels's raising key equality strictly first, before any other key, filter, or dimension join */
extern bool sift_agg_join_probe_key_first(PlannerInfo *root, RelOptInfo *out, Index fact, Relids dim_rels);
/* True if post-join raising only lives inside lateral-union arm CASE expressions already evaluated in sh->resid */
extern bool sift_agg_join_lateral_arm_post_join_safe(const AggPlan *p, const SiftAggJoinShape *sh);
/* Retained PG paths of out (cheapest total, plus sorted paths, plus startup/fractional under LIMIT/tuple_fraction) */
extern List *sift_agg_join_own_paths(PlannerInfo *root, RelOptInfo *out);
/* The conditions of the fact table, in the order PostgreSQL's scan of it tests them (SiftAggExt.first_quals; a pseudo-constant beside one that may raise keeps the normal plan) */
extern List *sift_agg_join_first_quals(PlannerInfo *root, const RelOptInfo *fact);
/* True if rels is an unfiltered VALUES list (or CTE/subquery over one) guaranteed to produce >= 1 row (with non-NULL join keys when !need_any_row). */
extern bool sift_agg_dim_provably_non_empty(PlannerInfo *root, Relids rels, bool need_any_row);
/* True if expr is guaranteed non-NULL on the guaranteed non-NULL row of a provably non-empty dimension (bare Var of dim_rels, non-NULL Const, ArrayExpr, or json[b]_build_{array,object}). */
extern bool sift_agg_dim_expr_non_null(PlannerInfo *root, const Node *expr, Relids dim_rels);
/* True if equality operator op and its hash/merge support procs are built-in and cannot raise. */
extern bool sift_agg_join_eq_builtin_nonraising(PlannerInfo *root, const RestrictInfo *ri, const OpExpr *op);
/* True if VALUES dim o_rels joined by jp is provably non-empty with bare-Var equi keys and non-empty range bounds. */
extern bool sift_agg_join_dim_provably_non_empty(PlannerInfo *root, const JoinPath *jp, Relids o_rels);
/* True if VALUES dim jd in SiftAggJoinShape is provably non-empty with bare-Var equi keys and non-empty range bounds. */
extern bool sift_agg_shape_dim_provably_non_empty(PlannerInfo *root, const SiftAggJoinDim *jd);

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
extern bool sift_agg_join_memoize_params_may_raise(PlannerInfo *root, const SiftAggJoinShape *sh);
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
extern bool sift_agg_join_shape_dim_guards(PlannerInfo *root, RelOptInfo *out, const SiftAggJoinShape *sh, int d, uint32 *guards, uint32 *any_row_guards);
extern bool sift_agg_join_strict_clauses_cover(PlannerInfo *root, const SiftAggJoinDim *jd, const List *clauses, bool hash);
/* Helpers for path_always_read_first and dim_guard: whole-input unwrapping, nested CustomPath detection, whether a PathTarget or Path subtree may raise, whether root has post-join raising/limit, and whether a SubqueryScanPath is self-blocking */
extern Path *sift_agg_join_whole_input(Path *p);
extern bool sift_agg_join_scan_path(const Path *p);
typedef struct SiftNestOuter
{
	Path	   *path;
	const struct SiftNestOuter *next;
} SiftNestOuter;
extern bool sift_agg_param_scan_covers_sf_rels(PlannerInfo *root, const Path *p, const SiftAggJoinShape *sh,
											   Relids sf_rels, const SiftNestOuter *outers);
extern bool sift_agg_join_is_sip_path(const Path *p);
extern bool sift_agg_join_has_custom_path(const Path *p);
extern bool sift_agg_join_has_opaque_custom_path(const Path *p);
extern bool sift_agg_join_target_raises(PlannerInfo *root, const PathTarget *pt);
extern bool sift_agg_join_path_raises(PlannerInfo *root, const Path *p, const List *joinquals);
extern bool sift_agg_join_search_paths_raise(PlannerInfo *root, Relids join_rels, const Path *outer, const Path *inner, const List *joinquals);
extern bool sift_agg_join_need_block(PlannerInfo *root);
extern bool sift_agg_join_whole_input_block(PlannerInfo *root, const Path *p, bool need_block);
extern bool sift_agg_join_subquery_blocking(PlannerInfo *root, const Path *p);
/* True iff e matches a key column/expr of an index of rel. */
extern bool sift_agg_join_rel_index_key(PlannerInfo *root, RelOptInfo *rel, Node *e);
/* No key, ON clause or condition of the join of a row Top-N may raise: the scan skips the rows of the granules past its bound; else the refusal of p */
extern bool sift_agg_join_rows_quiet(AggPlan *p, const SiftAggJoinShape *sh);
/* A test_dim EXISTS probe whose element cast may raise when reordered past another dropping join or anti-join keeps the normal plan */
extern List *sift_agg_join_guard_paths(PlannerInfo *root, RelOptInfo *out);
extern bool sift_agg_join_prep_test_dim(PlannerInfo *root, RelOptInfo *upper, RelOptInfo *out, SiftAggJoinShape *sh, bool *need_split);
extern bool sift_agg_preserved_exists_reads(AggPlan *p, const SiftAggJoinShape *sh, bool fact_raises);
extern bool sift_agg_join_test_dims_reordered(AggPlan *p, const SiftAggJoinShape *sh);

/* Rust join_order_plan FFI hooks (r3_apc_ffi::plan_core -> sift_planner::join_order_plan) */
extern uint8 sift_rs_join_td_above_empty(uint8 join_kind, bool keeps_td_side, bool keeps_other_side,
										 bool td_outer, bool provably_non_empty, bool hash_outer_first,
										 bool has_single_dim, bool strict_clauses_cover, bool other_dim_non_empty,
										 bool merge_sorts_outer, bool merge_has_innersort_and_clauses,
										 bool *any_row_out);
extern bool sift_rs_join_td_schedule(int nmain, int nt, const uint32 *base_after,
									 const uint32 *pre_masks, const bool *has_post_drop,
									 int *order_out, int *pos_out, int *stages_out, int *min_stage_out);
extern bool sift_rs_join_side_whole(uint8 join_kind, int join_type, bool outer,
									bool merge_sorts_outer, bool merge_has_innersort, bool inner_unique);

#endif							/* SIFT_AGG_JOIN_PAIRS_H */
