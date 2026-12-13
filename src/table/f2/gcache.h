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

/* The lazy granule of the part pin, from the cache or read now; a reference the caller gives back with sift_f2_gbuf_unref */
extern SiftF2GranuleBuf *sift_f2_gcache_get(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g);
extern bool sift_f2_gcache_has(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g);

/* A frame a reader keeps of one column (sift_f2_gcache_frame_new, palloc'd in cx, given back with sift_f2_gcache_frame_free) */
typedef struct SiftF2Frame SiftF2Frame;

extern SiftF2Frame *sift_f2_gcache_frame_new(MemoryContext cx);
extern void sift_f2_gcache_frame_free(SiftF2Frame *f);

/*
 * The string or the double of a row of column phys of a granule whose chunk is framed (SIFT_ENC_FRAMED), from the frame of 256 values the row lies in, which the cache keeps for the rows that follow; false
 * when the row is null or the chunk is not framed. keep (NULL: none) names the row's frame, and becomes a copy of it at the second row of the frame, which the rows of the reader that follow read whatever
 * the cache evicts: a reader that walks the rows in order copies each frame once, and a reader of one row (the old row of an update) copies none
 */
extern bool sift_f2_gcache_cell_str(Relation rel, const SiftF2GranuleBuf *gb, int phys, uint16 row, SiftF2Frame *keep, SiftStrCell *cell);
extern bool sift_f2_gcache_cell_f8(Relation rel, const SiftF2GranuleBuf *gb, int phys, uint16 row, SiftF2Frame *keep, double *value);

/* Block blk of the row pack of the part (SEC_ROW_PACK), decompressed: from the cache or read now. It stays until the next call that may drop a cache entry: a caller copies the row it needs at once */
extern const SiftRowPackBlk *sift_f2_gcache_row_pack_block(Relation rel, SiftF2PartPin *pin, uint32 blk);

/* The granules of a relation file whose part generations start again (a TRUNCATE of a table made in the transaction): the ones a lookup holds go when it is done */
extern void sift_f2_gcache_forget(const RelFileLocator *locator);

/* Offers the rows that the address hash of a part with a row pack names for the address (the hits) to hit, part by part, until it returns true; true when it did. No granule is read, no slab is flushed and the stage of the transaction is not written: an address the stage holds is not offered */
typedef bool (*SiftF2PackedHit) (SiftF2PartPin *pin, const SiftPartitionEntry *entry, const SiftTidHashHit *hits, int nhits, void *arg);
typedef struct SiftF2PackedTry
{
	SiftF2PackedHit hit;
	void	   *arg;
	uint64		manifest_ver;
	bool		found;
} SiftF2PackedTry;

/* The cached granule, row and partition for a TID, including rows still in a micro-slab. */
extern bool sift_f2_locate_cached_read(Relation rel, SiftF2Store *store, uint64 tid, SiftF2Loc *loc);

#endif							/* SIFT_TBL_F2_GCACHE_H */
