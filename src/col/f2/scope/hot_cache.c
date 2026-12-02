/*
 * col/f2/scope/hot_cache.c - cross-query LRU cache for Hot Scope v2 streams,
 * variant exactness masks, MVCC-safe DV mini-deltas, and L0 slab mini-deltas.
 */
#include "postgres.h"

#include "utils/hsearch.h"

#include "col/f2/scope/hot_cache.h"
#include "col/f2/store/store.h"
#include "core/cachebudget.h"

typedef enum HotSlotKind
{
	HOT_EMPTY = 0,
	HOT_SCOPE_STREAM,
	HOT_EXACT_MASK,
	HOT_DV_DELTA,
	HOT_SLAB_DELTA
} HotSlotKind;

struct ScopeHotEntry
{
	HotSlotKind kind;
	RelFileLocator locator;
	uint32		relhash;
	bool		has_relhash;
	bool		stale;
	int			ord;
	uint64		meta_gen;
	uint64		used;
	int			pins;
	MemoryContext cx;
	/* HOT_SCOPE_STREAM */
	char	   *hot_hdr;
	uint32		hot_hdr_len;
	uint32		hot_hdr_crc;
	uint16		nchunks;
	char	  **chunks;
	uint32	   *chunk_len;
	/* HOT_EXACT_MASK */
	uint64		exact_mask;
	/* HOT_DV_DELTA */
	uint64		dv_gen;
	int			excl_leaf;
	int64		scope_key;
	int32		month_id;
	FullTransactionId settled_after;
	uint32		need_meas;
	SiftScopeCubeAcc *dv_cube;
	/* HOT_SLAB_DELTA */
	uint64		part_id;
	BlockNumber slab_blk;
	uint64		lsn;
	uint64		count;
	SnapshotData snap;
	SiftSlabCacheEntry *slab;
};

#define HOT_CACHE_SLOTS 64
static ScopeHotEntry hot_slots[HOT_CACHE_SLOTS];
static bool hot_registered = false;

static void
hot_drop(ScopeHotEntry *e)
{
	if (e->cx != NULL)
		sift_cache_delete_context(e->cx);
	memset(e, 0, sizeof(*e));
}

static uint64
hot_oldest(void)
{
	uint64		oldest = UINT64_MAX;

	for (int i = 0; i < HOT_CACHE_SLOTS; i++)
		if (hot_slots[i].kind != HOT_EMPTY && hot_slots[i].pins == 0 && hot_slots[i].used < oldest)
			oldest = hot_slots[i].used;
	return oldest;
}

static bool
hot_evict_one(void)
{
	ScopeHotEntry *victim = NULL;

	for (int i = 0; i < HOT_CACHE_SLOTS; i++)
	{
		ScopeHotEntry *e = &hot_slots[i];

		if (e->kind != HOT_EMPTY && e->pins == 0 && (victim == NULL || e->used < victim->used))
			victim = e;
	}
	if (victim == NULL)
		return false;
	hot_drop(victim);
	return true;
}

static void
hot_evict_all(void)
{
	for (int i = 0; i < HOT_CACHE_SLOTS; i++)
		if (hot_slots[i].kind != HOT_EMPTY && hot_slots[i].pins == 0)
			hot_drop(&hot_slots[i]);
}

static void
hot_invalidate(uint32 hashvalue)
{
	for (int i = 0; i < HOT_CACHE_SLOTS; i++)
	{
		ScopeHotEntry *e = &hot_slots[i];

		if (e->kind != HOT_EMPTY && (!e->has_relhash || sift_f2_inval_hits(e->relhash, hashvalue)))
		{
			if (e->pins == 0)
				hot_drop(e);
			else
				e->stale = true;
		}
	}
}

static void
ensure_registered(void)
{
	static const SiftCacheKind kind = {"scope_hot", hot_oldest, hot_evict_one, hot_evict_all};

	if (!hot_registered)
	{
		sift_cache_register(&kind);
		sift_f2_invalidator_register(hot_invalidate);
		hot_registered = true;
	}
}

