/*
 * agg/star/intersect.h - multi-column key-tuple intersection across strict fact-filtering dimensions
 * of a star join before per-column zone/scan-key projection (agg/star/run.h).
 */
#ifndef SIFT_AGG_STAR_INTERSECT_H
#define SIFT_AGG_STAR_INTERSECT_H

#include "postgres.h"

#include "agg/ext.h"
#include "agg/join/found.h"
#include "agg/star/star.h"

typedef struct SiftStarIntersectIn
{
	const SiftAggExt *x;
	const SiftStarDim *dim;
	const bool *have;
	const bool *pushes;			/* filters_fact(r, d) */
	SiftAggFound *const *found;
	uint64		budget;			/* total lookup memory budget (hash_mem / 2) */
} SiftStarIntersectIn;

/* True when two or more eligible strict dimensions have an empty key-tuple intersection. */
extern bool sift_star_intersect_empty(const SiftStarIntersectIn *in);

/* Collect per-column pushes for src, intersecting complete key tuples across eligible dimensions first. */
extern int	sift_star_intersect_pushes(const SiftStarIntersectIn *in, SiftAggSrc src, bool fit, int *slot,
									   const SiftAggXDim **xdim, const SiftStarDim **dim, int *key, SiftStarPush *push);

#endif							/* SIFT_AGG_STAR_INTERSECT_H */
