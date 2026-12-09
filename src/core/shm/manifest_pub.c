/*
 * core/shm/manifest_pub.c - the writers of the slots of the registry of the manifests (core/shm/manifest.h): hold, publish and invalidate. A slot has one writer at a time, by its build_lock; the writer of an index
 * the registry already holds takes that lock alone, and the one that gives an index a slot (or takes one from another index) takes claim_lock to choose it.
 * A commit that frees blocks holds the slot of its index before Block 0 changes (sift_shm_manifest_hold): from then on the registry serves no snapshot of the index, and a meta of an older version is
 * not published over the slot, so a reader that comes after the commit reads Block 0 and never the blocks the commit freed, whether the publication that follows is late or fails.
 */
#include "postgres.h"

#include "access/xlog.h"
#include "miscadmin.h"
#include "storage/ipc.h"

#include "core/shm/dsmreg.h"
#include "core/cachebudget.h"
#include "core/dispatch.h"
#include "core/shm/budget.h"
#include "core/shm/lease.h"
#include "core/shm/manifest_int.h"

typedef enum Steady
{
	STEADY_NO,					/* the index has no slot that is live (or none that is not being changed by a writer that chooses slots): claim_lock decides */
	STEADY_REFUSED,
	STEADY_WRITTEN
} Steady;

typedef enum SnapWrite
{
	SNAP_HOLD,
	SNAP_META,
	SNAP_BUILD
} SnapWrite;

/* What a slot costs to give up: a dead one nothing, a live one its cache; a quarantined one is not given up, it keeps the index from being trusted */
static int
slot_value(SiftShmIndexSlot *s)
{
	return (s->meta.state_flags & SIFT_SHM_SLOT_DEAD) ? 0 : 1;
}

/* The slot of the locator in the probe window, or NULL (claim_lock held) */
static SiftShmIndexSlot *
slot_find(Table *t, const RelFileLocator *loc)
{
	for (int i = 0; i < SIFT_SHM_MANIFEST_PROBES; i++)
	{
		SiftShmIndexSlot *s = sift_shm_slot_at(t, loc, i);

		if (s->meta.state_flags == SIFT_SHM_SLOT_EMPTY)
			break;
		if (RelFileLocatorEquals(s->meta.locator, *loc))
			return s;
	}
	return NULL;
}

/* The slot of the locator for a writer (claim_lock held): the one it has, an empty one, or the one a full probe window gives up (a dead one first, then the least recently used); NULL when the window holds nothing but quarantined indexes */
static SiftShmIndexSlot *
slot_claim(Table *t, const RelFileLocator *loc)
{
	SiftShmIndexSlot *victim = NULL;

	for (int i = 0; i < SIFT_SHM_MANIFEST_PROBES; i++)
	{
		SiftShmIndexSlot *s = sift_shm_slot_at(t, loc, i);

		if (s->meta.state_flags == SIFT_SHM_SLOT_EMPTY || RelFileLocatorEquals(s->meta.locator, *loc))
			return s;
		if (s->meta.state_flags & SIFT_SHM_SLOT_QUARANTINED)
			continue;
		if (victim == NULL || slot_value(s) < slot_value(victim) ||
			(slot_value(s) == slot_value(victim) && pg_atomic_read_u64(&s->last_used_tick) < pg_atomic_read_u64(&victim->last_used_tick)))
			victim = s;
	}
	if (victim != NULL && slot_value(victim) > 0)
		sift_shm_note_eviction(SIFT_SHM_MANIFEST, 1);
	return victim;
}

/*
 * The area a writer retires the snapshot of the slot in, attached before anything changes so that the snapshot can go (claim_lock held); NULL where the slot has no snapshot or the area
 * cannot be had in the mode. The abort of a transaction takes only the area it holds (SIFT_SHM_AREA_HELD raises nothing, so claim_lock is let go on every path); the snapshot of a dead
 * slot goes with the next writer that attaches
 */
static dsa_area *
area_for_drop(Table *t, SiftShmIndexSlot *s, SiftShmAreaMode mode)
{
	if (pg_atomic_read_u64(&s->current_snap_dp) == InvalidDsaPointer)
		return NULL;
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "manifest_drop_snap") != NULL)
		return NULL;
#endif
	return sift_shm_area_attach(t, mode);
}

/* The same for a writer that replaces the snapshot: it fails while the snapshot cannot go */
static dsa_area *
area_to_replace(Table *t, SiftShmIndexSlot *s)
{
	dsa_area   *a = area_for_drop(t, s, SIFT_SHM_AREA_ATTACH);

	if (a != NULL || pg_atomic_read_u64(&s->current_snap_dp) == InvalidDsaPointer)
		return a;
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "manifest_drop_snap") != NULL)
		ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("sift test: the snapshot of the slot cannot be dropped (manifest_drop_snap)")));	/* check-errors: allow */
#endif
	ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("sift: the area of the manifest snapshots cannot be attached"),
					errhint("Shared memory is short; the snapshots are held until a session that can attach the area drops them.")));
}

/* A snapshot a writer took out of a slot is retired in the area the writer held attached when it took it: the last backend to leave the area frees only the snapshots the slots still hold */
static void
retire_if_any(Table *t, dsa_area *a, dsa_pointer dp)
{
	Assert(dp == InvalidDsaPointer || a != NULL);
	if (dp != InvalidDsaPointer)
		sift_shm_snap_retire(t, a, dp);
}

