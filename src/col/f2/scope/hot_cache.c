/*
 * col/f2/scope/hot_cache.c - cross-query LRU cache for Hot Scope v2 streams,
 * variant exactness masks, MVCC-safe per-part DV mini-deltas, per-L0-slab
 * mini-deltas, and rebuilt object-live cubes.
 */
#include "postgres.h"

#include "col/f2/scope/hot_cache.h"
#include "col/f2/store/store.h"
#include "core/cachebudget.h"

typedef enum HotSlotKind
{
	HOT_EMPTY = 0,
	HOT_SCOPE_STREAM,
	HOT_EXACT_MASK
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
};

typedef struct DvSlot
{
	bool		in_use;
	uint64		used;
	MemoryContext cx;
	SiftDvDeltaKey key;
	bool		settled;
	FullTransactionId settled_after;
	SnapshotData snap;
	SiftDvDeltaEntry *val;
} DvSlot;

typedef struct SlabSlot
{
	bool		in_use;
	uint64		used;
	MemoryContext cx;
	SiftSlabCacheKey key;
	bool		settled;
	FullTransactionId settled_after;
	SnapshotData snap;
	SiftSlabCacheEntry *val;
} SlabSlot;

typedef struct LiveCubeSlot
{
	bool		in_use;
	uint64		used;
	MemoryContext cx;
	SiftLiveCubeKey key;
	bool		settled;
	FullTransactionId settled_after;
	SnapshotData snap;
	SiftScopeCubeAcc *cube;
} LiveCubeSlot;

#define HOT_STREAM_SLOTS	32
#define HOT_DV_SLOTS		64
#define HOT_SLAB_SLOTS		64
#define HOT_LIVE_SLOTS		64

static ScopeHotEntry hot_slots[HOT_STREAM_SLOTS];
static DvSlot dv_slots[HOT_DV_SLOTS];
static SlabSlot slab_slots[HOT_SLAB_SLOTS];
static LiveCubeSlot live_slots[HOT_LIVE_SLOTS];
static bool hot_registered = false;

static void
hot_drop(ScopeHotEntry *e)
{
	if (e->cx != NULL)
		sift_cache_delete_context(e->cx);
	memset(e, 0, sizeof(*e));
}

static void
dv_drop(DvSlot *e)
{
	if (e->cx != NULL)
		sift_cache_delete_context(e->cx);
	memset(e, 0, sizeof(*e));
}

static void
slab_drop(SlabSlot *e)
{
	if (e->cx != NULL)
		sift_cache_delete_context(e->cx);
	memset(e, 0, sizeof(*e));
}

static void
live_drop(LiveCubeSlot *e)
{
	if (e->cx != NULL)
		sift_cache_delete_context(e->cx);
	memset(e, 0, sizeof(*e));
}

static uint64
hot_oldest(void)
{
	uint64		oldest = UINT64_MAX;

	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (hot_slots[i].kind != HOT_EMPTY && hot_slots[i].pins == 0 && hot_slots[i].used < oldest)
			oldest = hot_slots[i].used;
	for (int i = 0; i < HOT_DV_SLOTS; i++)
		if (dv_slots[i].in_use && dv_slots[i].used < oldest)
			oldest = dv_slots[i].used;
	for (int i = 0; i < HOT_SLAB_SLOTS; i++)
		if (slab_slots[i].in_use && slab_slots[i].used < oldest)
			oldest = slab_slots[i].used;
	for (int i = 0; i < HOT_LIVE_SLOTS; i++)
		if (live_slots[i].in_use && live_slots[i].used < oldest)
			oldest = live_slots[i].used;
	return oldest;
}

