/*
 * agg/group/lock.h - GROUP BY .. LIMIT K with no ORDER BY, HAVING or DISTINCT (SiftAggSpec.lock_k): any K groups with their exact aggregates answer it, when no aggregate may raise
 * for the rows of the other groups (agg_query_aggs_may_raise). The group table takes the first K groups
 * (SiftSaltedHT.lock_at), and from then on a row of another group is dropped before its aggregates are read; when the first key is an integer column the rows are first cut to those whose first key
 * is one of the K groups', by one vector compare of the batch.
 */
#ifndef SIFT_AGG_GROUP_LOCK_H
#define SIFT_AGG_GROUP_LOCK_H

#include "postgres.h"

#include "agg/ht/ht.h"
#include "agg/group/fast.h"

#define SIFT_LOCK_SET_MAX	255

typedef struct SiftLockSet
{
	bool		built;
	bool		usable;			/* the first key of the K groups is a non-NULL integer in at most SIFT_LOCK_SET_MAX values */
	uint8		n;
	int64		v[SIFT_LOCK_SET_MAX];
} SiftLockSet;

#endif							/* SIFT_AGG_GROUP_LOCK_H */
