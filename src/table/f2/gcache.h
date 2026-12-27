/*
 * table/f2/gcache.h - the granules a backend's lookups of rows by address have read, kept for the lookups that follow (the point cache of a sift_table).
 *
 * A granule is lazy (sift_f2_gbuf_load_lazy): its _tid and the columns a row asked for are read, once, and shared by every lookup of every statement until the cache needs the room. A
 * part is never changed once written, so a granule of (relation file, part generation, number) stays what it was; what depends on a snapshot (the patches of column deltas, the
 * pending deletes) is never kept in it. The cache is one of those of core/cachebudget.h: sift.backend_cache_kb bounds it with the others.
 */
#ifndef SIFT_TBL_F2_GCACHE_H
#define SIFT_TBL_F2_GCACHE_H

#include "col/f2/gbuf/gbuf.h"
#include "col/f2/tid/hash.h"
#include "table/f2/row/pack.h"

/* A frame a reader keeps of one column (sift_f2_gcache_frame_new, palloc'd in cx, given back with sift_f2_gcache_frame_free) */
typedef struct SiftF2Frame SiftF2Frame;

/* Offers the rows that the address hash of a part with a row pack names for the address (the hits) to hit, part by part, until it returns true; true when it did. No granule is read, no slab is flushed and the stage of the transaction is not written: an address the stage holds is not offered */
typedef bool (*SiftF2PackedHit) (SiftF2PartPin *pin, const SiftPartitionEntry *entry, const SiftTidHashHit *hits, int nhits, void *arg);
typedef struct SiftF2PackedTry
{
	SiftF2PackedHit hit;
	void	   *arg;
	uint64		manifest_ver;
	bool		found;
} SiftF2PackedTry;

#endif							/* SIFT_TBL_F2_GCACHE_H */
