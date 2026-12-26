/* col/f2/agg/proj/sort_ios.h - exact projection cells and their visibility checks. */
#ifndef SIFT_COL_F2_AGG_PROJ_SORT_IOS_H
#define SIFT_COL_F2_AGG_PROJ_SORT_IOS_H

#include "postgres.h"

#include "access/attnum.h"
#include "executor/tuptable.h"
#include "storage/buf.h"
#include "utils/relcache.h"
#include "utils/snapshot.h"

#include "col/f2/agg/proj/proj.h"
#include "col/f2/agg/proj/sort_exec.h"
#include "core/f2/vis.h"

#define SORT_IOS_MAX	8

/* The attributes of the relation the statement reads, and the leaf of the store that holds each */
typedef struct SortIosCols
{
	int			n;
	AttrNumber	att[SORT_IOS_MAX];
	int16		leaf[SORT_IOS_MAX];
} SortIosCols;

#define SIFT_PROJ_VET_CACHE_SZ	64

typedef struct SiftProjVetEnt
{
	uint64		tid;
	MinimalTuple tup;
	bool		valid;
} SiftProjVetEnt;

/* Bounded direct-mapped cache of vetted dirty-page tuples so winners are never fetched twice */
typedef struct SiftProjVetCache
{
	SiftProjVetEnt *ents;
	TupleTableSlot *slot;
} SiftProjVetCache;

#endif							/* SIFT_COL_F2_AGG_PROJ_SORT_IOS_H */
