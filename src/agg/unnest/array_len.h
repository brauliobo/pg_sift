#ifndef SIFT_AGG_UNNEST_ARRAY_LEN_H
#define SIFT_AGG_UNNEST_ARRAY_LEN_H

#include "agg/batch_source.h"
#include "agg/ext.h"

struct V6Plan;

extern Expr *sift_v6_unnest_length_vars(struct V6Plan *p, Expr *qual);
extern SiftVec sift_v6_unnest_cardinality(const SiftArrayLayout *layout, const uint64 *valid, int64 *values);

/* A held INT4 of the array group reads its layout; a separate integer lane has its own leaf. */
static inline bool
sift_v6_unnest_cardinality_input(const SiftV6XElem *e, const SiftV6InCol *c)
{
	return e->fn == SV6E_UNNEST && e->group_leaf >= 0 && c->typid == INT4OID && c->attno == SIFT_AGG_JHELD_VATT + e->group_leaf;
}

#endif