/* A snapshot of the version the slot already holds one of: the readers that load a version at once would replace each other's, and drop the lists the first one installed */
static bool
same_snapshot(const SiftShmIndexSlot *s, const SiftShmIndexMeta *meta)
{
	return (s->meta.state_flags & meta->state_flags & SIFT_SHM_SLOT_HAS_SNAP) && s->meta.manifest_version == meta->manifest_version;
}

/* Whether the slot of the writer is no slot to write the meta to (build_lock held): there is none, the index is quarantined in it, or it holds, valid or held, a newer version of the index or a snapshot of this one */
static bool
slot_refuses(const SiftShmIndexSlot *s, const SiftShmIndexMeta *meta)
{
	if (s == NULL)
		return true;
	if (!RelFileLocatorEquals(s->meta.locator, meta->locator))
		return false;
	return (s->meta.state_flags & SIFT_SHM_SLOT_QUARANTINED) ||
		((s->meta.state_flags & (SIFT_SHM_SLOT_VALID | SIFT_SHM_SLOT_HELD)) && (s->meta.manifest_version > meta->manifest_version || same_snapshot(s, meta)));
}

/* The slot goes to the index of the locator: the pins it counted were another index's */
static void
slot_adopt(SiftShmIndexSlot *s, const RelFileLocator *locator)
{
	if (RelFileLocatorEquals(s->meta.locator, *locator))
		return;
	pg_atomic_write_u64(&s->snap_hits, 0);
	pg_atomic_write_u64(&s->snap_misses, 0);
	pg_atomic_write_u64(&s->building, 0);
	s->holds = 0;
}

/* A meta with no snapshot of the version the slot has the snapshot of (the counters of a VACUUM, the flags of a TTL): the snapshot is of the version, and stays */
static bool
keeps_snapshot(const SiftShmIndexSlot *s, const SiftShmIndexMeta *m)
{
	return (m->state_flags & (SIFT_SHM_SLOT_VALID | SIFT_SHM_SLOT_HAS_SNAP)) == SIFT_SHM_SLOT_VALID && (s->meta.state_flags & SIFT_SHM_SLOT_HAS_SNAP) &&
		RelFileLocatorEquals(s->meta.locator, m->locator) && s->meta.manifest_version == m->manifest_version;
}

/* The snapshot of a slot, swapped out under the build_lock of the slot: the dsa_pointer the slot had */
static dsa_pointer
sift_shm_slot_swap_snap(SiftShmIndexSlot *s, dsa_pointer dp)
{
	dsa_pointer old;

	LWLockAcquire(&s->build_lock, LW_EXCLUSIVE);
	old = sift_shm_slot_set_snap(s, dp);
	LWLockRelease(&s->build_lock);
	return old;
}

/* Whether the slot is held at version `version`: its holds count the commits of that version alone */
static bool
held_at(const SiftShmIndexSlot *s, uint64 version)
{
	return (s->meta.state_flags & SIFT_SHM_SLOT_HELD) && s->meta.manifest_version == version;
}

#define TICK_EVERY		64

/* The clock moves once in TICK_EVERY publications of a backend, and the slots are marked with it as it reads: LRU does not need more, and no publication writes the line of the clock */
static uint64
sift_shm_tick(Table *t)
{
	static uint32 publications;

	if ((++publications % TICK_EVERY) == 0)
		pg_atomic_fetch_add_u64(&t->clock, 1);
	return pg_atomic_read_u64(&t->clock);
}

/*
 * The meta, and the snapshot dp when the write replaces it, go to the slot unless it refuses them; the check and the write are one hold of its build_lock (held), so a writer that holds that lock alone
 * and commits a newer version in between is not undone. The snapshot the slot had goes to *old
 */
static Steady
slot_put(Table *t, SiftShmIndexSlot *s, const SiftShmIndexMeta *meta, SnapWrite write, dsa_pointer dp, dsa_pointer *old)
{
	SiftShmIndexMeta m = *meta;

	*old = InvalidDsaPointer;
	if (slot_refuses(s, &m))
		return STEADY_REFUSED;
	slot_adopt(s, &m.locator);
	if (keeps_snapshot(s, &m))
		m.state_flags |= s->meta.state_flags & (SIFT_SHM_SLOT_HAS_SNAP | SIFT_SHM_SLOT_REUSABLE);
	else if (write != SNAP_BUILD && RelFileLocatorEquals(s->meta.locator, m.locator) &&
			 (s->meta.state_flags & SIFT_SHM_SLOT_REUSABLE))
		m.state_flags |= SIFT_SHM_SLOT_REUSABLE;
	else if (write != SNAP_HOLD || !RelFileLocatorEquals(s->meta.locator, m.locator))
		*old = sift_shm_slot_set_snap(s, dp);
	s->holds = write != SNAP_HOLD ? 0 : held_at(s, m.manifest_version) ? s->holds + 1 : 1;
	sift_shm_meta_write(s, &m);
	pg_atomic_write_u64(&s->last_used_tick, sift_shm_tick(t));
	return STEADY_WRITTEN;
}

/* The slot is dead or quarantined (flags) for the index of the locator (build_lock held) */
static void
slot_mark_locked(Table *t, SiftShmIndexSlot *s, const RelFileLocator *locator, uint32 flags)
{
	SiftShmIndexMeta m = RelFileLocatorEquals(s->meta.locator, *locator) ? s->meta : (SiftShmIndexMeta) {.locator = *locator};

	m.state_flags = flags;
	slot_adopt(s, locator);
	s->holds = 0;
	sift_shm_meta_write(s, &m);
	pg_atomic_write_u64(&s->last_used_tick, sift_shm_tick(t));
}

