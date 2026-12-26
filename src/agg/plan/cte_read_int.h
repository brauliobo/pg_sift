/*
 * agg/plan/cte_read_int.h - private query/reader inspection helpers shared between cte_read.c and cte_read_eval.c.
 */
#ifndef SIFT_AGG_PLAN_CTE_READ_INT_H
#define SIFT_AGG_PLAN_CTE_READ_INT_H

#include "postgres.h"

#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"

#include "core/subxact.h"

#define RT_WHOLE			1
#define RT_UNCOND			2
#define RT_UNCOND_W			4
#define RT_LOCAL_UNCOND_W	8

#define EC_ALLOW_EXPR_EQ		1
#define EC_LEVEL0_ONLY			2
#define EC_ALLOW_IS_NULL		4
#define EC_ALLOW_NON_HASH_OP	8

typedef enum SiftCteSpineProof
{
	CTE_SPINE_NONEMPTY,
	CTE_SPINE_DISTINCT,
	CTE_SPINE_NONCONSTANT
} SiftCteSpineProof;

/* fn(arg) in a subtransaction, its error dropped: false when it raised, or when no subtransaction can run here (a parallel worker, no transaction) */
extern bool sift_cte_fold_consts(Node *n, Node **out);
extern bool sift_cte_resolve_rte_values_rows(const Query *q, const RangeTblEntry *rte, const List *outer_queries, int depth, List **rows_out);
extern struct HTAB *sift_cte_folded_cache(void);
extern Query *sift_cte_folded_query_cached(struct HTAB *folded_cache, const Query *q);
extern Bitmapset *sift_cte_cols_read(Query *q, Index rti, bool all, const Bitmapset *used, bool *all_out);
extern bool sift_cte_planner_replaces(Node *n, void *cx);
extern bool sift_cte_float_agg_ok(const Aggref *a, Query *q, bool quiet_args);

extern bool sift_cte_quals_ec_safe(Node *quals, uint8 flags);
extern bool sift_cte_window_subquery_props(const Query *q, const Query *f, const List *stack, bool whole, uint8 *rt_flags, int nrtable,
										 struct HTAB *folded_cache, bool *post_join_filter);

extern bool sift_cte_series_nonempty(const Query *q, const List *outer_queries);
extern bool sift_cte_func_series_nonempty(const RangeTblFunction *rtf);

extern void sift_cte_wrap_rte_offset_zero(RangeTblEntry *rte);
extern List *sift_cte_collect_deferred_fences(Query *root, const List *deferred_fence_rtes);
extern void sift_cte_tag_deferred_fences(const List *fences, const Bitmapset *skip);
extern void sift_cte_restore_deferred_fences(const List *fences);
extern Bitmapset *sift_cte_hit_deferred_fences(const PlannedStmt *stmt, int n_fences);
extern void sift_cte_wrap_deferred_fences(const List *fences, const Bitmapset *which);

#endif							/* SIFT_AGG_PLAN_CTE_READ_INT_H */
