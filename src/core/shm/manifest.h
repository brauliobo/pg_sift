/*
 * core/shm/manifest.h - the one registry of the manifests of the indexes in shared memory.
 *
 * A table of 8192 slots of two cache lines, in a table of the dynamic shared memory registry (core/shm/dsmreg.h: no shared_preload_libraries is needed). Line 0 of a slot is the
 * meta of the index in a seqlock: a reader copies it without a lock and without reading Block 0 (sift_shm_manifest_peek). Line 1 anchors an immutable snapshot
 * (the partition entries, the lazily loaded partition lists, the scope entries) in a shared dsa_area. The snapshot is counted by its readers and the registry, and freed by the last one
 * that lets go; its bytes are charged to the manifest pool of the ledger (core/shm/budget.h), so a snapshot that does not fit is not made and the caller reads the manifest itself.
 *
 * The area is made by the first backend that needs a snapshot and is gone with the last: a backend that has attached counts itself in the registry, and the last one to leave
 * frees every snapshot before it detaches. Where sift.shared_cache_kb is 0 or the server is in recovery the registry is not used: peek finds nothing, publish does nothing.
 */
#ifndef SIFT_SHM_MANIFEST_H
#define SIFT_SHM_MANIFEST_H

#include "postgres.h"

#include "port/atomics.h"
#include "storage/block.h"
#include "storage/lwlock.h"
#include "storage/relfilelocator.h"
#include "utils/dsa.h"

#define SIFT_SHM_MANIFEST_SLOTS		8192
#define SIFT_SHM_MANIFEST_PROBES	32

#define SIFT_SHM_SLOT_EMPTY			0U
#define SIFT_SHM_SLOT_VALID			(1U << 0)
#define SIFT_SHM_SLOT_QUARANTINED	(1U << 1)
#define SIFT_SHM_SLOT_HAS_SNAP		(1U << 2)
#define SIFT_SHM_SLOT_PRIVATE		(1U << 3)	/* a temporary relation: no other backend reads it, so the registry never holds it */

/*
 * Reclamation by epochs (quiescent states): a reader that pins a snapshot without the lock of its slot announces, in a cache line of its own, the epoch it entered, for the few
 * instructions between reading the snapshot's pointer and counting itself in its refcount. A snapshot nobody holds is not freed at once but retired with the epoch it left, and freed
 * when no reader announces an epoch up to it and none holds it: a reader that read the pointer before the swap cannot find the memory gone. A reader that counts itself in a snapshot
 * that is retired gives its count back and reads the pointer again.
 */
#define SIFT_EPOCH_ACTIVE_BIT		(UINT64CONST(1) << 63)

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftEpochSlot
{
	pg_atomic_uint64 epoch;		/* 0: not in a pin; else the epoch entered | SIFT_EPOCH_ACTIVE_BIT */
	char		pad[PG_CACHE_LINE_SIZE - sizeof(pg_atomic_uint64)];
} SiftEpochSlot;

StaticAssertDecl(sizeof(SiftEpochSlot) == PG_CACHE_LINE_SIZE, "the epoch of a backend occupies one cache line");

