#ifndef SIFT_AGG_COST_DERIVED_PREAGG_H
#define SIFT_AGG_COST_DERIVED_PREAGG_H

#include "agg/engine.h"

typedef struct SiftDerivedPreaggCost
{
	double		rows;
	double		rank;
	int			cube;			/* 0-based chosen physical cube ordinal (-1: none) */
	int			cube_ordinal;
	double		coverage;
	double		linked_ratio;
	bool		cost_veto;		/* provably exceeds raw budget without leading pruning */
	bool		shape_veto;		/* map candidate refused at plan time for structural shape mismatch */
} SiftDerivedPreaggCost;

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
extern SiftDerivedPreaggCost sift_agg_derived_preagg_cost(Relation heap, Relation index, Relation base, const SiftAggSpec *spec, double groups, double rows, double selectivity);
extern SiftDerivedPreaggCost sift_agg_derived_map_preagg_cost(Relation heap, Relation index, Relation base, const SiftAggSpec *spec, double groups, double rows, double selectivity);
extern SiftDerivedPreaggCost sift_agg_derived_preagg_list_cost(PlannerInfo *root, RelOptInfo *rel, Relation heap, Relation index, Relation base, const SiftAggSpec *spec, double groups, double rows, double selectivity);
extern double sift_agg_derived_preagg_share(Relation heap, Relation index, Relation base);
extern const struct SiftPreaggIndexSpec *sift_agg_derived_preagg_catalog_def(Relation heap, Relation index, Relation base);
extern bool sift_agg_derived_preagg_lookup_ready(Relation heap, Relation index, Relation base, const struct SiftPreaggIndexSpec **def_out);

#endif
