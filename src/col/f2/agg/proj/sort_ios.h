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

/* Whether the cells of a column of this type can reconstruct its datum */
extern bool sift_agg_sort_ios_type(Oid type);

/* The tuple of the cells of the row in slot, the attributes the statement does not read NULL; false when a cell holds a value its column could not keep, and the relation must say */
extern bool sift_agg_sort_ios_fill(TupleTableSlot *slot, const SortIosCols *cols, const SiftF2Store *store, const SiftCell *row, MemoryContext cx);

/*
 * Whether the visibility map of rel answers for the row at addr of the base part of guard (NULL: a row of no base part) under snap: an MVCC snapshot, no column delta moved the rows of
 * the part, its page all visible (vmbuf: the page of the map in hand between calls, InvalidBuffer at first), and the part still current. The map is read before the manifest is
 * (core/f2/vis.h): VACUUM commits the deletion vector before it marks the page.
 */
extern bool sift_agg_sort_ios_answers(SiftVisF2Guard *guard, Snapshot snap, Relation rel, uint64 addr, Buffer *vmbuf);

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

extern void sift_proj_vet_cache_put(SiftProjVetCache *c, MemoryContext cx, uint64 tid, TupleTableSlot *src);
extern bool sift_proj_vet_cache_take(SiftProjVetCache *c, uint64 tid, TupleTableSlot *dst);
extern void sift_proj_vet_cache_end(SiftProjVetCache *c);

#endif							/* SIFT_COL_F2_AGG_PROJ_SORT_IOS_H */
