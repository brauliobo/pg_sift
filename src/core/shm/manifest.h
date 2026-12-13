/*
 * core/shm/manifest.h - index metadata value struct, invalidation dispatch hooks,
 * and sift_table vblock lease API (core/shm/lease.c).
 *
 * Index metadata is always read directly from Block 0 via PostgreSQL shared_buffers
 * (no shared-memory metadata cache, no DSA, no snapshots, no eviction).
 */
#ifndef SIFT_SHM_MANIFEST_H
#define SIFT_SHM_MANIFEST_H

#include "postgres.h"

#include "port/atomics.h"
#include "storage/block.h"
#include "storage/relfilelocator.h"

#define SIFT_SHM_MANIFEST_SLOTS		8192
#define SIFT_SHM_SLOT_PRIVATE		(1U << 3)

/* In-memory snapshot of Block 0 metapage fields returned by sift_f2_manifest_meta(). */
typedef struct SiftShmIndexMeta
{
	RelFileLocator locator;
	uint32		state_flags;
	uint64		manifest_version;
	uint64		scope_dir_gen;
	BlockNumber partdir_root_blk;
	BlockNumber scope_dir_blk;
	uint16		partdir_level;
	uint16		nscopes;
	uint32		npartitions;
	uint64		total_rows;
	uint64		total_dead;
	uint64		total_bytes;
	TransactionId oldest_active_xid;
	uint32		meta_flags;
	uint64		compat_flags;
	uint64		ro_compat_flags;
	uint32		vm_all_visible_vblocks;
	uint32		vm_all_frozen_vblocks;
	uint64		l0_count_plus_one;
	uint64		vm_total_vblocks;
} SiftShmIndexMeta;

/*
 * Virtual blocks a backend may still put rows in (core/f2/vm_xlog.h).
 */
#define SIFT_SHM_TID_LEASES			4096
#define SIFT_SHM_TID_UNLEASED		4096
#define SIFT_TID_LEASE_CLAIMING		UINT32_MAX
#define SIFT_TID_LEASE_IDLE			(1U << 30)

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftShmTidLease
{
	pg_atomic_uint32 owner;		/* 0: free; else proc number + 1, or SIFT_TID_LEASE_CLAIMING */
	RelFileLocator locator;
	pg_atomic_uint64 lo;
	pg_atomic_uint64 seq;
} SiftShmTidLease;

StaticAssertDecl(sizeof(SiftShmTidLease) == PG_CACHE_LINE_SIZE, "a vblock lease is a cache line of its own");
StaticAssertDecl(offsetof(SiftShmTidLease, lo) == 16, "lo of a vblock lease sits at byte 16");

/* Invalidation dispatch on DROP / REINDEX / abort / DROP DATABASE / quarantine. */
extern void sift_shm_manifest_invalidate(const RelFileLocator *locator, bool quarantine);
extern void sift_shm_manifest_drop_rel(const RelFileLocator *locator);
extern void sift_shm_manifest_forget(const RelFileLocator *locator);
extern void sift_shm_manifest_invalidate_db(Oid db);

/* Invalidation listener hooks (non-cache registries such as row locks, vm recycle, commit combiner). */
typedef void (*SiftShmInvalidateRelFn) (const RelFileLocator *locator);
typedef void (*SiftShmInvalidateDbFn) (Oid db);
extern void sift_shm_manifest_register_invalidator(SiftShmInvalidateRelFn on_rel, SiftShmInvalidateDbFn on_db);
extern void sift_shm_manifest_register_drop(SiftShmInvalidateRelFn on_rel, SiftShmInvalidateDbFn on_db);

/* sift_table vblock lease API (implemented in core/shm/lease.c). */
extern int	sift_shm_tid_lease_acquire(const RelFileLocator *locator, uint64 *seq);
extern void sift_shm_tid_lease_set(int slot, uint64 lo);
extern void sift_shm_tid_lease_idle(int slot);
extern bool sift_shm_tid_lease_wake(int slot, uint64 seq);
extern void sift_shm_tid_lease_release(int slot, uint64 seq);
extern bool sift_shm_tid_unleased(const RelFileLocator *locator, int delta);
extern uint64 sift_shm_tid_vm_changes(const RelFileLocator *locator, uint32 stripe, bool record);
extern bool sift_shm_tid_lease_floor(const RelFileLocator *locator, uint64 next_vblock, uint64 *floor);

#ifdef SIFT_TESTING
/* Post-WAL commit fault-injection hook (sift.test_dsm_fail = 'manifest_drop_snap') for write-path unwind tests. */
extern void sift_shm_manifest_test_postwal_fault(void);
#endif

#endif