/* The same, its meta read and written in one hold of its build_lock */
static void
slot_mark(Table *t, SiftShmIndexSlot *s, const RelFileLocator *locator, uint32 flags)
{
	LWLockAcquire(&s->build_lock, LW_EXCLUSIVE);
	slot_mark_locked(t, s, locator, flags);
	LWLockRelease(&s->build_lock);
}

static void
slot_reclaim_tail(Table *t, SiftShmIndexSlot *s)
{
	Size		idx = (Size) (s - t->slot);
	Size		base = idx & ~(Size) (SIFT_SHM_SLOTS_PER_SHARD - 1);
	Size		next = base + ((idx - base + 1) & (SIFT_SHM_SLOTS_PER_SHARD - 1));
	SiftShmIndexMeta empty = {0};

	if (t->slot[next].meta.state_flags != SIFT_SHM_SLOT_EMPTY)
		return;
	LWLockAcquire(&s->build_lock, LW_EXCLUSIVE);
	if ((s->meta.state_flags & SIFT_SHM_SLOT_DEAD) && pg_atomic_read_u64(&s->current_snap_dp) == InvalidDsaPointer)
		sift_shm_meta_write(s, &empty);
	LWLockRelease(&s->build_lock);
}

/* The slot of the locator, found without a lock: what a caller reads of it is read again under its build_lock */
static SiftShmIndexSlot *
slot_probe(Table *t, const RelFileLocator *loc)
{
	for (int i = 0; i < SIFT_SHM_MANIFEST_PROBES; i++)
	{
		SiftShmIndexSlot *s = sift_shm_slot_at(t, loc, i);

		if (s->meta.state_flags == SIFT_SHM_SLOT_EMPTY)
			break;
		if (RelFileLocatorEquals(s->meta.locator, *loc))
			return s;
	}
	return NULL;
}

/* A writer of an index that the registry holds (valid or held, not quarantined or dead) takes the build_lock of its slot and nothing else; the snapshot it replaces is retired once the lock is let go */
static Steady
write_steady(Table *t, dsa_area *a, const SiftShmIndexMeta *m, SnapWrite write, dsa_pointer dp)
{
	SiftShmIndexSlot *s = slot_probe(t, &m->locator);
	dsa_pointer old;
	Steady		steady;

#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL)
		return STEADY_NO;
#endif
	if (s == NULL)
		return STEADY_NO;
	LWLockAcquire(&s->build_lock, LW_EXCLUSIVE);
	if (!RelFileLocatorEquals(s->meta.locator, m->locator) || !(s->meta.state_flags & (SIFT_SHM_SLOT_VALID | SIFT_SHM_SLOT_HELD)) ||
		(s->meta.state_flags & SIFT_SHM_SLOT_QUARANTINED) ||
		(write != SNAP_HOLD && !(write == SNAP_META && (s->meta.state_flags & SIFT_SHM_SLOT_REUSABLE)) &&
		 a == NULL && pg_atomic_read_u64(&s->current_snap_dp) != InvalidDsaPointer))
	{
		LWLockRelease(&s->build_lock);
		return STEADY_NO;
	}
	steady = slot_put(t, s, m, write, dp, &old);
	LWLockRelease(&s->build_lock);
	retire_if_any(t, a, old);
	return steady;
}

/* The slot of the index is chosen under its shard claim lock; the snapshot it had is retired after the lock is let go */
static Steady
publish_claimed(Table *t, dsa_area *a, const SiftShmIndexMeta *m, SnapWrite write, dsa_pointer dp)
{
	LWLock	   *claim_lock = &t->claim[sift_shm_claim_shard(&m->locator)].lock;
	SiftShmIndexSlot *s;
	dsa_pointer old;
	dsa_area   *drop_area;
	Steady		steady;
	bool		may_drop;
	uint32		holdoff;

	LWLockAcquire(claim_lock, LW_EXCLUSIVE);
	s = slot_claim(t, &m->locator);
	if (slot_refuses(s, m))
	{
		LWLockRelease(claim_lock);
		return STEADY_REFUSED;
	}
	/* SNAP_HOLD on the index's own slot keeps its snapshot in place, so only a write that may replace or evict a snapshot needs the area attached before build_lock */
	may_drop = write != SNAP_HOLD || !RelFileLocatorEquals(s->meta.locator, m->locator);
	holdoff = InterruptHoldoffCount;
	/* the build_lock is taken with the area attached wherever the slot has a snapshot to drop: a writer that holds only a build_lock may publish one after area_for_drop looked */
	PG_TRY();
	{
		drop_area = may_drop ? area_to_replace(t, s) : NULL;
		for (;;)
		{
			LWLockAcquire(&s->build_lock, LW_EXCLUSIVE);
			if (!may_drop || drop_area != NULL || a != NULL || pg_atomic_read_u64(&s->current_snap_dp) == InvalidDsaPointer)
				break;
			LWLockRelease(&s->build_lock);
			drop_area = area_to_replace(t, s);
		}
	}
	PG_CATCH();
	{
		InterruptHoldoffCount = holdoff;
		LWLockRelease(claim_lock);
		if (dp != InvalidDsaPointer)
			sift_shm_snap_free(a, dsa_get_address(a, dp));
		PG_RE_THROW();
	}
	PG_END_TRY();
	steady = slot_put(t, s, m, write, dp, &old);
	LWLockRelease(&s->build_lock);
	LWLockRelease(claim_lock);
	retire_if_any(t, drop_area != NULL ? drop_area : a, old);
	return steady;
}

