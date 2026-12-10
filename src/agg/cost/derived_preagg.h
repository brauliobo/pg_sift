#ifndef SIFT_AGG_COST_DERIVED_PREAGG_H
#define SIFT_AGG_COST_DERIVED_PREAGG_H

#include "agg/engine.h"

typedef struct SiftDerivedPreaggCost
{
	double		rows;
	double		rank;
} SiftDerivedPreaggCost;

extern SiftDerivedPreaggCost sift_agg_derived_preagg_cost(Relation heap, Relation index, Relation base, const SiftAggSpec *spec, double groups, double rows, double selectivity);

#endif
