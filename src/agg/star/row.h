/*
 * agg/star/row.h - row and shape extraction helpers for agg/star/run.c.
 */
#ifndef SIFT_AGG_STAR_ROW_H
#define SIFT_AGG_STAR_ROW_H

#include "postgres.h"

#include "executor/tuptable.h"
#include "utils/typcache.h"

#include "agg/ext.h"
#include "agg/star/star.h"

typedef struct StarCell
{
	SiftStarCls cls;
	Oid			typid;
	bool		native;
	int16		typlen;
} StarCell;

typedef struct StarRead
{
	SiftStarShape shape;
	StarCell	key[SIFT_STAR_MAX_KEYS];
	StarCell	pay[SIFT_STAR_MAX_PAY];
	TypeCacheEntry *range_tc;
} StarRead;

#endif							/* SIFT_AGG_STAR_ROW_H */