/* What a reader copies out of line 0 of a slot */
typedef struct SiftShmIndexMeta
{
	RelFileLocator locator;
	uint32		state_flags;	/* SIFT_SHM_SLOT_* */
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
	uint32		vm_all_visible_vblocks;	/* sift_table: the vblocks of the visibility map that are all visible and all frozen, and the vblocks it spans, as of the last VACUUM */
	uint32		vm_all_frozen_vblocks;
	uint64		l0_count_plus_one; /* exact for a valid version, its predecessor when held; zero when unknown */
	uint64		vm_total_vblocks;
} SiftShmIndexMeta;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftShmIndexSlot
{
	/* line 0: the seqlock (even: stable, odd: a writer is in it) and the meta */
	pg_atomic_uint64 seq;
	SiftShmIndexMeta meta;

	/* line 1: the snapshot of the manifest in the dsa_area (InvalidDsaPointer: none), the use clock, the lock that the readers beyond the epoch slots take to pin the snapshot and the writer takes to swap it */
	pg_atomic_uint64 current_snap_dp;
	pg_atomic_uint64 last_used_tick;
	pg_atomic_uint64 snap_hits;	/* the pins of the snapshot that found it, and those that did not, since the slot was taken by its index (sift.status shm_hit_pct) */
	pg_atomic_uint64 snap_misses;
	pg_atomic_uint64 building;	/* the newest manifest version a reader makes the snapshot of, 0 for none since the slot last lost its snapshot: the other readers of it make none */
	LWLock		build_lock;
	uint32		holds;			/* the commits of the index that hold the slot and have not let it go (build_lock) */
	char		pad_line1[PG_CACHE_LINE_SIZE - 5 * sizeof(pg_atomic_uint64) - sizeof(LWLock) - sizeof(uint32)];
} SiftShmIndexSlot;

/*
 * The virtual blocks a backend may still put rows in (core/f2/vm_xlog.h): a backend that inserts into a sift_table reserves a run of vblocks and keeps one slot for it, [lo, hi) with lo
 * the vblock it fills now. VACUUM marks a vblock all visible only below the least lo of the table, because a row that has not been written yet may still come to it. A slot is
 * taken until its run is used up, and is idle (SIFT_TID_LEASE_IDLE) from the end of a transaction of the backend to its next row: an idle slot is taken by any backend that finds none free and by VACUUM of its table, and the backend that comes back finds it gone and
 * takes a new run, so a pooled backend that sits idle on a connection holds nothing back. A slot is claimed in two steps: while it is CLAIMING a reader retries the slot. A backend that
 * inserts with no slot (all are taken) is counted instead, in the bucket of its table, and while there is one VACUUM sets no bit of the tables of that bucket: the vblocks it fills are in no slot to be found.
 * A backend that wakes its lease checks the seq it claimed it with and takes it back from idle in one step, so that a lease taken in between is never used. A reader of a slot reads its seq before its owner and again after its locator and lo: a slot that was claimed in between is retried.
 */
#define SIFT_SHM_TID_LEASES			4096
#define SIFT_SHM_TID_UNLEASED		4096	/* the buckets of the tables that runs of vblocks with no slot are counted in */
#define SIFT_TID_LEASE_CLAIMING		UINT32_MAX
#define SIFT_TID_LEASE_IDLE			(1U << 30)	/* a flag of the owner: its backend is between transactions and its lease may be taken by another backend, or by VACUUM, which then no longer waits for it */

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftShmTidLease
{
	pg_atomic_uint32 owner;		/* 0: free; else the proc number + 1 of the backend, or SIFT_TID_LEASE_CLAIMING */
	RelFileLocator locator;
	pg_atomic_uint64 lo;
	pg_atomic_uint64 seq;		/* one more for each claim of the slot, before its locator is written */
} SiftShmTidLease;

StaticAssertDecl(sizeof(SiftShmTidLease) == PG_CACHE_LINE_SIZE, "a vblock lease is a cache line of its own");
StaticAssertDecl(offsetof(SiftShmTidLease, lo) == 16, "lo of a vblock lease sits at byte 16");

StaticAssertDecl(offsetof(SiftShmIndexSlot, current_snap_dp) == PG_CACHE_LINE_SIZE, "line 0 of a slot of the manifest registry is one cache line");
StaticAssertDecl(sizeof(SiftShmIndexSlot) == 2 * PG_CACHE_LINE_SIZE, "a slot of the manifest registry is two cache lines");