static ScopeHotEntry *
alloc_slot(const char *name)
{
	ScopeHotEntry *victim = NULL;

	ensure_registered();
	for (int i = 0; i < HOT_CACHE_SLOTS; i++)
		if (hot_slots[i].kind == HOT_EMPTY)
		{
			victim = &hot_slots[i];
			break;
		}
	if (victim == NULL)
	{
		for (int i = 0; i < HOT_CACHE_SLOTS; i++)
			if (hot_slots[i].pins == 0 && (victim == NULL || hot_slots[i].used < victim->used))
				victim = &hot_slots[i];
		if (victim == NULL)
			return NULL;
		hot_drop(victim);
	}
	victim->cx = sift_cache_create_context_in(CurrentMemoryContext, name);
	victim->used = sift_cache_tick();
	return victim;
}

ScopeHotEntry *
sift_scope_hot_acquire(const RelFileLocator *locator, int ord, uint64 meta_gen, uint16 nchunks, uint32 hot_hdr_crc)
{
	ScopeHotEntry *e;

	ensure_registered();
	for (int i = 0; i < HOT_CACHE_SLOTS; i++)
	{
		e = &hot_slots[i];
		if (e->kind == HOT_SCOPE_STREAM && !e->stale && RelFileLocatorEquals(e->locator, *locator) &&
			e->ord == ord && e->meta_gen == meta_gen && e->nchunks == nchunks && e->hot_hdr_crc == hot_hdr_crc)
		{
			e->used = sift_cache_tick();
			e->pins++;
			return e;
		}
	}
	if (!sift_cache_room(sizeof(ScopeHotEntry) + (Size) nchunks * (sizeof(char *) + sizeof(uint32))))
		return NULL;
	e = alloc_slot("sift cache scope hot stream");
	if (e == NULL)
		return NULL;
	e->kind = HOT_SCOPE_STREAM;
	e->locator = *locator;
	e->ord = ord;
	e->meta_gen = meta_gen;
	e->nchunks = nchunks;
	e->hot_hdr_crc = hot_hdr_crc;
	e->pins = 1;
	if (nchunks > 0)
	{
		e->chunks = MemoryContextAllocZero(e->cx, sizeof(char *) * nchunks);
		e->chunk_len = MemoryContextAllocZero(e->cx, sizeof(uint32) * nchunks);
	}
	sift_cache_adopt(e->cx);
	if (!sift_cache_commit())
	{
		e->pins = 0;
		hot_drop(e);
		return NULL;
	}
	return e;
}

void
sift_scope_hot_set_relhash(ScopeHotEntry *e, uint32 relhash)
{
	if (e != NULL)
	{
		e->relhash = relhash;
		e->has_relhash = true;
	}
}

void
sift_scope_hot_unpin(void *entry)
{
	ScopeHotEntry *e = entry;

	if (e != NULL && e->pins > 0)
	{
		e->pins--;
		if (e->pins == 0 && e->stale)
			hot_drop(e);
	}
}

const char *
sift_scope_hot_get_hdr(ScopeHotEntry *e, uint32 *len)
{
	if (e == NULL || e->hot_hdr == NULL)
		return NULL;
	e->used = sift_cache_tick();
	*len = e->hot_hdr_len;
	return e->hot_hdr;
}

void
sift_scope_hot_put_hdr(ScopeHotEntry *e, const char *bytes, uint32 len)
{
	if (e == NULL || e->hot_hdr != NULL || !sift_cache_room(len))
		return;
	e->hot_hdr = MemoryContextAlloc(e->cx, Max(len, 1));
	if (len > 0)
		memcpy(e->hot_hdr, bytes, len);
	e->hot_hdr_len = len;
	e->used = sift_cache_tick();
	(void) sift_cache_commit();
}

const char *
sift_scope_hot_get_chunk(ScopeHotEntry *e, uint16 c, uint32 *len)
{
	if (e == NULL || c >= e->nchunks || e->chunks == NULL || e->chunks[c] == NULL)
		return NULL;
	e->used = sift_cache_tick();
	*len = e->chunk_len[c];
	return e->chunks[c];
}

