#ifndef SIFT_AGG_STAR_COST_H
#define SIFT_AGG_STAR_COST_H

#include "agg/star/run.h"

#define STAR_MAX_PARTS	(1 << 16)

extern double sift_agg_star_spill_reads(const SiftStarShape *sh, double rows, double strings, double bytes, uint32 maxparts, double *passes);
extern Cost sift_agg_star_pass_cost(const SiftAggExt *x, List *children, Cost scan, double *passes);

#endif