/* The snapshot of a manifest in the dsa_area: line 0 is what readers and the registry change (the counts, the bytes the lists add), the lines after it never change once it is published */
typedef struct SiftShmManifestSnap
{
	pg_atomic_uint32 refcount;	/* the registry and every reader that pinned it */
	pg_atomic_uint32 retired;	/* 1 once the registry let go of it: a reader that counts itself in it gives the count back */
	pg_atomic_uint64 snap_bytes;	/* the bytes charged to the manifest pool for this snapshot, its lists included */
	char		pad_mutable[PG_CACHE_LINE_SIZE - 2 * sizeof(pg_atomic_uint32) - sizeof(pg_atomic_uint64)];
	RelFileLocator locator;		/* the index it is the snapshot of: a slot that was given to another index while a reader looked it up hands that reader this one's */
	uint32		flags;
	uint64		snap_uid;		/* monotonic cluster-wide UID preventing ABA UAF on DSA address reuse */
	uint64		retire_epoch;	/* the epoch it was retired in (retire_lock) */
	dsa_pointer retire_next;	/* the next snapshot retired and not freed yet (retire_lock) */
	uint64		manifest_version;
	uint64		scope_dir_gen;
	uint32		npartitions;
	uint32		nscopes;
	dsa_pointer part_entries_dp;	/* npartitions entries of part_entry_size bytes */
	dsa_pointer part_lists_dp;	/* pg_atomic_uint64[npartitions]: the dsa_pointer of the list of a partition, InvalidDsaPointer until a query reads it */
	dsa_pointer scopes_dp;		/* nscopes entries of scope_entry_size bytes */
	uint32		part_entry_size;
	uint32		scope_entry_size;
	dsa_pointer self_dp;
	uint64		base_bytes;		/* the bytes charged when the snapshot was made (the lists are charged one by one) */
} SiftShmManifestSnap;

StaticAssertDecl(offsetof(SiftShmManifestSnap, locator) == PG_CACHE_LINE_SIZE, "what a snapshot changes is one cache line, apart from what it never changes");

/* What a commit publishes besides the meta: the entries are copied into the snapshot */
typedef struct SiftShmSnapSpec
{
	uint64		manifest_version;
	uint64		scope_dir_gen;
	uint32		npartitions;
	uint32		nscopes;
	const void *part_entries;
	uint32		part_entry_size;
	const void *scopes;
	uint32		scope_entry_size;
	int			(*part_order) (const void *, const void *);
	bool		(*same_part_list) (const void *, const void *);
} SiftShmSnapSpec;

typedef struct SiftShmManifestStats
{
	uint32		slots_valid;
	uint32		snaps_live;
	uint64		snap_bytes;		/* charged to the manifest pool for the live snapshots */
	uint32		area_users;		/* backends attached to the dsa_area */
	uint32		epochs_active;	/* backends inside a pin */
	uint64		area_bytes;		/* what the dsa_area holds from the system, as this backend sees it (0: not attached) */
	uint64		evictions;
	uint64		list_copies;	/* the part lists copied into the area */
} SiftShmManifestStats;

/* Whether the registry is used: sift.shared_cache_kb is above 0 and the server is not in recovery */
extern bool sift_shm_manifest_enabled(void);

/* Copies the meta of the index into *out without a lock; false: the registry does not know it (or holds it quarantined) */
extern bool sift_shm_manifest_peek(const RelFileLocator *locator, SiftShmIndexMeta *out);

/*
 * Publishes the meta of an index (the commit of a manifest) and, where snap is not NULL, the snapshot that goes with it: the snapshot replaces the one the slot had, which is freed
 * when its last reader lets go. False where snap was given and the ledger refused its bytes: the meta is published without a snapshot and readers load the manifest themselves.
 * One reader makes the snapshot of a version: the others that come while it does, or after, make none and are told false, and the slot never takes a second snapshot of the version it holds one of.
 */
extern bool sift_shm_manifest_publish(const SiftShmIndexMeta *meta, const SiftShmSnapSpec *snap);

/* The area of the snapshots attached by a commit before it locks Block 0, so that its hold never maps a segment with the buffer locked (nothing where the registry is off) */
extern void sift_shm_manifest_attach(void);
/*
 * An index that is committing version `version` of its manifest, before Block 0 changes: the registry serves no snapshot of it and takes no older version of it until the commit publishes, even if
 * the publication fails. True when the slot counts the hold, which the commit then lets go once with sift_shm_manifest_hold_end or sift_shm_manifest_unhold
 */