void
sift_shm_manifest_attach(void)
{
	Table	   *t;

	if (sift_shm_manifest_enabled() && (t = sift_shm_registry()) != NULL)
		(void) sift_shm_area_attach(t, SIFT_SHM_AREA_ATTACH);
}

bool
sift_shm_manifest_hold(const RelFileLocator *locator, uint64 version)
{
	Table	   *t;
	SiftShmIndexMeta m = {.locator = *locator,.manifest_version = version,.state_flags = SIFT_SHM_SLOT_HELD};
	Steady		steady;

	if (!sift_shm_manifest_enabled() || (t = sift_shm_registry()) == NULL)
		return false;
	sift_xact_track_file(locator);
	if ((steady = write_steady(t, NULL, &m, SNAP_HOLD, InvalidDsaPointer)) == STEADY_NO)
		steady = publish_claimed(t, NULL, &m, SNAP_HOLD, InvalidDsaPointer);
	return steady == STEADY_WRITTEN;
}

/* The reader that is to make the snapshot of the version: the first one to claim it since the slot lost its snapshot. An index with no slot yet has none to claim: claim_lock gives it one */
static bool
build_claimed(Table *t, const SiftShmIndexMeta *meta)
{
	SiftShmIndexSlot *s = slot_probe(t, &meta->locator);
	uint64		b;

	if (s == NULL)
		return true;
	b = pg_atomic_read_u64(&s->building);
	while (b < meta->manifest_version)
		if (pg_atomic_compare_exchange_u64(&s->building, &b, meta->manifest_version))
			return true;
	return false;
}

/* The build this backend claimed and has not installed: given back when the snapshot is not installed, or at an exit that no PG_FINALLY sees (FATAL) */
static struct
{
	Table	   *t;				/* NULL: none */
	RelFileLocator locator;
	uint64		version;
	bool		exit_set;
}			claim;

/* A reader that claimed the build of the version and did not install it gives the claim back: the next reader makes the snapshot */
static void
build_release(int code pg_attribute_unused(), Datum arg pg_attribute_unused())
{
	SiftShmIndexSlot *s = claim.t != NULL ? slot_probe(claim.t, &claim.locator) : NULL;
	uint64		b = claim.version;

	if (s != NULL)
		(void) pg_atomic_compare_exchange_u64(&s->building, &b, 0);
	claim.t = NULL;
}

static void
claim_note(Table *t, const SiftShmIndexMeta *meta)
{
	if (!claim.exit_set)
		sift_shm_register_before_exit(build_release, (Datum) 0);
	claim.exit_set = true;
	claim.locator = meta->locator;
	claim.version = meta->manifest_version;
	claim.t = t;
}

static void
reuse_part_lists(dsa_area *a, SiftShmManifestSnap *next, const SiftShmManifestSnap *prev, const SiftShmSnapSpec *spec)
{
	const char *left = dsa_get_address(a, prev->part_entries_dp);
	const char *right = dsa_get_address(a, next->part_entries_dp);
	pg_atomic_uint64 *src = dsa_get_address(a, prev->part_lists_dp);
	pg_atomic_uint64 *dst = dsa_get_address(a, next->part_lists_dp);
	Size		stride = spec->part_entry_size;
	Size		bytes = 0;

	for (uint32 i = 0, j = 0; i < prev->npartitions && j < next->npartitions;)
	{
		const void *from = left + i * stride;
		const void *to = right + j * stride;
		int			order = spec->part_order(from, to);

		if (order == 0 && spec->same_part_list(from, to))
		{
			dsa_pointer lp = pg_atomic_read_u64(&src[i]);

			if (lp != InvalidDsaPointer && lp != SIFT_LIST_INSTALLING)
			{
				pg_read_barrier();
				bytes += sift_shm_list_ref(a, lp);
				pg_atomic_write_u64(&dst[j], lp);
			}
		}
		i += order <= 0;
		j += order >= 0;
	}
	pg_atomic_fetch_add_u64(&next->snap_bytes, bytes);
}

static void
inherit_part_lists(Table *t, dsa_area *a, const SiftShmIndexMeta *meta, const SiftShmSnapSpec *spec, dsa_pointer dp)
{
	SiftShmIndexSlot *s = slot_probe(t, &meta->locator);
	const SiftShmManifestSnap *prev;

	if (s == NULL || spec->part_order == NULL || (prev = sift_shm_snap_ref(t, s, a)) == NULL)
		return;
	if (RelFileLocatorEquals(prev->locator, meta->locator) && prev->manifest_version < spec->manifest_version &&
		prev->part_entry_size == spec->part_entry_size)
		reuse_part_lists(a, dsa_get_address(a, dp), prev, spec);
	sift_shm_snap_unpin(prev);
}

