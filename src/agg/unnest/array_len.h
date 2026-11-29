#ifndef SIFT_AGG_UNNEST_ARRAY_LEN_H
#define SIFT_AGG_UNNEST_ARRAY_LEN_H

#include "agg/batch_source.h"
#include "agg/ext.h"

struct AggPlan;

extern Expr *sift_agg_unnest_length_vars(struct AggPlan *p, Expr *qual);
extern SiftVec sift_agg_unnest_cardinality(const SiftArrayLayout *layout, const uint64 *valid, int64 *values);

/* A held INT4 of the array group reads its layout; a separate integer lane has its own leaf. */
static inline bool
sift_agg_unnest_cardinality_input(const SiftAggXElem *e, const SiftAggInCol *c)
{
	return e->fn == SAGG_E_UNNEST && e->group_leaf >= 0 && c->typid == INT4OID && c->attno == SIFT_AGG_JHELD_VATT + e->group_leaf;
}

#endif