void
sift_scope_hot_put_chunk(ScopeHotEntry *e, uint16 c, const char *bytes, uint32 len)
{
	if (e == NULL || c >= e->nchunks || e->chunks == NULL || e->chunks[c] != NULL || !sift_cache_room(len))
		return;
	e->chunks[c] = MemoryContextAlloc(e->cx, Max(len, 1));
	if (len > 0)
		memcpy(e->chunks[c], bytes, len);
	e->chunk_len[c] = len;
	e->used = sift_cache_tick();
	(void) sift_cache_commit();
}

bool
sift_scope_exact_cache_get(const RelFileLocator *locator, uint64 part_gen, uint64 *mask)
{
	for (int i = 0; i < HOT_CACHE_SLOTS; i++)
	{
		ScopeHotEntry *e = &hot_slots[i];

		if (e->kind == HOT_EXACT_MASK && !e->stale && RelFileLocatorEquals(e->locator, *locator) && e->meta_gen == part_gen)
		{
			e->used = sift_cache_tick();
			*mask = e->exact_mask;
			return true;
		}
	}
	return false;
}

void
sift_scope_exact_cache_put(const RelFileLocator *locator, uint64 part_gen, uint64 mask)
{
	ScopeHotEntry *e;

	for (int i = 0; i < HOT_CACHE_SLOTS; i++)
		if (hot_slots[i].kind == HOT_EXACT_MASK && !hot_slots[i].stale && RelFileLocatorEquals(hot_slots[i].locator, *locator) &&
			hot_slots[i].meta_gen == part_gen)
		{
			hot_slots[i].exact_mask = mask;
			hot_slots[i].used = sift_cache_tick();
			return;
		}
	if (!sift_cache_room(sizeof(ScopeHotEntry)))
		return;
	e = alloc_slot("sift cache scope exact mask");
	if (e == NULL)
		return;
	e->kind = HOT_EXACT_MASK;
	e->locator = *locator;
	e->meta_gen = part_gen;
	e->exact_mask = mask;
	sift_cache_adopt(e->cx);
	if (!sift_cache_commit())
		hot_drop(e);
}

bool
sift_scope_dv_delta_get(const RelFileLocator *locator, uint64 part_gen, uint64 dv_gen,
						int ord, int excl_leaf, int64 scope_key, int32 month_id,
						FullTransactionId snap_xmin, uint32 need_meas,
						SiftScopeCubeAcc *out, bool *is_empty)
{
	for (int i = 0; i < HOT_CACHE_SLOTS; i++)
	{
		ScopeHotEntry *e = &hot_slots[i];

		if (e->kind == HOT_DV_DELTA && RelFileLocatorEquals(e->locator, *locator) &&
			e->meta_gen == part_gen && e->dv_gen == dv_gen && e->ord == ord &&
			e->excl_leaf == excl_leaf && e->scope_key == scope_key && e->month_id == month_id &&
			(e->need_meas & need_meas) == need_meas &&
			FullTransactionIdIsValid(e->settled_after) &&
			FullTransactionIdPrecedes(e->settled_after, snap_xmin))
		{
			e->used = sift_cache_tick();
			if (e->dv_cube == NULL)
				*is_empty = true;
			else
			{
				*is_empty = false;
				sift_scube_copy(out, e->dv_cube);
			}
			return true;
		}
	}
	return false;
}

void
sift_scope_dv_delta_put(const RelFileLocator *locator, uint64 part_gen, uint64 dv_gen,
						int ord, int excl_leaf, int64 scope_key, int32 month_id,
						FullTransactionId settled_after, uint32 need_meas,
						const SiftScopeCubeAcc *cube)
{
	ScopeHotEntry *e;
	Size		sz = cube != NULL ? sift_scube_bytes(cube) : sizeof(ScopeHotEntry);
	MemoryContext old;

	if (!FullTransactionIdIsValid(settled_after) || !sift_cache_room(sz))
		return;
	e = alloc_slot("sift cache scope dv delta");
	if (e == NULL)
		return;
	e->kind = HOT_DV_DELTA;
	e->locator = *locator;
	e->meta_gen = part_gen;
	e->dv_gen = dv_gen;
	e->ord = ord;
	e->excl_leaf = excl_leaf;
	e->scope_key = scope_key;
	e->month_id = month_id;
	e->settled_after = settled_after;
	e->need_meas = need_meas;
	if (cube != NULL)
	{
		old = MemoryContextSwitchTo(e->cx);
		e->dv_cube = palloc(sizeof(*e->dv_cube));
		sift_scube_copy(e->dv_cube, cube);
		MemoryContextSwitchTo(old);
	}
	sift_cache_adopt(e->cx);
	if (!sift_cache_commit())
		hot_drop(e);
}

