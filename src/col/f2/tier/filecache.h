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

#define SIFT_FC_DIR_CAP			480

typedef struct SiftFcLoc
{
	uint32		bytes;
	uint32		seg_id;			/* 0 for ephemeral .chk files; > 0 for persistent NVMe segments */
	uint32		seg_off;
	uint32		payload_crc;
} SiftFcLoc;

typedef struct SiftFcEvicted
{
	char		dir[SIFT_FC_DIR_CAP];
	uint64		hash_hi;
	uint64		hash_lo;
	uint32		idx;
	uint32		bytes;
	uint32		seg_id;
} SiftFcEvicted;

extern bool sift_fc_shm_register_dir(const char *dir, uint64 hash);
extern bool sift_fc_directory_ready(uint64 hash, bool publish);
extern uint64 sift_fc_shm_generation(void);

/* Single-owner incremental restart recovery and segment ID state per registered directory */
extern bool sift_fc_recover_begin(uint64 hash, uint32 *last_seg_id);
extern void sift_fc_recover_advance(uint64 hash, uint32 seg_id, uint32 next_seg_id);
extern void sift_fc_recover_end(uint64 hash, bool finished);
extern uint32 sift_fc_dir_get_active_seg(uint64 hash);
extern void sift_fc_dir_set_active_seg(uint64 hash, uint32 seg_id, uint32 next_seg_id);
extern uint32 sift_fc_dir_next_seg_id(uint64 hash);

/* Look up and pin chunk in shared index (increments atomic refcount); advances shard clock on hit */
extern bool sift_fc_shm_pin_loc(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, SiftFcLoc *loc_out);
extern bool sift_fc_shm_pin(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, uint32 *bytes_out);

/* Unpin chunk; if it was evicted while pinned and refcount hits 0, fills *unlink_out and returns true */
extern bool sift_fc_shm_unpin(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, SiftFcEvicted *unlink_out);

/* Insert chunk into its shard; returns count of LRU victims (with exact dir path) ready to unlink */
extern int	sift_fc_shm_insert_loc(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, const SiftFcLoc *loc,
								   uint64 budget_bytes, SiftFcEvicted *evicted, int max_evicted);
extern int	sift_fc_shm_insert(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, uint32 bytes,
							   uint64 budget_bytes, SiftFcEvicted *evicted, int max_evicted);

/* Remove chunk from shared index (on corruption or forget); returns true if caller may unlink now */
extern bool sift_fc_shm_remove(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx);

/* Remove all entries belonging to a persistent NVMe segment from the shared index */
extern void sift_fc_shm_remove_seg(uint64 dir_hash, uint32 seg_id);

/* Sweep orphan .tmp.<pid> files from crashed backends in shard subdirectories */
extern void sift_fc_sweep_dead_tmp_files(const char *dir);

#endif							/* SIFT_F2_TIER_FILECACHE_H */
