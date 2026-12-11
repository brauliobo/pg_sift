/*
 * core/shm/manifest_int.h - what manifest.c (the readers, the area, the leases) and manifest_pub.c (the writers of the slots) share of the registry of the manifests in shared memory.
 */
#ifndef SIFT_SHM_MANIFEST_INT_H
#define SIFT_SHM_MANIFEST_INT_H

#include "port/pg_bitutils.h"

#include "core/shm/budget.h"
#include "core/shm/dsa_attach.h"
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
#define SIFT_SHM_OCCUPIED_WORDS		(SIFT_SHM_MANIFEST_SLOTS / 64)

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
	SiftShmDsa	dsa TABLE_LINE;
	int			tranche;
	SiftClaimShard claim[SIFT_SHM_CLAIM_SHARDS];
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
	pg_atomic_uint64 occupied[SIFT_SHM_OCCUPIED_WORDS];
	SiftShmIndexSlot slot[SIFT_SHM_MANIFEST_SLOTS];
	SiftShmTidLease lease[SIFT_SHM_TID_LEASES];
	SiftEpochSlot epoch[FLEXIBLE_ARRAY_MEMBER];
} Table;

typedef struct SiftOccupiedSlots
{
	Table	   *table;
	uint32		hand;
	uint32		offset;
	uint32		base;
	uint64		bits;
} SiftOccupiedSlots;

/* Walk occupied slots in clock order, splitting the first word at the hand. */
static inline bool
sift_shm_occupied_next(SiftOccupiedSlots *it, uint32 *slot)
{
	while (it->bits == 0 && it->offset <= SIFT_SHM_OCCUPIED_WORDS)
	{
		uint32		word = (it->hand / 64 + it->offset) % SIFT_SHM_OCCUPIED_WORDS;
		uint64		mask = UINT64_MAX << (it->hand % 64);

		it->base = word * 64;
		it->bits = pg_atomic_read_u64(&it->table->occupied[word]);
		if (it->offset == 0)
			it->bits &= mask;
		else if (it->offset == SIFT_SHM_OCCUPIED_WORDS)
			it->bits &= ~mask;
		it->offset++;
	}
	if (it->bits == 0)
		return false;
	*slot = it->base + pg_rightmost_one_pos64(it->bits);
	it->bits &= it->bits - 1;
	return true;
}

extern Table *sift_shm_registry(void);
extern SiftShmIndexSlot *sift_shm_slot_lookup(Table *t, const RelFileLocator *loc, SiftShmIndexMeta *meta);
extern void sift_shm_manifest_hits_note(SiftShmIndexSlot *s);
extern void sift_shm_manifest_hits_flush(void);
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
/* The same with the build_lock held: a slot that loses its snapshot may have one made again by the next reader */
extern dsa_pointer sift_shm_slot_set_snap(Table *t, SiftShmIndexSlot *s, dsa_pointer dp);
/* The meta of a slot, written by the holder of its build_lock (exclusive): the writers of a slot are serialized by that lock */
extern void sift_shm_meta_write(SiftShmIndexSlot *s, const SiftShmIndexMeta *meta);
extern Size sift_shm_reclaim_shard(Table *t, dsa_area *a, uint32 sh, bool everything, bool conditional);
extern Size sift_shm_reclaim_now(Table *t, dsa_area *a, bool everything);
extern Size sift_shm_snap_retire(Table *t, dsa_area *a, dsa_pointer dp);
extern uint64 sift_shm_oldest_epoch(Table *t);
extern Size sift_shm_manifest_evict_bytes(SiftShmPoolId pool, Size target);
extern bool sift_shm_snap_evict(Table *t, dsa_area *a, const RelFileLocator *keep, Size need);
extern dsa_pointer sift_shm_snap_build(Table *t, dsa_area *a, const RelFileLocator *locator, const SiftShmSnapSpec *spec);
extern SiftShmManifestSnap *sift_shm_snap_ref(Table *t, SiftShmIndexSlot *s, dsa_area *a);
extern const SiftShmManifestSnap *sift_shm_snap_pin_raw(const RelFileLocator *locator, uint64 version);
extern void sift_shm_snap_decref_raw(dsa_pointer dp);
extern void sift_shm_cache_pins_release_all(void);
extern Size sift_shm_list_ref(dsa_area *a, dsa_pointer dp);
extern void sift_shm_snap_free(dsa_area *a, SiftShmManifestSnap *snap);

#endif
