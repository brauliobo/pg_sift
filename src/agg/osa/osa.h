/*
 * agg/osa/osa.h - SAGG_OSA: the ordered-set and hypothetical-set aggregates (WITHIN GROUP) of Sift Aggregate. They run as the other generic aggregates (agg/gen/gen.h) over the sort of their inputs
 * (agg/gen/sort.h): the values of a group reach the aggregate's transition function, which sorts them as it does in nodeAgg, and its final function takes the direct arguments.
 */
#ifndef SIFT_AGG_OSA_OSA_H
#define SIFT_AGG_OSA_OSA_H

#include "agg/gen/gen.h"

/* the shapes of WITHIN GROUP the scan runs: one sort column for mode, percentile_disc and percentile_cont, as many as the call has arguments for a hypothetical-set aggregate */
extern bool sift_agg_osa_eligible(const Aggref *a);

#endif							/* SIFT_AGG_OSA_OSA_H */
