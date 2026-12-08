/*
 * col/f2/tier/filecache.h - Sharded DSM shared-memory index for the local NVMe FileCache.
 *
 * Replaces per-backend flock() + readdir() directory scans with a 32-shard LWLock-partitioned
 * DSM index (allocated via core/shm/dsmreg.h, never raw PG DSM allocation) with per-entry atomic
 * refcounts and a shared directory path registry so evicted files are always unlinked cleanly
 * once refcount reaches 0 (even across cache directories or concurrent readers).
 */
#ifndef SIFT_F2_TIER_FILECACHE_H
#define SIFT_F2_TIER_FILECACHE_H

#include "core/host.h"

#define SIFT_FILECACHE_FDS		64
#define SIFT_FC_DIR_CAP			480

typedef struct SiftFcEvicted
{
	char		dir[SIFT_FC_DIR_CAP];
	uint64		hash_hi;
	uint64		hash_lo;
	uint32		idx;
	uint32		bytes;
} SiftFcEvicted;

/* Returns true if DSM-backed shared FileCache index is active in this backend */
extern bool sift_fc_shm_available(void);

/* Compute stable 64-bit hash of cache root directory path and register its path in SHM */
extern uint64 sift_fc_dir_hash(const char *dir);
extern uint64 sift_fc_shm_register_dir(const char *dir);

/* Look up and pin chunk in shared index (increments atomic refcount); advances shard clock on hit */
extern bool sift_fc_shm_pin(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, uint32 *bytes_out);

/* Unpin chunk; if it was evicted while pinned and refcount hits 0, fills *unlink_out and returns true */
extern bool sift_fc_shm_unpin(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, SiftFcEvicted *unlink_out);

/* Insert chunk into its shard; returns count of LRU victims (with exact dir path) ready to unlink */
extern int	sift_fc_shm_insert(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, uint32 bytes,
							   uint64 budget_bytes, SiftFcEvicted *evicted, int max_evicted);

/* Remove chunk from shared index (on corruption or forget); returns true if caller may unlink now */
extern bool sift_fc_shm_remove(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx);

/* Query global shared resident stats for a cache directory */
extern void sift_fc_shm_stats(uint64 dir_hash, uint64 *resident_bytes, uint64 *resident_chunks);

/* Sweep orphan .tmp.<pid> files from crashed backends in shard subdirectories */
extern void sift_fc_sweep_dead_tmp_files(const char *dir);

#endif							/* SIFT_F2_TIER_FILECACHE_H */
