#ifndef SIFT_AGG_INDEX_ADVICE_H
#define SIFT_AGG_INDEX_ADVICE_H

#include "agg/engine.h"

struct AggPlan;
extern void sift_agg_proj_index_advice(PlannerInfo *root, RelOptInfo *rel, Oid table);
extern void sift_agg_scope_index_advice(const struct AggPlan *p, RelOptInfo *dim, AttrNumber fact, AttrNumber member);
extern char *sift_agg_index_advice(Relation base, const SiftAggSpec *spec);

#endif
