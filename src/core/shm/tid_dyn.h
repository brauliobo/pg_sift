/*
 * core/shm/tid_dyn.h - dynamic sharded DSA overflow chunks for TID vblock leases.
 *
 * Eliminates the 4,096 fixed TID lease ceiling and floor=0 VACUUM freeze stall:
 * when a shard's 32 inline slots in Table.lease[] are full, up to 32 x 64 = 2,048 dynamic
 * leases per shard (262,144 cluster-wide across 128 shards) are allocated lazily in DSA.
 */
#ifndef SIFT_SHM_TID_DYN_H
#define SIFT_SHM_TID_DYN_H

#include "postgres.h"
#include "core/shm/manifest.h"

#define SIFT_TID_DYN_SHARDS			128U
#define SIFT_TID_DYN_MAX_CHUNKS		32U
#define SIFT_TID_DYN_CHUNK_SLOTS	64U

#ifdef SIFT_S49_STANDALONE
static inline int
sift_tid_dyn_acquire(uint32 sh pg_attribute_unused(), const RelFileLocator *loc pg_attribute_unused(), uint64 *seq pg_attribute_unused())
{
	return -1;
}

static inline SiftShmTidLease *
sift_tid_dyn_slot(int slot pg_attribute_unused())
{
	return NULL;
}

static inline void
sift_tid_dyn_scan_floor(uint32 sh pg_attribute_unused(), const RelFileLocator *loc pg_attribute_unused(), uint64 *floor pg_attribute_unused())
{
}
#else
extern int	sift_tid_dyn_acquire(uint32 sh, const RelFileLocator *loc, uint64 *seq);
extern SiftShmTidLease *sift_tid_dyn_slot(int slot);
extern void sift_tid_dyn_scan_floor(uint32 sh, const RelFileLocator *loc, uint64 *floor);
#ifdef SIFT_TESTING
extern void sift_tid_dyn_test_disable(bool disable);
#endif
#endif

#endif