extern bool sift_shm_manifest_hold(const RelFileLocator *locator, uint64 version, uint64 *previous_l0);
/*
 * The hold of a commit of `version` that published, or that found Block 0 moved past it by another commit (whose hold, of a version no older, still guards the slot), is let go and the slot stays as
 * it is; a slot no longer held at `version` (published, invalidated, or held at a newer version) counts no hold of it
 */
extern void sift_shm_manifest_hold_end(const RelFileLocator *locator, uint64 version);
/*
 * The hold of a commit that failed before Block 0 changed is let go: the last one of a slot still held at `version` puts it out of service until a reader publishes the version on disk, and a hold of
 * another commit, of this version or a newer one, is never undone; nothing is attached or raised (an error is being handled)
 */
extern void sift_shm_manifest_unhold(const RelFileLocator *locator, uint64 version);

/* The index is no longer what the registry says (DROP, REINDEX, a damaged manifest): readers find nothing, the snapshot is released, the lease slot of the file (core/shm/lease.h) is given up; quarantine keeps the slot as one that is not to be trusted */
extern void sift_shm_manifest_invalidate(const RelFileLocator *locator, bool quarantine);
/* Committed relation drop cleanup: same invalidation plus drop-only listeners (e.g. row-lock cleanup on DROP/committed rewrite) */
extern void sift_shm_manifest_drop_rel(const RelFileLocator *locator);
/* The same for the abort of a (sub)transaction: it attaches nothing and raises nothing; a snapshot it cannot retire in the area this backend holds goes with the next writer of the slot */
extern void sift_shm_manifest_forget(const RelFileLocator *locator);

/* The database is gone (DROP DATABASE, DROP EXTENSION): the slots of its indexes and their lease slots are given up, and their snapshots released */
extern void sift_shm_manifest_invalidate_db(Oid db);

/* The pins of the snapshot of the index that found it and that did not, since the registry took the index; false: the registry has no slot for it */
extern bool sift_shm_manifest_pin_stat(const RelFileLocator *locator, uint64 *hits, uint64 *misses);

/* The same over every index the registry holds now (a slot given to another index starts its counts again) */
extern void sift_shm_manifest_pin_totals(uint64 *hits, uint64 *misses);

/* Pins the snapshot of the index until sift_shm_snap_unpin (or the end of the transaction, which warns of a pin left); NULL: there is none (or the slot went to another index meanwhile) */
extern const SiftShmManifestSnap *sift_shm_snap_pin(const RelFileLocator *locator);
extern const SiftShmManifestSnap *sift_shm_snap_pin_version(const RelFileLocator *locator, uint64 version);
extern void sift_shm_snap_unpin(const SiftShmManifestSnap *snap);

/* Cache-lifetime pin (not bound to CurrentResourceOwner; drained automatically on backend exit before dsa_detach) for zero-copy SiftPlanSnapshot reads */
extern const SiftShmManifestSnap *sift_shm_snap_pin_cache(const RelFileLocator *locator, uint64 version);
extern void sift_shm_snap_unpin_cache(const SiftShmManifestSnap *snap);

/* Invalidation listener hooks (e.g. unified block_cache invalidation on DROP/REINDEX/DROP DATABASE without circular link deps) */
typedef void (*SiftShmInvalidateRelFn) (const RelFileLocator *locator);
typedef void (*SiftShmInvalidateDbFn) (Oid db);
extern void sift_shm_manifest_register_invalidator(SiftShmInvalidateRelFn on_rel, SiftShmInvalidateDbFn on_db);
extern void sift_shm_manifest_register_drop(SiftShmInvalidateRelFn on_rel, SiftShmInvalidateDbFn on_db);

/* The partition entries, the scope entries and the lists of a pinned snapshot, as addresses of this backend */
extern const void *sift_shm_snap_part_entries(const SiftShmManifestSnap *snap);
extern const void *sift_shm_snap_scopes(const SiftShmManifestSnap *snap);