static Steady
publish_built(Table *t, const SiftShmIndexMeta *meta, const SiftShmSnapSpec *spec, dsa_pointer *dp)
{
	dsa_area   *a = sift_shm_area_attach(t, spec != NULL ? SIFT_SHM_AREA_CREATE : SIFT_SHM_AREA_ATTACH);
	SnapWrite	write = spec == NULL ? SNAP_META : SNAP_BUILD;
	Steady		steady;
	SiftShmIndexMeta m = *meta;

	if (spec != NULL && a != NULL)
	{
		*dp = sift_shm_snap_build(t, a, &meta->locator, spec);
		if (*dp != InvalidDsaPointer)
		{
			PG_TRY();
			{
				inherit_part_lists(t, a, meta, spec, *dp);
			}
			PG_CATCH();
			{
				sift_shm_snap_free(a, dsa_get_address(a, *dp));
				PG_RE_THROW();
			}
			PG_END_TRY();
		}
	}
	m.state_flags = SIFT_SHM_SLOT_VALID | (RecoveryInProgress() ? SIFT_SHM_SLOT_STANDBY : 0);
	if (*dp != InvalidDsaPointer)
		m.state_flags |= SIFT_SHM_SLOT_HAS_SNAP | (spec->part_order != NULL ? SIFT_SHM_SLOT_REUSABLE : 0);
	steady = write_steady(t, a, &m, write, *dp);
	if (steady == STEADY_NO)
		steady = publish_claimed(t, a, &m, write, *dp);
	if (steady == STEADY_REFUSED && *dp != InvalidDsaPointer)
		sift_shm_snap_free(a, dsa_get_address(a, *dp));
	return steady;
}

bool
sift_shm_manifest_publish(const SiftShmIndexMeta *meta, const SiftShmSnapSpec *spec)
{
	Table	   *t;
	dsa_pointer dp = InvalidDsaPointer;
	volatile bool installed = false;

	if ((meta->state_flags & SIFT_SHM_SLOT_PRIVATE) != 0 || !sift_shm_manifest_enabled() || (t = sift_shm_registry()) == NULL)
		return false;
	sift_xact_track_file(&meta->locator);
	if (spec != NULL && !build_claimed(t, meta))
		return false;
	if (spec != NULL)
		claim_note(t, meta);
	PG_TRY();
	{
		installed = publish_built(t, meta, spec, &dp) == STEADY_WRITTEN && (spec == NULL || dp != InvalidDsaPointer);
	}
	PG_FINALLY();
	{
		if (!installed)
			build_release(0, (Datum) 0);
		claim.t = NULL;
	}
	PG_END_TRY();
	return installed;
}

#define MAX_INVALIDATORS 8
static struct
{
	SiftShmInvalidateRelFn on_rel;
	SiftShmInvalidateDbFn on_db;
	bool		drop_only;
} invalidators[MAX_INVALIDATORS];
static int ninvalidators;

static void
register_invalidator(SiftShmInvalidateRelFn on_rel, SiftShmInvalidateDbFn on_db, bool drop_only)
{
	for (int i = 0; i < ninvalidators; i++)
		if (invalidators[i].on_rel == on_rel && invalidators[i].on_db == on_db && invalidators[i].drop_only == drop_only)
			return;
	if (ninvalidators < MAX_INVALIDATORS)
	{
		invalidators[ninvalidators].on_rel = on_rel;
		invalidators[ninvalidators].on_db = on_db;
		invalidators[ninvalidators].drop_only = drop_only;
		ninvalidators++;
	}
}

void
sift_shm_manifest_register_invalidator(SiftShmInvalidateRelFn on_rel, SiftShmInvalidateDbFn on_db)
{
	register_invalidator(on_rel, on_db, false);
}

void
sift_shm_manifest_register_drop(SiftShmInvalidateRelFn on_rel, SiftShmInvalidateDbFn on_db)
{
	register_invalidator(on_rel, on_db, true);
}

static void
invalidate(const RelFileLocator *locator, bool quarantine, SiftShmAreaMode mode, bool committed_drop)
{
	Table	   *t;
	LWLock	   *claim_lock;
	SiftShmIndexSlot *s;
	dsa_area   *a = NULL;
	dsa_pointer old = InvalidDsaPointer;

	sift_lease_invalidate(locator);
	for (int i = 0; i < ninvalidators; i++)
		if (invalidators[i].on_rel != NULL && (!invalidators[i].drop_only || committed_drop))
			invalidators[i].on_rel(locator);
	if (!sift_shm_manifest_enabled() || (t = sift_shm_registry()) == NULL)
		return;
	claim_lock = &t->claim[sift_shm_claim_shard(locator)].lock;
	LWLockAcquire(claim_lock, LW_EXCLUSIVE);
	s = quarantine ? slot_claim(t, locator) : slot_find(t, locator);
	if (s != NULL)
	{
		slot_mark(t, s, locator, quarantine ? SIFT_SHM_SLOT_QUARANTINED : SIFT_SHM_SLOT_DEAD);
		a = area_for_drop(t, s, mode);
		if (a != NULL)
			old = sift_shm_slot_swap_snap(s, InvalidDsaPointer);
		if (!quarantine)
			slot_reclaim_tail(t, s);
	}
	LWLockRelease(claim_lock);
	retire_if_any(t, a, old);
}

void
sift_shm_manifest_invalidate(const RelFileLocator *locator, bool quarantine)
{
	invalidate(locator, quarantine, SIFT_SHM_AREA_ATTACH, false);
}

void
sift_shm_manifest_drop_rel(const RelFileLocator *locator)
{
	invalidate(locator, false, SIFT_SHM_AREA_ATTACH, true);
}

void
sift_shm_manifest_forget(const RelFileLocator *locator)
{
	invalidate(locator, false, SIFT_SHM_AREA_HELD, false);
}

