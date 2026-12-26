#ifndef SIFT_AGG_COST_DERIVED_PREAGG_H
#define SIFT_AGG_COST_DERIVED_PREAGG_H

#include "agg/engine.h"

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
extern double sift_agg_derived_preagg_share(Relation heap, Relation index, Relation base);
extern const struct SiftPreaggIndexSpec *sift_agg_derived_preagg_catalog_def(Relation heap, Relation index, Relation base);

#endif
