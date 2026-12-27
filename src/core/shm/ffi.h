#ifndef SIFT_CORE_SHM_FFI_H
#define SIFT_CORE_SHM_FFI_H

#include "postgres.h"
#include "core/shm/manifest.h"
#include "core/host.h"
#include "port/atomics.h"
#include "storage/lwlock.h"
#include "utils/dsa.h"
#include "core/shm/dsa_attach.h"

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

typedef struct SiftStructEpochStats
{
	uint64 samples;
	uint64 checked;
	uint64 conflicts;
	uint64 reader_blocked;
	uint64 replay_blocked;
	uint64 meta_locks;
	uint64 registrations;
	uint64 overflows;
} SiftStructEpochStats;

extern SiftStructEpochStats sift_struct_epoch_stats;
extern bool sift_struct_epoch_enter(Relation rel);
extern bool sift_struct_epoch_hold(Relation rel, MemoryContext owner);
extern void sift_struct_epoch_leave(Relation rel);
extern uint64 sift_struct_epoch_floor(Relation rel);

#define SIFT_DHASH_SHARDS			64U

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftShmDHashShard
{
	LWLock		lock;
	dsa_pointer buckets_dp;		/* dsa_pointer[nbuckets] in DSA */
	uint32		nbuckets;
	uint32		entries;
} SiftShmDHashShard;

typedef struct SiftShmDHashCtrl
{
	int			tranche;
	uint32		key_size;
	uint32		val_size;
	SiftShmDsa	dsa pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	SiftShmDHashShard shard[SIFT_DHASH_SHARDS];
} SiftShmDHashCtrl;

typedef struct SiftShmDHashLocal
{
	SiftShmDHashCtrl *ctrl;
	dsa_area   *area;
	MemoryContext area_cx;
	bool		exit_registered;
} SiftShmDHashLocal;

/* Initialize embedded control table inside a DSM init callback */
extern void sift_shm_dhash_ctrl_init(SiftShmDHashCtrl *ctrl, int tranche, uint32 key_size, uint32 val_size);

/* Attach (or lazily create) the DSA backing area for this backend */
extern bool sift_shm_dhash_attach(SiftShmDHashLocal *loc, SiftShmDHashCtrl *ctrl, bool create, const char *ctx_name);

#endif