static bool
hot_evict_one(void)
{
	int			best_pool = -1;
	int			best_idx = -1;
	uint64		oldest = UINT64_MAX;

	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (hot_slots[i].kind != HOT_EMPTY && hot_slots[i].pins == 0 && hot_slots[i].used < oldest)
		{
			oldest = hot_slots[i].used;
			best_pool = 0;
			best_idx = i;
		}
	for (int i = 0; i < HOT_DV_SLOTS; i++)
		if (dv_slots[i].in_use && dv_slots[i].used < oldest)
		{
			oldest = dv_slots[i].used;
			best_pool = 1;
			best_idx = i;
		}
	for (int i = 0; i < HOT_SLAB_SLOTS; i++)
		if (slab_slots[i].in_use && slab_slots[i].used < oldest)
		{
			oldest = slab_slots[i].used;
			best_pool = 2;
			best_idx = i;
		}
	for (int i = 0; i < HOT_LIVE_SLOTS; i++)
		if (live_slots[i].in_use && live_slots[i].used < oldest)
		{
			oldest = live_slots[i].used;
			best_pool = 3;
			best_idx = i;
		}
	if (best_pool == 0)
		hot_drop(&hot_slots[best_idx]);
	else if (best_pool == 1)
		dv_drop(&dv_slots[best_idx]);
	else if (best_pool == 2)
		slab_drop(&slab_slots[best_idx]);
	else if (best_pool == 3)
		live_drop(&live_slots[best_idx]);
	else
		return false;
	return true;
}

static void
hot_evict_all(void)
{
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (hot_slots[i].kind != HOT_EMPTY && hot_slots[i].pins == 0)
			hot_drop(&hot_slots[i]);
	for (int i = 0; i < HOT_DV_SLOTS; i++)
		if (dv_slots[i].in_use)
			dv_drop(&dv_slots[i]);
	for (int i = 0; i < HOT_SLAB_SLOTS; i++)
		if (slab_slots[i].in_use)
			slab_drop(&slab_slots[i]);
	for (int i = 0; i < HOT_LIVE_SLOTS; i++)
		if (live_slots[i].in_use)
			live_drop(&live_slots[i]);
}

