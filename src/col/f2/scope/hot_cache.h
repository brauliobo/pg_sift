/*
 * col/f2/scope/hot_cache.h - cross-query LRU cache for Format 2.0 Scope v2:
 *   1. Hot stream headers & per-chunk Hot payloads keyed by (relfilenode, scope_ord, meta_gen)
 *   2. Per-part variant_exact_mask memo keyed by (relfilenode, part_gen)
 *   3. MVCC-safe per-dirty-part DV mini-deltas (compact columnar dead rows)
 *   4. MVCC-safe per-L0-slab live-row + extra-ring mini-deltas
 *   5. MVCC-safe rebuilt live key/month cubes (after min/max/float/heavy-DV granule rebuilds)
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

/* MVCC-safe per-dirty-part DV mini-delta cache (compact dead rows decoded once per dirty part) */
typedef struct SiftDvDeltaKey
{
	RelFileLocator locator;
	uint32		relhash;
	bool		has_relhash;
	uint64		part_gen;
	uint64		dv_gen;
	uint64		dv_lsn;
	uint64		dv_count;
	uint32		dv_pages;
	int			ord;
	uint64		meta_gen;
	int			excl_key;
	SiftScopeNeedMask need;
} SiftDvDeltaKey;

typedef struct SiftDvDeltaEntry
{
	uint32		nrows;
	uint16		nmeas;
	uint16		ndims;
	bool		has_time;
	int64	   *member;
	int64	   *time;
	uint8	   *time_null;
	int64	   *dim[SIFT_SCOPE_DIMS_CAP];
	int64	   *meas[SIFT_SCOPE_MEAS_CAP];
	uint8	   *meas_null[SIFT_SCOPE_MEAS_CAP];
} SiftDvDeltaEntry;

extern const SiftDvDeltaEntry *sift_scope_dv_delta_get(const SiftDvDeltaKey *key, Snapshot snap, FullTransactionId snap_xmin);
extern void sift_scope_dv_delta_put(const SiftDvDeltaKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftDvDeltaEntry *val);
extern const SiftDvDeltaEntry *sift_scope_dv_shm_get(const SiftDvDeltaKey *key, FullTransactionId snap_xmin);
extern bool sift_scope_dv_shm_put(const SiftDvDeltaKey *key, FullTransactionId settled_after, const SiftDvDeltaEntry *v, Size dbytes);

/* MVCC-safe per-L0-slab live-row + extra-ring mini-delta cache */
typedef struct SiftSlabCacheKey
{
	RelFileLocator locator;
	uint32		relhash;
	bool		has_relhash;
	uint64		part_id;
	BlockNumber slab_blk;
	uint64		slab_lsn;
	uint64		slab_count;
	uint32		slab_pages;
	BlockNumber pend_del_blk;
	uint64		pd_lsn;
	uint64		pd_count;
	uint32		pd_pages;
	int			ord;
	uint64		meta_gen;
	int			excl_leaf;
} SiftSlabCacheKey;

typedef struct SiftSlabCacheEntry
{
	uint32		nrows;
	uint16		nmeas;
	uint16		ndims;
	uint8		nrings;
	bool		has_time;
	bool		is_href;
	uint32		path_exact_mask;
	int64		time_min;
	int64		time_max;
	int64	   *member;
	uint64	   *tid;
	uint32	   *raw_row;
	int64	   *time;
	uint8	   *time_null;
	int64	   *ring[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	uint8	   *ring_null[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int64	   *dim[SIFT_SCOPE_DIMS_CAP];
	int64	   *meas[SIFT_SCOPE_MEAS_CAP];
	uint8	   *meas_null[SIFT_SCOPE_MEAS_CAP];
} SiftSlabCacheEntry;

extern const SiftSlabCacheEntry *sift_scope_slab_cache_get(const SiftSlabCacheKey *key, Snapshot snap, FullTransactionId snap_xmin);
extern void sift_scope_slab_cache_put(const SiftSlabCacheKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftSlabCacheEntry *val);
extern const SiftSlabCacheEntry *sift_scope_slab_shm_get(const SiftSlabCacheKey *key, FullTransactionId snap_xmin);
extern bool sift_scope_slab_shm_put(const SiftSlabCacheKey *key, FullTransactionId settled_after, const SiftSlabCacheEntry *v, Size dbytes);

/* MVCC-safe rebuilt object-live cube cache (for min/max/float/heavy-DV granule rebuilds) */
typedef struct SiftLiveCubeKey
{
	RelFileLocator locator;
	uint32		relhash;
	bool		has_relhash;
	uint64		meta_gen;
	uint64		dv_sig;
	int			ord;
	int			excl_leaf;
	bool		unfiltered_excl;
	bool		distinct;
	int64		scope_key;
	int32		month_id;
	SiftScopeNeedMask need;
} SiftLiveCubeKey;

extern bool sift_scope_live_cube_get(const SiftLiveCubeKey *key, Snapshot snap, FullTransactionId snap_xmin, SiftScopeCubeAcc *out, bool *is_empty);
extern void sift_scope_live_cube_put(const SiftLiveCubeKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftScopeCubeAcc *cube);

extern void sift_scope_hot_cache_forget(const RelFileLocator *locator);

#endif							/* SIFT_F2_SCOPE_HOT_CACHE_H */
