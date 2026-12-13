/*
 * core/shm/manifest_int.h - internal layout shared between core/shm/manifest.c and core/shm/lease.c
 * for sift_table vblock leases and VM change counters.
 */
#ifndef SIFT_SHM_MANIFEST_INT_H
#define SIFT_SHM_MANIFEST_INT_H

#include "core/shm/manifest.h"

#define TABLE_LINE	pg_attribute_aligned(PG_CACHE_LINE_SIZE)

typedef struct TABLE_LINE SiftVmChanges
{
	pg_atomic_uint64 n;
} SiftVmChanges;

typedef struct Table
{
	SiftVmChanges vm_changes[SIFT_SHM_MANIFEST_SLOTS];
	pg_atomic_uint32 unleased[SIFT_SHM_TID_UNLEASED];
	SiftShmTidLease lease[SIFT_SHM_TID_LEASES];
} Table;

extern Table *sift_shm_registry(void);

#endif
