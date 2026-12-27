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

extern double sift_agg_range_join_prune(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, const SiftAggSpec *spec, const SiftCardStatsView *view, double granules);
extern Cost sift_agg_open_cost(PlannerInfo *root, const RelOptInfo *rel, const SiftAggSpec *spec, Oid relid, bool is_table);
extern void sift_agg_scan_cost(const SiftAggCostIn *in, Cost *startup, Cost *total);

/* The number of attributes of the host the spec reads: the keys, the arguments of the aggregates, the columns of the FILTER clauses and of the quals */
extern int	sift_agg_spec_ncols_read(const SiftAggSpec *spec);

#endif							/* SIFT_AGG_COST_COST_H */
