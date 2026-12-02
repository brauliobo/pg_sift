/*
 * col/f2/scope/hot_cache.h - cross-query LRU cache for Format 2.0 Scope v2:
 *   1. Hot stream headers & per-chunk Hot payloads keyed by (relfilenode, scope_ord, meta_gen)
 *   2. Per-part variant_exact_mask memo keyed by (relfilenode, part_gen)
 *   3. MVCC-safe per-dirty-part DV mini-deltas & per-L0-slab (scope_key, day, is_excl) mini-deltas
 */
#ifndef SIFT_F2_SCOPE_HOT_CACHE_H
#define SIFT_F2_SCOPE_HOT_CACHE_H

#include "postgres.h"

#include "storage/relfilelocator.h"
#include "utils/snapshot.h"

#include "col/f2/cube/meta.h"

typedef struct ScopeHotEntry ScopeHotEntry;

/* Pin or create a Hot cache entry for (locator, scope_ord, meta_gen); caller must unpin on close */
extern ScopeHotEntry *sift_scope_hot_acquire(const RelFileLocator *locator, int ord, uint64 meta_gen, uint16 nchunks, uint32 hot_hdr_crc);
extern void sift_scope_hot_set_relhash(ScopeHotEntry *e, uint32 relhash);
extern void sift_scope_hot_unpin(void *entry);

extern const char *sift_scope_hot_get_hdr(ScopeHotEntry *e, uint32 *len);
extern void sift_scope_hot_put_hdr(ScopeHotEntry *e, const char *bytes, uint32 len);

extern const char *sift_scope_hot_get_chunk(ScopeHotEntry *e, uint16 c, uint32 *len);
extern void sift_scope_hot_put_chunk(ScopeHotEntry *e, uint16 c, const char *bytes, uint32 len);

/* O(1) per-part variant_exact_mask cache */
extern bool sift_scope_exact_cache_get(const RelFileLocator *locator, uint64 part_gen, uint64 *mask);
extern void sift_scope_exact_cache_put(const RelFileLocator *locator, uint64 part_gen, uint64 mask);

/* MVCC-safe per-dirty-part DV mini-delta cache (keyed by part_gen, dv_gen, scope_ord, excl_leaf, key) */
extern bool sift_scope_dv_delta_get(const RelFileLocator *locator, uint64 part_gen, uint64 dv_gen,
									int ord, int excl_leaf, int64 scope_key, int32 month_id,
									FullTransactionId snap_xmin, uint32 need_meas,
									SiftScopeCubeAcc *out, bool *is_empty);
extern void sift_scope_dv_delta_put(const RelFileLocator *locator, uint64 part_gen, uint64 dv_gen,
									int ord, int excl_leaf, int64 scope_key, int32 month_id,
									FullTransactionId settled_after, uint32 need_meas,
									const SiftScopeCubeAcc *cube);

/* Per-L0-slab (scope_key, day, is_excl) mini-delta & slab envelope cache */
typedef struct SiftSlabMiniDelta
{
	int64		scope_key;
	int32		day_id;
	uint8		is_excl;
	SiftScopeCubeAcc cube;
} SiftSlabMiniDelta;

typedef struct SiftSlabCacheEntry
{
	int64		time_min;
	int64		time_max;
	int64		member_min;
	int64		member_max;
	uint64		member_bloom[4];
	bool		has_time;
	bool		has_member;
	uint32		ndeltas;
	SiftSlabMiniDelta *deltas;
} SiftSlabCacheEntry;

extern const SiftSlabCacheEntry *sift_scope_slab_cache_get(const RelFileLocator *locator, uint64 part_id,
														   BlockNumber slab_blk, uint64 lsn, uint64 count,
														   int ord, Snapshot snap, MemoryContext *pin_cx);
extern void sift_scope_slab_cache_put(const RelFileLocator *locator, uint64 part_id,
									  BlockNumber slab_blk, uint64 lsn, uint64 count,
									  int ord, Snapshot snap, const SiftSlabCacheEntry *val);

extern void sift_scope_hot_cache_forget(const RelFileLocator *locator);

#endif							/* SIFT_F2_SCOPE_HOT_CACHE_H */