/*
 * The list of partition p of a pinned snapshot: NULL until sift_shm_snap_part_list_install publishes one. A published list is never written again, so a reader needs no lock and no check
 * of its own. Install copies bytes of data into a list of the pool (charged to the pool and counted in the snapshot) and publishes it whole; the first backend to ask makes the list, the ones that ask while it does return true and make none; false when the pool has no room.
 */
extern const void *sift_shm_snap_part_list(const SiftShmManifestSnap *snap, uint32 p);
/*
 * The snapshot of the index when it is of manifest version `version`, read inside an epoch: fn runs on it with no count taken in its refcount (no write to a line that readers share), and the snapshot is
 * not freed until fn returns. fn must be short, take no lock of the registry and not call back into it, save to install a list: one the pool had no room for has the coldest snapshots
 * evicted once the epoch is left, and fn runs once more. False where the registry has no snapshot of that version.
 */
typedef void (*SiftShmSnapFn) (const SiftShmManifestSnap *snap, void *arg);
extern bool sift_shm_snap_with_epoch(const RelFileLocator *locator, uint64 version, SiftShmSnapFn fn, void *arg);
extern bool sift_shm_snap_part_list_install(const SiftShmManifestSnap *snap, uint32 p, const void *data, Size bytes);

extern void sift_shm_manifest_stats(SiftShmManifestStats *stats);

/* The lease slot of this backend for the table (a free one, else an idle one of any backend), with the seq it was claimed at, or -1 where the registry has none and cannot be had (the caller decides what that costs) */
extern int	sift_shm_tid_lease_acquire(const RelFileLocator *locator, uint64 *seq);
extern void sift_shm_tid_lease_set(int slot, uint64 lo);
/* The transaction of the backend ended: the slot may be taken by others; wake: its next row, false when it was taken meanwhile (the run is no longer protected and is not to be used); release: at once, whatever its state, if it is still this backend's */
extern void sift_shm_tid_lease_idle(int slot);
extern bool sift_shm_tid_lease_wake(int slot, uint64 seq);
extern void sift_shm_tid_lease_release(int slot, uint64 seq);
/* A backend takes up (delta 1) or lets go of (-1) a run of vblocks of the table with no slot of the registry; the count is taken before the run is, so that VACUUM that sees the run sees the count. False, and nothing counted, where the registry cannot be had: VACUUM sets no bit there */
extern bool sift_shm_tid_unleased(const RelFileLocator *locator, int delta);
/* The vblock below which no backend may still put a row (the least lo of the leases of the table, at most next_vblock; the idle leases of the table are taken away); false where the registry cannot be had */
extern uint64 sift_shm_tid_vm_changes(const RelFileLocator *locator, uint32 stripe, bool record);
extern bool sift_shm_tid_lease_floor(const RelFileLocator *locator, uint64 next_vblock, uint64 *floor);
extern void sift_shm_tid_vm_orphan_note(const RelFileLocator *locator);
extern uint32 sift_shm_tid_vm_orphan_read(const RelFileLocator *locator);
/* Drops the orphan count VACUUM read (seen) once it swept every vblock: false when an orphan was noted since, whose mark the meta then keeps */
extern bool sift_shm_tid_vm_orphan_clear(const RelFileLocator *locator, uint32 seen);

#ifdef SIFT_TESTING
/* A reader that found the slot of `looked_up` and pins it for `expected`: the slot went to another index between the two */
extern const SiftShmManifestSnap *sift_shm_snap_pin_found_for(const RelFileLocator *looked_up, const RelFileLocator *expected);
/* This backend announces an epoch as one inside a pin does; only its exit (or a pin) takes it back */
extern void sift_shm_manifest_announce_epoch(void);
/* Simulates post-WAL manifest_drop_snap fault on tail-backed in-place commits when the slot holds a snapshot. */
extern void sift_shm_manifest_test_tail_fault(const RelFileLocator *locator);
#endif

#endif
