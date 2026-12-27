/*
 * bm25/pushdown.h - planner side of the filter-mask pushdown (extras
 * item 10): a ranked Sift BM25 Search whose child is a bitmap scan over the other
 * quals of the relation; the executor turns the bitmap into masks the ranker
 * ANDs into its candidates (core/filter.h).
 */
#ifndef SIFT_PUSHDOWN_H
#define SIFT_PUSHDOWN_H

#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"

typedef enum SiftPushdown
{
	SIFT_PUSHDOWN_OFF,
	SIFT_PUSHDOWN_ON,			/* when the planner's estimate says it is cheaper */
	SIFT_PUSHDOWN_FORCE			/* whenever a bitmap path exists */
} SiftPushdown;

extern PGDLLIMPORT int sift_filter_pushdown;

extern void sift_pushdown_init(void);

#endif							/* SIFT_PUSHDOWN_H */
