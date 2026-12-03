/*
 * core/shm/manifest_int.h - what manifest.c (the readers, the area, the leases) and manifest_pub.c (the writers of the slots) share of the registry of the manifests in shared memory.
 */
#ifndef SIFT_SHM_MANIFEST_INT_H
#define SIFT_SHM_MANIFEST_INT_H

#include "core/shm/manifest.h"

/* a slot that was used and holds nothing now: the probe of a lookup goes past it (an empty slot ends it) */
#define SIFT_SHM_SLOT_DEAD	(1U << 3)

/* a slot whose index is committing a version that the registry does not hold yet: readers find nothing, and a meta of an older version is not published over it */
#define SIFT_SHM_SLOT_HELD	(1U << 4)
#define SIFT_SHM_SLOT_REUSABLE	(1U << 5)
#define SIFT_SHM_SLOT_STANDBY	(1U << 6)

/* what the slot of a list of a partition holds while the backend that makes the list copies it: the others find no list and make none */
#define SIFT_LIST_INSTALLING	((dsa_pointer) UINT64_MAX)

/* The writers and the readers of the registry share no line: each lock, the clock, the counters and the epoch are a line of their own */
#define TABLE_LINE	pg_attribute_aligned(PG_CACHE_LINE_SIZE)

#define SIFT_SHM_CLAIM_SHARDS		64
#define SIFT_SHM_SLOTS_PER_SHARD	(SIFT_SHM_MANIFEST_SLOTS / SIFT_SHM_CLAIM_SHARDS)
#define SIFT_SHM_RETIRE_SHARDS		16

StaticAssertDecl(SIFT_SHM_MANIFEST_SLOTS == SIFT_SHM_CLAIM_SHARDS * SIFT_SHM_SLOTS_PER_SHARD,
				 "manifest slots divide evenly into claim shards");

typedef struct TABLE_LINE SiftVmChanges
{
	pg_atomic_uint64 n;
} SiftVmChanges;

typedef struct TABLE_LINE SiftClaimShard
{
	LWLock		lock;
} SiftClaimShard;

typedef struct TABLE_LINE SiftRetireShard
{
	LWLock		lock;
	dsa_pointer head;			/* retired snapshots not freed yet, oldest first (lock) */
	dsa_pointer tail;
	pg_atomic_uint32 count;		/* queued retired snapshots on this shard */
} SiftRetireShard;

typedef struct Table
{
	int			tranche;
	SiftClaimShard claim[SIFT_SHM_CLAIM_SHARDS];
	LWLock		area_lock TABLE_LINE;
	dsa_handle	area_handle;	/* area_lock */
	bool		area_pinned;
	uint32		area_users;		/* area_lock */
	pg_atomic_uint64 clock TABLE_LINE;
	pg_atomic_uint32 evict_hand;
	pg_atomic_uint64 next_snap_uid;
	pg_atomic_uint32 snaps_live TABLE_LINE;
	pg_atomic_uint64 snap_bytes;
	pg_atomic_uint64 list_copies;	/* the lists copied into the area */
	SiftVmChanges vm_changes[SIFT_SHM_MANIFEST_SLOTS];
	pg_atomic_uint32 unleased[SIFT_SHM_TID_UNLEASED];	/* the runs of vblocks that backends fill with no lease slot, by the bucket of their table */
	pg_atomic_uint32 vm_orphans[SIFT_SHM_TID_UNLEASED];	/* aborted/cancelled TID allocations per locator bucket */
	pg_atomic_uint64 global_epoch TABLE_LINE;	/* bumped when a snapshot is retired */
	SiftRetireShard retire[SIFT_SHM_RETIRE_SHARDS];
	SiftShmIndexSlot slot[SIFT_SHM_MANIFEST_SLOTS];
	SiftShmTidLease lease[SIFT_SHM_TID_LEASES];
	SiftEpochSlot epoch[FLEXIBLE_ARRAY_MEMBER];
} Table;

extern Table *sift_shm_registry(void);
extern Size sift_shm_manifest_area_bytes(void);
extern uint32 sift_shm_claim_shard(const RelFileLocator *loc);
extern SiftShmIndexSlot *sift_shm_slot_at(Table *t, const RelFileLocator *loc, int probe);
/* HELD: the area only where this backend has it attached already (it raises nothing); ATTACH: attached where there is one; CREATE: made where there is none */
typedef enum SiftShmAreaMode
{
	SIFT_SHM_AREA_HELD,
	SIFT_SHM_AREA_ATTACH,
	SIFT_SHM_AREA_CREATE
} SiftShmAreaMode;

extern dsa_area *sift_shm_area_attach(Table *t, SiftShmAreaMode mode);
extern bool sift_shm_area_attached(void);
/* The snapshot of the slot goes to dp under the build_lock of the slot: the one it had */
extern dsa_pointer sift_shm_slot_swap_snap(SiftShmIndexSlot *s, dsa_pointer dp);
/* The same with the build_lock held: a slot that loses its snapshot may have one made again by the next reader */
extern dsa_pointer sift_shm_slot_set_snap(SiftShmIndexSlot *s, dsa_pointer dp);
/* The meta of a slot, written by the holder of its build_lock (exclusive): the writers of a slot are serialized by that lock */
extern void sift_shm_meta_write(SiftShmIndexSlot *s, const SiftShmIndexMeta *meta);
/* The tick a slot was last used at: the clock, which a publication moves only now and then, so that the slots are not written at every use */
extern uint64 sift_shm_tick(Table *t);
extern void sift_shm_reclaim_shard(Table *t, dsa_area *a, uint32 sh, bool everything, bool conditional);
extern void sift_shm_reclaim_now(Table *t, dsa_area *a, bool everything);
extern void sift_shm_snap_retire(Table *t, dsa_area *a, dsa_pointer dp);
extern uint64 sift_shm_oldest_epoch(Table *t);
extern bool sift_shm_snap_evict(Table *t, dsa_area *a, const RelFileLocator *keep, Size need);
extern dsa_pointer sift_shm_snap_build(Table *t, dsa_area *a, const RelFileLocator *locator, const SiftShmSnapSpec *spec);
extern SiftShmManifestSnap *sift_shm_snap_ref(Table *t, SiftShmIndexSlot *s, dsa_area *a);
extern const SiftShmManifestSnap *sift_shm_snap_pin_raw(const RelFileLocator *locator, uint64 version);
extern void sift_shm_snap_decref_raw(dsa_pointer dp);
extern void sift_shm_cache_pins_release_all(void);
extern Size sift_shm_list_ref(dsa_area *a, dsa_pointer dp);
extern void sift_shm_snap_free(dsa_area *a, SiftShmManifestSnap *snap);

#endif
