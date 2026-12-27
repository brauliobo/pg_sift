#ifndef SIFT_AGG_COST_FFI_H
#define SIFT_AGG_COST_FFI_H

#include "postgres.h"
#include "core/host.h"
#include "core/granule_rows.h"
#include "nodes/nodes.h"
#include "agg/engine.h"
#include "agg/cost/card_est.h"

/* the operators the scan spends before its first row: the source opened and its first unit decoded (0.1 ms measured warm), and for each partition it reads, the open of its own index (40 us) */
#define SIFT_OPEN_OPS			40000.0

typedef struct SiftCostInputs
{
	double		g_eff;			/* granules left by the zone maps and the primary index */
	double		b_dec;			/* bytes decoded from the columns the query reads, over those granules */
	double		b_io;			/* bytes those columns take in storage over the same granules: what a page read costs (b_dec when nothing is stored smaller) */
	double		n_groups;		/* output groups (estimate_num_groups), >= 1 */
	double		f_join;			/* fanout of the star-schema lookups, >= 1 (1: one table) */
	double		r_bw_cpu;		/* cpu_operator_costs per 64 bytes decoded (12: about 2.7 GB/s, what a warm scan of a column of numbers measures) */
	double		f_cold;			/* share of those bytes that is not in shared buffers or the cache of the operating system, and costs a page read */
	double		n_ship;			/* records the workers hand to the merge when they ship more than the groups (a count(DISTINCT) ships its values), else 0 */
	Cost		qual_row;		/* what the tests of a row decoded cost beyond its decode: the quals PostgreSQL's executor runs (agg/qual/ffi.h), the search of an IN list */
} SiftCostInputs;

#define SIFT_COST_R_BW_CPU		12.0

/* The share of the pages of a relation that is neither in shared buffers nor in the cache of the operating system (effective_cache_size): what f_cold is for a scan of it */
extern double sift_agg_cold_share(double pages);

/* The operators (cpu_operator_cost units) the scan spends decoding the bytes and aggregating the rows, before the page reads and the lookups */
extern void sift_agg_estimate_cost(const SiftCostInputs *in, double selectivity, bool is_preagg, bool is_streaming,
								   double fixed_cost, int n_workers, Cost *startup_out, Cost *total_out);

/*
 * The number of workers (0: serial) that prices lowest, at most max_workers; startup and total are those of the choice.
 * fixed_cost is what the scan pays before its first row and no worker shortens: the open of its indexes, the plans and the lookup tables of its joins.
 */
extern int	sift_agg_choose_workers(const SiftCostInputs *in, double selectivity, bool is_preagg, bool is_streaming,
									double fixed_cost, int max_workers, Cost *startup_out, Cost *total_out);

struct SiftPreaggIndexSpec;

extern bool sift_agg_range_join_periods(PlannerInfo *root, RelOptInfo *rel,
										const SiftAggSpec *spec,
										AttrNumber *att_out,
										double (*cb)(double lo, double hi, void *ctx),
										void *ctx,
										double *window_days_out,
										double *cb_sum_out);
extern bool sift_agg_spec_range_days(PlannerInfo *root, RelOptInfo *rel, Relation heap, Relation index, const SiftAggSpec *spec, double *full_days, double *window_days, double *span_days);
extern bool sift_preagg_plan_is_month_only(const struct SiftPreaggIndexSpec *definition);
extern const struct SiftPreaggIndexSpec *sift_agg_derived_preagg_catalog_def(Relation heap, Relation index, Relation base);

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

#endif
