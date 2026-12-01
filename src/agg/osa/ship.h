/*
 * agg/osa/ship.h - the inputs of a WITHIN GROUP aggregate of one argument (mode, percentile_disc, percentile_cont) in a parallel run of Sift Aggregate. The state of such an aggregate is every value of its
 * group, which no combine function merges: a participant hands the values of each group over with the record of the group, as (count, value) pairs (a value its mode() count holds once with its count,
 * a value of its sort once for each input), and the owner of the group takes them into its own count or sort, from which the group's answer is made as in one process.
 */
#ifndef SIFT_AGG_OSA_SHIP_H
#define SIFT_AGG_OSA_SHIP_H

#include "agg/gen/gen.h"

/* Whether the scan can hand the inputs of a over between participants */
extern bool sift_agg_osa_shippable(const Aggref *a);
/* The values of every group of ga taken out of its count and its sort, as the pairs of each group; its inputs start over empty */
extern void agg_osa_hold(AggGen *gen, AggGenAgg *ga);
/* The pairs of group sid (held) as bytes of its record */
extern bool agg_osa_put(AggGenAgg *ga, uint32 sid, AggAcc *out, SiftHugeBytes *buf);
/* The pairs of a record into the group of state dst; the tail after them */
extern const char *agg_osa_take(AggGen *gen, AggGenAgg *ga, AggAcc *dst, const char *tail);
/* The held pairs are gone: the records went out */
extern void agg_osa_release(AggGenAgg *ga);

#endif							/* SIFT_AGG_OSA_SHIP_H */