static bool
same_snap(const SnapshotData *a, Snapshot b)
{
	return a->xmin == b->xmin && a->xmax == b->xmax && a->xcnt == b->xcnt &&
		a->suboverflowed == b->suboverflowed &&
		(a->xcnt == 0 || memcmp(a->xip, b->xip, a->xcnt * sizeof(TransactionId)) == 0);
}

const SiftSlabCacheEntry *
sift_scope_slab_cache_get(const RelFileLocator *locator, uint64 part_id,
						  BlockNumber slab_blk, uint64 lsn, uint64 count,
						  int ord, Snapshot snap, MemoryContext *pin_cx)
{
	for (int i = 0; i < HOT_CACHE_SLOTS; i++)
	{
		ScopeHotEntry *e = &hot_slots[i];

		if (e->kind == HOT_SLAB_DELTA && RelFileLocatorEquals(e->locator, *locator) &&
			e->part_id == part_id && e->slab_blk == slab_blk && e->lsn == lsn &&
			e->count == count && e->ord == ord && same_snap(&e->snap, snap))
		{
			e->used = sift_cache_tick();
			if (pin_cx != NULL)
				*pin_cx = e->cx;
			return e->slab;
		}
	}
	return NULL;
}

void
sift_scope_slab_cache_put(const RelFileLocator *locator, uint64 part_id,
						  BlockNumber slab_blk, uint64 lsn, uint64 count,
						  int ord, Snapshot snap, const SiftSlabCacheEntry *val)
{
	ScopeHotEntry *e;
	Size		sz = sizeof(*val) + (Size) val->ndeltas * (sizeof(SiftSlabMiniDelta) + 256);
	MemoryContext old;

	if (!sift_cache_room(sz))
		return;
	e = alloc_slot("sift cache scope slab delta");
	if (e == NULL)
		return;
	e->kind = HOT_SLAB_DELTA;
	e->locator = *locator;
	e->part_id = part_id;
	e->slab_blk = slab_blk;
	e->lsn = lsn;
	e->count = count;
	e->ord = ord;
	e->snap = (SnapshotData) {.xmin = snap->xmin, .xmax = snap->xmax, .xcnt = snap->xcnt, .suboverflowed = snap->suboverflowed};
	old = MemoryContextSwitchTo(e->cx);
	if (snap->xcnt > 0)
		e->snap.xip = memcpy(palloc(snap->xcnt * sizeof(TransactionId)), snap->xip, snap->xcnt * sizeof(TransactionId));
	e->slab = palloc(sizeof(*e->slab));
	*e->slab = *val;
	e->slab->deltas = val->ndeltas > 0 ? palloc(val->ndeltas * sizeof(SiftSlabMiniDelta)) : NULL;
	for (uint32 i = 0; i < val->ndeltas; i++)
	{
		e->slab->deltas[i] = val->deltas[i];
		sift_scube_copy(&e->slab->deltas[i].cube, &val->deltas[i].cube);
	}
	MemoryContextSwitchTo(old);
	sift_cache_adopt(e->cx);
	if (!sift_cache_commit())
		hot_drop(e);
}

void
sift_scope_hot_cache_forget(const RelFileLocator *locator)
{
	for (int i = 0; i < HOT_CACHE_SLOTS; i++)
		if (hot_slots[i].kind != HOT_EMPTY && RelFileLocatorEquals(hot_slots[i].locator, *locator))
		{
			if (hot_slots[i].pins == 0)
				hot_drop(&hot_slots[i]);
			else
				hot_slots[i].stale = true;
		}
}
