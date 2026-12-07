/*
 * agg/plan/cte_read_int.h - private query/reader inspection helpers shared between cte_read.c and cte_read_eval.c.
 */
#ifndef SIFT_AGG_PLAN_CTE_READ_INT_H
#define SIFT_AGG_PLAN_CTE_READ_INT_H

#include "postgres.h"

#include "nodes/parsenodes.h"

static inline bool
sift_cte_kept(const TargetEntry *te, bool all, const Bitmapset *used)
{
	return all || te->ressortgroupref != 0 || bms_is_member(te->resno, used);
}

extern bool sift_cte_fold_consts(Node *n, Node **out);
extern Query *sift_cte_folded_query(const Query *q);
extern Bitmapset *sift_cte_cols_read(Query *q, Index rti, bool all, const Bitmapset *used, bool *all_out);
extern bool sift_cte_union_all(const Node *n);
extern bool sift_cte_col_evaluated(const Query *q, Index rti, AttrNumber col, bool all, const Bitmapset *used);
extern bool sift_cte_planner_replaces(Node *n, void *cx);
extern List *sift_cte_reader_conds(const Query *q);
extern bool sift_cte_conds_on_folded(List *conds, Index rti, const Bitmapset *folded);
extern bool sift_cte_drops_rows(Node *n, const Query *body);
extern bool sift_cte_target_series_nonempty(const Query *q, const List *outer_queries);
extern bool sift_cte_values_query_quiet(const Query *q, const List *outer_queries);

#endif							/* SIFT_AGG_PLAN_CTE_READ_INT_H */