/* One hold of the slot of the locator still held at `version` let go; a failed commit puts the slot out of service when it let go the last one */
static void
hold_release(const RelFileLocator *locator, uint64 version, bool failed)
{
	Table	   *t;
	SiftShmIndexSlot *s;
	LWLock	   *claim_lock;

	if (!sift_shm_manifest_enabled() || (t = sift_shm_registry()) == NULL)
		return;
	claim_lock = &t->claim[sift_shm_claim_shard(locator)].lock;
	LWLockAcquire(claim_lock, LW_EXCLUSIVE);
	if ((s = slot_find(t, locator)) != NULL)
	{
		LWLockAcquire(&s->build_lock, LW_EXCLUSIVE);
		if (RelFileLocatorEquals(s->meta.locator, *locator) && held_at(s, version) && s->holds > 0 && --s->holds == 0 && failed)
			slot_mark_locked(t, s, locator, SIFT_SHM_SLOT_DEAD);
		LWLockRelease(&s->build_lock);
	}
	LWLockRelease(claim_lock);
}

void
sift_shm_manifest_hold_end(const RelFileLocator *locator, uint64 version)
{
	hold_release(locator, version, false);
}

void
sift_shm_manifest_unhold(const RelFileLocator *locator, uint64 version)
{
	hold_release(locator, version, true);
}

#define DROP_BATCH	64

/* The slots of the indexes of the database in [from, limit) are marked dead, up to DROP_BATCH snaps collected (shard claim lock held) */
static int
drop_db_slots(Table *t, Oid db, int from, int limit, dsa_area **a, dsa_pointer *old, int *nold)
{
	int			i;

	for (i = from; i < limit && *nold < DROP_BATCH; i++)
	{
		SiftShmIndexSlot *s = &t->slot[i];
		uint32		flags = s->meta.state_flags;

		if (flags == SIFT_SHM_SLOT_EMPTY || (flags & SIFT_SHM_SLOT_DEAD) || s->meta.locator.dbOid != db)
			continue;
		slot_mark(t, s, &s->meta.locator, SIFT_SHM_SLOT_DEAD);
		if (*a == NULL)
			*a = area_for_drop(t, s, SIFT_SHM_AREA_ATTACH);
		if (*a != NULL)
			old[(*nold)++] = sift_shm_slot_swap_snap(s, InvalidDsaPointer);
		slot_reclaim_tail(t, s);
	}
	return i;
}

void
sift_shm_manifest_invalidate_db(Oid db)
{
	Table	   *t;
	dsa_area   *a = NULL;
	dsa_pointer old[DROP_BATCH];

	sift_lease_invalidate_db(db);
	for (int i = 0; i < ninvalidators; i++)
		if (invalidators[i].on_db != NULL)
			invalidators[i].on_db(db);
	if (!sift_shm_manifest_enabled() || (t = sift_shm_registry()) == NULL)
		return;
	for (int sh = 0; sh < SIFT_SHM_CLAIM_SHARDS; sh++)
	{
		int			at = sh * SIFT_SHM_SLOTS_PER_SHARD;
		int			limit = at + SIFT_SHM_SLOTS_PER_SHARD;

		while (at < limit)
		{
			int			nold = 0;

			LWLockAcquire(&t->claim[sh].lock, LW_EXCLUSIVE);
			at = drop_db_slots(t, db, at, limit, &a, old, &nold);
			LWLockRelease(&t->claim[sh].lock);
			for (int i = 0; i < nold; i++)
				retire_if_any(t, a, old[i]);
		}
	}
}

void
sift_shm_manifest_stats(SiftShmManifestStats *stats)
{
	Table	   *t = sift_shm_registry();
	SiftShmPoolStat pool;

	memset(stats, 0, sizeof(*stats));
	if (t == NULL)
		return;
	for (int i = 0; i < SIFT_SHM_MANIFEST_SLOTS; i++)
		if (t->slot[i].meta.state_flags & SIFT_SHM_SLOT_VALID)
			stats->slots_valid++;
	stats->snaps_live = pg_atomic_read_u32(&t->snaps_live);
	stats->snap_bytes = pg_atomic_read_u64(&t->snap_bytes);
	sift_shm_pool_stat(SIFT_SHM_MANIFEST, &pool);
	stats->evictions = pool.evictions;
	stats->list_copies = pg_atomic_read_u64(&t->list_copies);
	for (int i = 0; i < MaxBackends; i++)
		stats->epochs_active += pg_atomic_read_u64(&t->epoch[i].epoch) != 0;
	LWLockAcquire(&t->area_lock, LW_SHARED);
	stats->area_users = t->area_users;
	LWLockRelease(&t->area_lock);
	stats->area_bytes = sift_shm_manifest_area_bytes();
}

#define EVICT_STEP_CAP	64

typedef struct EvictCand
{
	uint32		idx;
	uint64		tick;
} EvictCand;

