/*
 * agg/cost/cost.h - the price of a Sift Aggregate scan for the planner, for a sift_col index and a sift_table alike. The constants are the planner's own (seq_page_cost, cpu_tuple_cost); no setting is
 * added.
 *
 * A sift_table has no statistics of its own, so the granules its quals leave come from the statistics of PostgreSQL (agg/cost/card.h): the bytes of the columns the statement reads are decoded for the rows
 * of those granules, and the price is that of the aggregate scan of a sift_col (agg/cost/model.h), with the open of the table before the first row. The rows its store keeps as rows
 * (SiftStoreStats.row_frac: the write buffers of Format 1) have no zones: each is decoded and vetted whatever the quals leave.
 */
#ifndef SIFT_AGG_COST_COST_H
#define SIFT_AGG_COST_COST_H

#include "postgres.h"

#include "agg/cost/card_est.h"
#include "agg/engine.h"

typedef struct SiftAggCostIn
{
	Cost		open;
	Cost		qual_row;
	double		tuples;			/* the rows of the relation */
	double		rows;			/* the rows that pass its quals */
	double		pages;			/* of the relation */
	double		f_prune;		/* the share of the granules the quals leave */
	double		row_frac;		/* the share of the rows kept as rows (write buffers): each is decoded and vetted, whatever the quals leave */
	double		groups;
	double		f_join;			/* star-join fanout (>= 1.0; 0 treated as 1.0) */
	int			ncols_read;		/* the attributes of the host the statement reads: keys, aggregate arguments, quals */
	int			natts;			/* the attributes of the relation, which its pages hold alike */
} SiftAggCostIn;

extern double sift_agg_key_pg_ndv(Oid relid, bool is_table, int attno, double rows);

extern double sift_agg_range_prune(Oid indexoid, const List *quals);
extern double sift_agg_range_join_prune(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftAggSpec *spec, const SiftCardStatsView *view, double granules);
extern Cost sift_agg_open_cost(PlannerInfo *root, const RelOptInfo *rel, const SiftAggSpec *spec, Oid relid, bool is_table);
extern void sift_agg_scan_cost(const SiftAggCostIn *in, Cost *startup, Cost *total);
/* Prices Sift Aggregate from a covering SIFT_PROJ_AGG projection (plus any unsealed L0/base delta rows); false when none covers the query */
extern bool sift_agg_proj_plan_price(const SiftStoreOps *ops, Oid relid, bool is_table, const SiftAggSpec *spec, double groups, char *name_out, Cost *startup, Cost *total, double *eff_rows);
/* What the OFFSET adds to the heap of the best k of n rows that come in no order, over the heap of the page rows it gives: the rows that enter the heap and come out of it in order
 * (a page is priced by the scan's own terms) */
extern Cost sift_agg_topk_offset_cost(double n, double k, double page);

/* per row that reaches the aggregates (of the relation, or of its join), what folding it costs beyond the counts and sums of the kernels: the transition function of each generic aggregate,
 * and the distinct values; the same whichever relation the scan reads */
extern Cost sift_agg_aggs_row_cost(PlannerInfo *root, const SiftAggSpec *spec);
extern Cost sift_agg_distinct_sort_cost(PlannerInfo *root, double group_rows);
extern void sift_agg_price_distinct_sorts(PlannerInfo *root, RelOptInfo *out);
extern Cost sift_agg_two_shared_savings(const List *arm_paths);

/* The number of attributes of the host the spec reads: the keys, the arguments of the aggregates, the columns of the FILTER clauses and of the quals */
extern int	sift_agg_spec_ncols_read(const SiftAggSpec *spec);

/* The selectivity of conditions a scan prices: the planner's own for a RestrictInfo it estimated, the scan's own estimate for any other (qual_selectivity_estimated counts those) */
extern Selectivity sift_agg_quals_sel(PlannerInfo *root, List *quals, int var_relid);

#endif							/* SIFT_AGG_COST_COST_H */
