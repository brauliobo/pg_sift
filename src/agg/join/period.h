/*
 * agg/join/period.h - a dimension of the join as the periods a point of the fact row is probed in: a range of it that holds the point, or a lower and an upper bound of it the
 * point lies between, whose range the plan of the dimension computes (agg/join/period.c).
 */
#ifndef SIFT_AGG_JOIN_PERIOD_H
#define SIFT_AGG_JOIN_PERIOD_H

#include "agg/join/shape.h"

/* fact.col <@ dim.range or dim.range @> fact.col: the dimension is the periods */
extern bool sift_agg_join_place_period(SiftAggJoinShape *sh, const RestrictInfo *ri);
/* a lower or an upper bound of a column of the fact table by an expression of one dimension, held until every condition is placed */
extern bool sift_agg_join_place_bound(PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri);
/*
 * once every condition is placed: each dimension of a lower and an upper bound of one column is the periods between them, and one with a condition of its ON clause is no periods, which
 * are read with no such condition: its range or bounds are conditions of its pairs. place places a clause left alone as any other condition, and seen preserves joininfo clause order
 */
extern bool sift_agg_join_make_periods(PlannerInfo *root, SiftAggJoinShape *sh, bool (*place) (PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri), const List *seen);

#endif							/* SIFT_AGG_JOIN_PERIOD_H */