/* The EVICT_STEP_CAP coldest slots with a snapshot, coldest first, in one pass over the slots from the hand (an equal tick keeps the one nearer the hand): how many */
static int
evict_candidates(Table *t, const RelFileLocator *keep, EvictCand *c)
{
	uint32		hand = pg_atomic_read_u32(&t->evict_hand) & (SIFT_SHM_MANIFEST_SLOTS - 1);
	int			n = 0;

	for (uint32 k = 0; k < SIFT_SHM_MANIFEST_SLOTS; k++)
	{
		uint32		idx = (hand + k) & (SIFT_SHM_MANIFEST_SLOTS - 1);
		SiftShmIndexSlot *s = &t->slot[idx];
		uint64		tick;
		int			at;

		if (pg_atomic_read_u64(&s->current_snap_dp) == InvalidDsaPointer || (keep != NULL && RelFileLocatorEquals(s->meta.locator, *keep)))
			continue;
		tick = pg_atomic_read_u64(&s->last_used_tick);
		if (n == EVICT_STEP_CAP && tick >= c[n - 1].tick)
			continue;
		at = Min(n, EVICT_STEP_CAP - 1);
		for (; at > 0 && c[at - 1].tick > tick; at--)
			c[at] = c[at - 1];
		c[at] = (EvictCand) {idx, tick};
		n = Min(n + 1, EVICT_STEP_CAP);
	}
	return n;
}

/*
 * Clock/LRU snapshot eviction when sift_shm_reserve_shared(SIFT_SHM_MANIFEST, need) fails.
 * Reclaims already-retired snapshots first, then evicts the coldest unpinned snapshot(s)
 * (lowest last_used_tick, broken by rotating clock hand) until `need` bytes can be reserved.
 * Caller holds no registry locks.
 */
bool
sift_shm_snap_evict(Table *t, dsa_area *a, const RelFileLocator *keep, Size need)
{
	EvictCand	cand[EVICT_STEP_CAP];
	int			ncand;

	if (t == NULL || a == NULL)
		return false;
	sift_shm_reclaim_now(t, a, false);
	if (sift_shm_reserve_shared(SIFT_SHM_MANIFEST, need))
		return true;
	/* Cannot reclaim newly retired snapshots while this backend holds an active epoch. */
	if ((uint32) MyProcNumber < (uint32) MaxBackends &&
		pg_atomic_read_u64(&t->epoch[MyProcNumber].epoch) != 0)
		return false;

	pg_atomic_fetch_add_u64(&t->clock, 1);
	ncand = evict_candidates(t, keep, cand);
	for (int i = 0; i < ncand; i++)
	{
		uint32		victim = cand[i].idx;
		SiftShmIndexSlot *s = &t->slot[victim];
		dsa_pointer dp;

		if (!LWLockConditionalAcquire(&s->build_lock, LW_EXCLUSIVE))
			continue;
		dp = pg_atomic_read_u64(&s->current_snap_dp);
		if (dp != InvalidDsaPointer && (keep == NULL || !RelFileLocatorEquals(s->meta.locator, *keep)) &&
			pg_atomic_read_u32(&((SiftShmManifestSnap *) dsa_get_address(a, dp))->refcount) == 1)
		{
			SiftShmIndexMeta meta = s->meta;
			dsa_pointer old = sift_shm_slot_set_snap(s, InvalidDsaPointer);

			meta.state_flags &= ~(SIFT_SHM_SLOT_HAS_SNAP | SIFT_SHM_SLOT_REUSABLE);
			sift_shm_meta_write(s, &meta);
			LWLockRelease(&s->build_lock);
			sift_shm_snap_retire(t, a, old);
			sift_shm_note_eviction(SIFT_SHM_MANIFEST, 1);
			pg_atomic_write_u32(&t->evict_hand, (victim + 1) & (SIFT_SHM_MANIFEST_SLOTS - 1));
			if (sift_shm_reserve_shared(SIFT_SHM_MANIFEST, need))
				return true;
			continue;
		}
		LWLockRelease(&s->build_lock);
	}
	sift_shm_reclaim_now(t, a, false);
	return sift_shm_reserve_shared(SIFT_SHM_MANIFEST, need);
}

/* ---------- snapshot build, sharded retirement & cache-lifetime pins ---------- */

#define RECLAIM_BATCH	64

static inline uint32
pub_retire_shard_of(dsa_pointer dp)
{
	return (uint32) (((dp >> 6) ^ (dp >> 16)) & (SIFT_SHM_RETIRE_SHARDS - 1));
}

static int
reclaim_unlink(Table *t, SiftRetireShard *rs, dsa_area *a, bool everything, dsa_pointer *batch)
{
	uint64		oldest = everything ? UINT64_MAX : sift_shm_oldest_epoch(t);
	dsa_pointer *link = &rs->head,
				prev = InvalidDsaPointer;
	int			n = 0;

	while (*link != InvalidDsaPointer && n < RECLAIM_BATCH)
	{
		SiftShmManifestSnap *snap = dsa_get_address(a, *link);

		if (!everything && snap->retire_epoch >= oldest)
			break;
		if (everything || pg_atomic_read_u32(&snap->refcount) == 0)
		{
			batch[n++] = *link;
			if ((*link = snap->retire_next) == InvalidDsaPointer)
				rs->tail = prev;
		}
		else
		{
			prev = *link;
			link = &snap->retire_next;
		}
	}
	if (n > 0)
		pg_atomic_fetch_sub_u32(&rs->count, (uint32) n);
	return n;
}

static void
reclaim_free(dsa_area *a, const dsa_pointer *batch, int n)
{
	for (int i = 0; i < n; i++)
		sift_shm_snap_free(a, dsa_get_address(a, batch[i]));
}

