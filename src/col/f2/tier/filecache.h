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

#endif							/* SIFT_F2_TIER_FILECACHE_H */