static void
hot_invalidate(uint32 hashvalue)
{
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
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
	for (int i = 0; i < HOT_DV_SLOTS; i++)
		if (dv_slots[i].in_use && (!dv_slots[i].key.has_relhash || sift_f2_inval_hits(dv_slots[i].key.relhash, hashvalue)))
			dv_drop(&dv_slots[i]);
	for (int i = 0; i < HOT_SLAB_SLOTS; i++)
		if (slab_slots[i].in_use && (!slab_slots[i].key.has_relhash || sift_f2_inval_hits(slab_slots[i].key.relhash, hashvalue)))
			slab_drop(&slab_slots[i]);
	for (int i = 0; i < HOT_LIVE_SLOTS; i++)
		if (live_slots[i].in_use && (!live_slots[i].key.has_relhash || sift_f2_inval_hits(live_slots[i].key.relhash, hashvalue)))
			live_drop(&live_slots[i]);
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

static bool
same_xids(const TransactionId *a, const TransactionId *b, uint32 n)
{
	return n == 0 || memcmp(a, b, n * sizeof(TransactionId)) == 0;
}

static bool
same_visibility(const SnapshotData *a, Snapshot b)
{
	return b != NULL && a->xmin == b->xmin && a->xmax == b->xmax && a->xcnt == b->xcnt &&
		a->suboverflowed == b->suboverflowed &&
		same_xids(a->xip, b->xip, b->xcnt) &&
		(a->suboverflowed || (a->subxcnt == b->subxcnt && same_xids(a->subxip, b->subxip, b->subxcnt)));
}

static bool
mvcc_matches(bool settled, FullTransactionId settled_after, const SnapshotData *saved,
			 Snapshot snap, FullTransactionId snap_xmin)
{
	if (settled && FullTransactionIdIsValid(snap_xmin) &&
		(!FullTransactionIdIsValid(settled_after) || FullTransactionIdPrecedes(settled_after, snap_xmin)))
		return true;
	return same_visibility(saved, snap);
}

static SnapshotData
copy_snap_in(MemoryContext cx, Snapshot snap)
{
	const Size	topbytes = snap->xcnt * sizeof(TransactionId);
	const Size	subbytes = snap->suboverflowed ? 0 : snap->subxcnt * sizeof(TransactionId);
	SnapshotData saved = {
		.xmin = snap->xmin,
		.xmax = snap->xmax,
		.xcnt = snap->xcnt,
		.subxcnt = snap->subxcnt,
		.suboverflowed = snap->suboverflowed
	};

	if (topbytes > 0)
		saved.xip = memcpy(MemoryContextAlloc(cx, topbytes), snap->xip, topbytes);
	if (subbytes > 0)
		saved.subxip = memcpy(MemoryContextAlloc(cx, subbytes), snap->subxip, subbytes);
	return saved;
}

static bool
need_covers(SiftScopeNeedMask have, SiftScopeNeedMask want)
{
	return (have.meas_mask & want.meas_mask) == want.meas_mask &&
		(have.dim_mask & want.dim_mask) == want.dim_mask &&
		(have.map_mask & want.map_mask) == want.map_mask;
}

static ScopeHotEntry *
alloc_stream_slot(const char *name)
{
	ScopeHotEntry *victim = NULL;

	ensure_registered();
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (hot_slots[i].kind == HOT_EMPTY)
		{
			victim = &hot_slots[i];
			break;
		}
	if (victim == NULL)
	{
		for (int i = 0; i < HOT_STREAM_SLOTS; i++)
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
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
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
	e = alloc_stream_slot("sift cache scope hot stream");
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
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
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

	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (hot_slots[i].kind == HOT_EXACT_MASK && !hot_slots[i].stale && RelFileLocatorEquals(hot_slots[i].locator, *locator) &&
			hot_slots[i].meta_gen == part_gen)
		{
			hot_slots[i].exact_mask = mask;
			hot_slots[i].used = sift_cache_tick();
			return;
		}
	if (!sift_cache_room(sizeof(ScopeHotEntry)))
		return;
	e = alloc_stream_slot("sift cache scope exact mask");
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

static bool
dv_key_base_eq(const SiftDvDeltaKey *a, const SiftDvDeltaKey *b)
{
	return RelFileLocatorEquals(a->locator, b->locator) &&
		a->part_gen == b->part_gen && a->dv_gen == b->dv_gen &&
		a->dv_lsn == b->dv_lsn && a->dv_count == b->dv_count && a->dv_pages == b->dv_pages &&
		a->ord == b->ord && a->meta_gen == b->meta_gen && a->excl_key == b->excl_key;
}

static Size
dv_entry_bytes(const SiftDvDeltaEntry *v)
{
	Size		per_row = sizeof(int64) + (v->has_time ? sizeof(int64) + 1 : 0);

	for (uint16 d = 0; d < v->ndims; d++)
		if (v->dim[d] != NULL)
			per_row += sizeof(int64);
	for (uint16 m = 0; m < v->nmeas; m++)
		if (v->meas[m] != NULL)
			per_row += sizeof(int64) + 1;
	return sizeof(*v) + (Size) v->nrows * per_row;
}

static DvSlot *
alloc_dv_slot(const SiftDvDeltaKey *key)
{
	DvSlot	   *victim = NULL;

	ensure_registered();
	for (int i = 0; i < HOT_DV_SLOTS; i++)
		if (dv_slots[i].in_use && dv_key_base_eq(&dv_slots[i].key, key))
		{
			dv_drop(&dv_slots[i]);
			victim = &dv_slots[i];
			break;
		}
	for (int i = 0; victim == NULL && i < HOT_DV_SLOTS; i++)
		if (!dv_slots[i].in_use)
			victim = &dv_slots[i];
	if (victim == NULL)
	{
		for (int i = 0; i < HOT_DV_SLOTS; i++)
			if (victim == NULL || dv_slots[i].used < victim->used)
				victim = &dv_slots[i];
		dv_drop(victim);
	}
	victim->cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope dv delta");
	victim->used = sift_cache_tick();
	return victim;
}

const SiftDvDeltaEntry *
sift_scope_dv_delta_get(const SiftDvDeltaKey *key, Snapshot snap, FullTransactionId snap_xmin)
{
	for (int i = 0; i < HOT_DV_SLOTS; i++)
	{
		DvSlot	   *e = &dv_slots[i];

		if (e->in_use && dv_key_base_eq(&e->key, key) &&
			need_covers(e->key.need, key->need) &&
			mvcc_matches(e->settled, e->settled_after, &e->snap, snap, snap_xmin))
		{
			e->used = sift_cache_tick();
			return e->val;
		}
	}
	return NULL;
}

void
sift_scope_dv_delta_put(const SiftDvDeltaKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftDvDeltaEntry *val)
{
	const Size	sz = dv_entry_bytes(val);
	const uint32 n = val->nrows;
	DvSlot	   *e;
	MemoryContext old;

	if (!sift_cache_room(sz))
		return;
	e = alloc_dv_slot(key);
	e->in_use = true;
	e->key = *key;
	e->settled = settled;
	e->settled_after = settled_after;
	e->snap = copy_snap_in(e->cx, snap);
	old = MemoryContextSwitchTo(e->cx);
	e->val = palloc0(sizeof(*e->val));
	e->val->nrows = n;
	e->val->nmeas = val->nmeas;
	e->val->ndims = val->ndims;
	e->val->has_time = val->has_time;
	if (n > 0)
	{
		e->val->member = memcpy(palloc((Size) n * sizeof(int64)), val->member, (Size) n * sizeof(int64));
		if (val->has_time && val->time != NULL)
		{
			e->val->time = memcpy(palloc((Size) n * sizeof(int64)), val->time, (Size) n * sizeof(int64));
			e->val->time_null = memcpy(palloc(n), val->time_null, n);
		}
		for (uint16 d = 0; d < val->ndims; d++)
			if (val->dim[d] != NULL)
				e->val->dim[d] = memcpy(palloc((Size) n * sizeof(int64)), val->dim[d], (Size) n * sizeof(int64));
		for (uint16 m = 0; m < val->nmeas; m++)
			if (val->meas[m] != NULL)
			{
				e->val->meas[m] = memcpy(palloc((Size) n * sizeof(int64)), val->meas[m], (Size) n * sizeof(int64));
				e->val->meas_null[m] = memcpy(palloc(n), val->meas_null[m], n);
			}
	}
	MemoryContextSwitchTo(old);
	sift_cache_adopt(e->cx);
	if (!sift_cache_commit())
		dv_drop(e);
}

static bool
slab_key_eq(const SiftSlabCacheKey *a, const SiftSlabCacheKey *b)
{
	return RelFileLocatorEquals(a->locator, b->locator) &&
		a->part_id == b->part_id && a->slab_blk == b->slab_blk &&
		a->slab_lsn == b->slab_lsn && a->slab_count == b->slab_count && a->slab_pages == b->slab_pages &&
		a->pend_del_blk == b->pend_del_blk && a->pd_lsn == b->pd_lsn &&
		a->pd_count == b->pd_count && a->pd_pages == b->pd_pages &&
		a->ord == b->ord && a->meta_gen == b->meta_gen && a->excl_leaf == b->excl_leaf;
}

static Size
slab_entry_bytes(const SiftSlabCacheEntry *v)
{
	Size		per_row = sizeof(int64) + sizeof(uint64) + sizeof(uint32) +
		(v->has_time ? sizeof(int64) + 1 : 0);

	for (uint8 q = 1; q < v->nrings; q++)
		if (v->ring[q - 1] != NULL)
			per_row += sizeof(int64) + 1;
	for (uint16 d = 0; d < v->ndims; d++)
		if (v->dim[d] != NULL)
			per_row += sizeof(int64);
	for (uint16 m = 0; m < v->nmeas; m++)
		if (v->meas[m] != NULL)
			per_row += sizeof(int64) + 1;
	return sizeof(*v) + (Size) v->nrows * per_row;
}

static SlabSlot *
alloc_slab_slot(const SiftSlabCacheKey *key)
{
	SlabSlot   *victim = NULL;

	ensure_registered();
	for (int i = 0; i < HOT_SLAB_SLOTS; i++)
		if (slab_slots[i].in_use && slab_key_eq(&slab_slots[i].key, key))
		{
			slab_drop(&slab_slots[i]);
			victim = &slab_slots[i];
			break;
		}
	for (int i = 0; victim == NULL && i < HOT_SLAB_SLOTS; i++)
		if (!slab_slots[i].in_use)
			victim = &slab_slots[i];
	if (victim == NULL)
	{
		for (int i = 0; i < HOT_SLAB_SLOTS; i++)
			if (victim == NULL || slab_slots[i].used < victim->used)
				victim = &slab_slots[i];
		slab_drop(victim);
	}
	victim->cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope slab delta");
	victim->used = sift_cache_tick();
	return victim;
}

const SiftSlabCacheEntry *
sift_scope_slab_cache_get(const SiftSlabCacheKey *key, Snapshot snap, FullTransactionId snap_xmin)
{
	for (int i = 0; i < HOT_SLAB_SLOTS; i++)
	{
		SlabSlot   *e = &slab_slots[i];

		if (e->in_use && slab_key_eq(&e->key, key) &&
			mvcc_matches(e->settled, e->settled_after, &e->snap, snap, snap_xmin))
		{
			e->used = sift_cache_tick();
			return e->val;
		}
	}
	return NULL;
}

void
sift_scope_slab_cache_put(const SiftSlabCacheKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftSlabCacheEntry *val)
{
	const Size	sz = slab_entry_bytes(val);
	const uint32 n = val->nrows;
	SlabSlot   *e;
	MemoryContext old;

	if (!sift_cache_room(sz))
		return;
	e = alloc_slab_slot(key);
	e->in_use = true;
	e->key = *key;
	e->settled = settled;
	e->settled_after = settled_after;
	e->snap = copy_snap_in(e->cx, snap);
	old = MemoryContextSwitchTo(e->cx);
	e->val = palloc0(sizeof(*e->val));
	e->val->nrows = n;
	e->val->nmeas = val->nmeas;
	e->val->ndims = val->ndims;
	e->val->nrings = val->nrings;
	e->val->has_time = val->has_time;
	e->val->is_href = val->is_href;
	e->val->path_exact_mask = val->path_exact_mask;
	e->val->time_min = val->time_min;
	e->val->time_max = val->time_max;
	if (n > 0)
	{
		e->val->member = memcpy(palloc((Size) n * sizeof(int64)), val->member, (Size) n * sizeof(int64));
		e->val->tid = memcpy(palloc((Size) n * sizeof(uint64)), val->tid, (Size) n * sizeof(uint64));
		/* check-memory: allow bounded by SIFT_SLAB_CACHE_MAX_ROWS and sift_cache_room */
		e->val->raw_row = memcpy(palloc((Size) n * sizeof(uint32)), val->raw_row, (Size) n * sizeof(uint32));
		if (val->has_time && val->time != NULL)
		{
			e->val->time = memcpy(palloc((Size) n * sizeof(int64)), val->time, (Size) n * sizeof(int64));
			e->val->time_null = memcpy(palloc(n), val->time_null, n);
		}
		for (uint8 q = 1; q < val->nrings; q++)
			if (val->ring[q - 1] != NULL)
			{
				e->val->ring[q - 1] = memcpy(palloc((Size) n * sizeof(int64)), val->ring[q - 1], (Size) n * sizeof(int64));
				e->val->ring_null[q - 1] = memcpy(palloc(n), val->ring_null[q - 1], n);
			}
		for (uint16 d = 0; d < val->ndims; d++)
			if (val->dim[d] != NULL)
				e->val->dim[d] = memcpy(palloc((Size) n * sizeof(int64)), val->dim[d], (Size) n * sizeof(int64));
		for (uint16 m = 0; m < val->nmeas; m++)
			if (val->meas[m] != NULL)
			{
				e->val->meas[m] = memcpy(palloc((Size) n * sizeof(int64)), val->meas[m], (Size) n * sizeof(int64));
				e->val->meas_null[m] = memcpy(palloc(n), val->meas_null[m], n);
			}
	}
	MemoryContextSwitchTo(old);
	sift_cache_adopt(e->cx);
	if (!sift_cache_commit())
		slab_drop(e);
}

static bool
live_key_base_eq(const SiftLiveCubeKey *a, const SiftLiveCubeKey *b)
{
	return RelFileLocatorEquals(a->locator, b->locator) &&
		a->meta_gen == b->meta_gen && a->dv_sig == b->dv_sig &&
		a->ord == b->ord && a->excl_leaf == b->excl_leaf &&
		a->unfiltered_excl == b->unfiltered_excl &&
		a->scope_key == b->scope_key && a->month_id == b->month_id;
}

static LiveCubeSlot *
alloc_live_slot(const SiftLiveCubeKey *key)
{
	LiveCubeSlot *victim = NULL;

	ensure_registered();
	for (int i = 0; i < HOT_LIVE_SLOTS; i++)
		if (live_slots[i].in_use && live_key_base_eq(&live_slots[i].key, key))
		{
			live_drop(&live_slots[i]);
			victim = &live_slots[i];
			break;
		}
	for (int i = 0; victim == NULL && i < HOT_LIVE_SLOTS; i++)
		if (!live_slots[i].in_use)
			victim = &live_slots[i];
	if (victim == NULL)
	{
		for (int i = 0; i < HOT_LIVE_SLOTS; i++)
			if (victim == NULL || live_slots[i].used < victim->used)
				victim = &live_slots[i];
		live_drop(victim);
	}
	victim->cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope live cube");
	victim->used = sift_cache_tick();
	return victim;
}

bool
sift_scope_live_cube_get(const SiftLiveCubeKey *key, Snapshot snap, FullTransactionId snap_xmin, SiftScopeCubeAcc *out, bool *is_empty)
{
	for (int i = 0; i < HOT_LIVE_SLOTS; i++)
	{
		LiveCubeSlot *e = &live_slots[i];

		if (e->in_use && live_key_base_eq(&e->key, key) &&
			need_covers(e->key.need, key->need) &&
			mvcc_matches(e->settled, e->settled_after, &e->snap, snap, snap_xmin))
		{
			e->used = sift_cache_tick();
			if (e->cube == NULL)
				*is_empty = true;
			else
			{
				*is_empty = false;
				sift_scube_copy(out, e->cube);
			}
			return true;
		}
	}
	return false;
}

void
sift_scope_live_cube_put(const SiftLiveCubeKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftScopeCubeAcc *cube)
{
	const Size	sz = cube != NULL ? sift_scube_bytes(cube) : sizeof(LiveCubeSlot);
	LiveCubeSlot *e;
	MemoryContext old;

	if (!sift_cache_room(sz))
		return;
	e = alloc_live_slot(key);
	e->in_use = true;
	e->key = *key;
	e->settled = settled;
	e->settled_after = settled_after;
	e->snap = copy_snap_in(e->cx, snap);
	if (cube != NULL)
	{
		old = MemoryContextSwitchTo(e->cx);
		e->cube = palloc(sizeof(*e->cube));
		sift_scube_copy(e->cube, cube);
		MemoryContextSwitchTo(old);
	}
	sift_cache_adopt(e->cx);
	if (!sift_cache_commit())
		live_drop(e);
}

void
sift_scope_hot_cache_forget(const RelFileLocator *locator)
{
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (hot_slots[i].kind != HOT_EMPTY && RelFileLocatorEquals(hot_slots[i].locator, *locator))
		{
			if (hot_slots[i].pins == 0)
				hot_drop(&hot_slots[i]);
			else
				hot_slots[i].stale = true;
		}
	for (int i = 0; i < HOT_DV_SLOTS; i++)
		if (dv_slots[i].in_use && RelFileLocatorEquals(dv_slots[i].key.locator, *locator))
			dv_drop(&dv_slots[i]);
	for (int i = 0; i < HOT_SLAB_SLOTS; i++)
		if (slab_slots[i].in_use && RelFileLocatorEquals(slab_slots[i].key.locator, *locator))
			slab_drop(&slab_slots[i]);
	for (int i = 0; i < HOT_LIVE_SLOTS; i++)
		if (live_slots[i].in_use && RelFileLocatorEquals(live_slots[i].key.locator, *locator))
			live_drop(&live_slots[i]);
}