void
sift_shm_reclaim_shard(Table *t, dsa_area *a, uint32 sh, bool everything, bool conditional)
{
	SiftRetireShard *rs = &t->retire[sh];
	dsa_pointer batch[RECLAIM_BATCH];
	int			n;

	if (!everything && pg_atomic_read_u32(&rs->count) == 0)
		return;
	do
	{
		if (conditional)
		{
			if (!LWLockConditionalAcquire(&rs->lock, LW_EXCLUSIVE))
				return;
		}
		else
			LWLockAcquire(&rs->lock, LW_EXCLUSIVE);
		n = reclaim_unlink(t, rs, a, everything, batch);
		LWLockRelease(&rs->lock);
		reclaim_free(a, batch, n);
	} while (n == RECLAIM_BATCH);
}

void
sift_shm_reclaim_now(Table *t, dsa_area *a, bool everything)
{
	for (uint32 sh = 0; sh < SIFT_SHM_RETIRE_SHARDS; sh++)
		sift_shm_reclaim_shard(t, a, sh, everything, false);
}

void
sift_shm_snap_retire(Table *t, dsa_area *a, dsa_pointer dp)
{
	SiftShmManifestSnap *snap = dsa_get_address(a, dp);
	uint32		sh = pub_retire_shard_of(dp);
	SiftRetireShard *rs = &t->retire[sh];
	dsa_pointer batch[RECLAIM_BATCH];
	int			n;

	pg_atomic_write_u32(&snap->retired, 1);
	pg_memory_barrier();
	LWLockAcquire(&rs->lock, LW_EXCLUSIVE);
	snap->retire_epoch = pg_atomic_fetch_add_u64(&t->global_epoch, 1);
	snap->retire_next = InvalidDsaPointer;
	if (rs->tail == InvalidDsaPointer)
		rs->head = dp;
	else
		((SiftShmManifestSnap *) dsa_get_address(a, rs->tail))->retire_next = dp;
	rs->tail = dp;
	pg_atomic_fetch_add_u32(&rs->count, 1);
	pg_atomic_sub_fetch_u32(&snap->refcount, 1);
	n = reclaim_unlink(t, rs, a, false, batch);
	LWLockRelease(&rs->lock);
	reclaim_free(a, batch, n);
	if (n == RECLAIM_BATCH)
		sift_shm_reclaim_shard(t, a, sh, false, false);
	if (n > 0)
		for (uint32 k = 0; k < SIFT_SHM_RETIRE_SHARDS; k++)
			if (k != sh && pg_atomic_read_u32(&t->retire[k].count) > 0)
				sift_shm_reclaim_shard(t, a, k, false, true);
}

dsa_pointer
sift_shm_snap_build(Table *t, dsa_area *a, const RelFileLocator *locator, const SiftShmSnapSpec *spec)
{
	Size		entries = (Size) spec->npartitions * spec->part_entry_size;
	Size		scopes = (Size) spec->nscopes * spec->scope_entry_size;
	Size		lists = (Size) spec->npartitions * sizeof(pg_atomic_uint64);
	Size		entries_at = MAXALIGN(sizeof(SiftShmManifestSnap));
	Size		scopes_at = entries_at + MAXALIGN(entries);
	Size		lists_at = scopes_at + MAXALIGN(scopes);
	Size		total = lists_at + MAXALIGN(lists);
	dsa_pointer self;
	SiftShmManifestSnap *snap;

	if (!sift_shm_reserve_shared(SIFT_SHM_MANIFEST, total) && !sift_shm_snap_evict(t, a, locator, total))
		return InvalidDsaPointer;
	/* MEM[MEM-SHM-04]: DSA manifest snapshot single contiguous alloc (charged to SIFT_SHM_MANIFEST) */
	self = dsa_allocate_extended(a, total, DSA_ALLOC_ZERO | DSA_ALLOC_NO_OOM);
	if (self == InvalidDsaPointer)
	{
		sift_shm_release_shared(SIFT_SHM_MANIFEST, total);
		return InvalidDsaPointer;
	}
	snap = dsa_get_address(a, self);
	pg_atomic_init_u32(&snap->refcount, 1);
	pg_atomic_init_u32(&snap->retired, 0);
	snap->locator = *locator;
	snap->snap_uid = pg_atomic_fetch_add_u64(&t->next_snap_uid, 1);
	snap->manifest_version = spec->manifest_version;
	snap->scope_dir_gen = spec->scope_dir_gen;
	snap->npartitions = spec->npartitions;
	snap->nscopes = spec->nscopes;
	snap->part_entry_size = spec->part_entry_size;
	snap->scope_entry_size = spec->scope_entry_size;
	snap->part_entries_dp = entries > 0 ? self + entries_at : InvalidDsaPointer;
	snap->part_lists_dp = lists > 0 ? self + lists_at : InvalidDsaPointer;
	snap->scopes_dp = scopes > 0 ? self + scopes_at : InvalidDsaPointer;
	snap->self_dp = self;
	snap->base_bytes = total;
	pg_atomic_init_u64(&snap->snap_bytes, total);
	if (entries > 0)
		memcpy((char *) snap + entries_at, spec->part_entries, entries);
	if (scopes > 0)
		memcpy((char *) snap + scopes_at, spec->scopes, scopes);
	for (uint32 p = 0; p < spec->npartitions; p++)
		pg_atomic_init_u64(&((pg_atomic_uint64 *) ((char *) snap + lists_at))[p], InvalidDsaPointer);
	pg_atomic_fetch_add_u32(&t->snaps_live, 1);
	pg_atomic_fetch_add_u64(&t->snap_bytes, total);
	return self;
}
