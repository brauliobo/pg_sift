/*
 * agg/join/plan.h - the joins of a fact table to other relations that the planner of the star join (agg/star/plan.c) and the one of the unnest (agg/unnest/plan.c) leave to PostgreSQL:
 * the relations the fact table's rows are looked up in, that may hold a key more than once or be the result of any plan (a table, a VALUES list, a CTE, a sub-select, a tree of joins), joined by
 * an inner, left, right, full, semi or anti join on equalities whose probing side is a column of the fact table, the element of an unnest or a column of an earlier relation, and the
 * conditions the keys do not say (an inequality, a WHERE over the columns of a left join), which run on the pairs (agg/join/lookup.h).
 *
 * It offers a path only for a statement that needs one of those: the join that agg/star/plan.c takes (the dimensions all inner or left joins on the fact table's columns, no condition but the keys)
 * and the unnest alone are left to their planners, so that the hot paths of the node (one lookup a row, the filter of the keys in the scan) are not touched.
 */
#ifndef SIFT_AGG_JOIN_PLAN_H
#define SIFT_AGG_JOIN_PLAN_H

#include "postgres.h"

#include "nodes/pathnodes.h"

/* charge: what each fact relation's probes are charged for the lookups PostgreSQL guesses (sift_agg_lookup_paths, sift_agg_charge_probes), by relid; cut: sift_agg_join_cut_rels */
/* the same joins for the best k rows of the join in the order of its ORDER BY (agg/plan/topn_rows.c) */
extern void sift_agg_join_rows_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, uint32 k, Relids cut);

/*
 * The paths of the star and of the lookup joins (below) of an aggregate or a DISTINCT over a join; the plans of PostgreSQL that probe a fact relation once a key of a lookup it
 * only guesses, or of a small one on a skewed column, are charged for the keys it passes, once whichever planner found the lookup (sift_agg_lookups_guess, sift_agg_join_skew_keys)
 */
extern void sift_agg_lookup_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs);

extern void sift_agg_join_collect_lateral(PlannerInfo *root, Relids base, bool topk, Relids *lat_fns, Relids *lat_non_subq);
extern bool sift_agg_join_fact_needs_elem(PlannerInfo *root, Relids lat_non_subq, int fact_relid);

#ifdef SIFT_TESTING
extern void sift_agg_join_note_try_fact(void);
extern int64 sift_agg_join_test_try_fact_calls(bool reset);
#endif

#endif							/* SIFT_AGG_JOIN_PLAN_H */
