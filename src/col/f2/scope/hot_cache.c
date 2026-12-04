/*
 * col/f2/scope/hot_cache.c - cross-query LRU cache for Hot Scope v2 streams,
 * variant exactness masks, MVCC-safe per-part DV mini-deltas, per-L0-slab
 * mini-deltas, and rebuilt object-live cubes.
 */
#include "postgres.h"

#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/hot_cache.h"
#include "col/f2/scope/xstats.h"
#include "col/f2/store/store.h"
#include "core/cachebudget.h"
#include "core/visibility/snapkey.h"

typedef enum HotSlotKind
{
	HOT_EMPTY = 0,
	HOT_EXACT_MASK
} HotSlotKind;

typedef struct ScopeHotEntry
{
	HotSlotKind kind;
	RelFileLocator locator;
	uint64		meta_gen;
	uint64		used;
	uint64		exact_mask;
} ScopeHotEntry;

#define HOT_SUB_SLOTS		1024
#define HOT_SUB_BUCKETS		2048
#define HOT_SUB_NONE		(-1)

typedef struct SubChunkSlot
{
	bool		in_use;
	ScopeHotSubKey key;
	uint32		relhash;
	uint32		len;
	uint64		used;
	MemoryContext cx;
	char	   *bytes;
	int16		hash_next;
	int16		lru_prev;
	int16		lru_next;
} SubChunkSlot;

typedef struct DvSlot
{
	bool		in_use;
	uint64		used;
	MemoryContext cx;
	SiftDvDeltaKey key;
	bool		settled;
	FullTransactionId settled_after;
	SiftSnapVisKey vis;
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
	SiftSnapVisKey vis;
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
	SiftSnapVisKey vis;
	SiftScopeCubeAcc *cube;
} LiveCubeSlot;

#define HOT_STREAM_SLOTS	32
#define HOT_DV_SLOTS		64
#define HOT_SLAB_SLOTS		64
#define HOT_LIVE_SLOTS		64

static ScopeHotEntry hot_slots[HOT_STREAM_SLOTS];
static SubChunkSlot sub_slots[HOT_SUB_SLOTS];
static int16 sub_buckets[HOT_SUB_BUCKETS];
static bool sub_init = false;
static int16 sub_lru_head = HOT_SUB_NONE;
static int16 sub_lru_tail = HOT_SUB_NONE;
static int16 sub_free_head = HOT_SUB_NONE;
static DvSlot dv_slots[HOT_DV_SLOTS];
static SlabSlot slab_slots[HOT_SLAB_SLOTS];
static LiveCubeSlot live_slots[HOT_LIVE_SLOTS];
static bool hot_registered = false;
static SiftCacheCounts hot_counts;

static void
sub_ensure_init(void)
{
	if (sub_init)
		return;
	for (int i = 0; i < HOT_SUB_BUCKETS; i++)
		sub_buckets[i] = HOT_SUB_NONE;
	for (int i = 0; i < HOT_SUB_SLOTS; i++)
		sub_slots[i].hash_next = (i + 1 < HOT_SUB_SLOTS) ? (int16) (i + 1) : HOT_SUB_NONE;
	sub_free_head = 0;
	sub_lru_head = HOT_SUB_NONE;
	sub_lru_tail = HOT_SUB_NONE;
	sub_init = true;
}

static uint32
sub_hash(const ScopeHotSubKey *k)
{
	uint64		h = ((uint64) k->locator.relNumber << 32) ^ k->locator.dbOid ^ ((uint64) k->locator.spcOid << 16);

	h ^= k->part_gen * UINT64CONST(0x9e3779b97f4a7c15);
	h ^= ((uint64) k->stream_id << 32) | k->sub_idx;
	h ^= h >> 30;
	h *= UINT64CONST(0xbf58476d1ce4e5b9);
	h ^= h >> 27;
	h *= UINT64CONST(0x94d049bb133111eb);
	h ^= h >> 31;
	return (uint32) (h & (HOT_SUB_BUCKETS - 1));
}

static bool
sub_key_eq(const ScopeHotSubKey *a, const ScopeHotSubKey *b)
{
	return RelFileLocatorEquals(a->locator, b->locator) &&
		a->part_gen == b->part_gen && a->stream_id == b->stream_id && a->sub_idx == b->sub_idx;
}

static void
sub_lru_unlink(int16 idx)
{
	SubChunkSlot *s = &sub_slots[idx];

	if (s->lru_prev != HOT_SUB_NONE)
		sub_slots[s->lru_prev].lru_next = s->lru_next;
	else
		sub_lru_head = s->lru_next;
	if (s->lru_next != HOT_SUB_NONE)
		sub_slots[s->lru_next].lru_prev = s->lru_prev;
	else
		sub_lru_tail = s->lru_prev;
	s->lru_prev = HOT_SUB_NONE;
	s->lru_next = HOT_SUB_NONE;
}

static void
sub_lru_push_head(int16 idx)
{
	SubChunkSlot *s = &sub_slots[idx];

	s->lru_prev = HOT_SUB_NONE;
	s->lru_next = sub_lru_head;
	if (sub_lru_head != HOT_SUB_NONE)
		sub_slots[sub_lru_head].lru_prev = idx;
	else
		sub_lru_tail = idx;
	sub_lru_head = idx;
}

static void
sub_drop(int16 idx)
{
	SubChunkSlot *s = &sub_slots[idx];
	uint32		b;
	int16	   *pp;
	MemoryContext cx;

	if (!s->in_use)
		return;
	b = sub_hash(&s->key);
	pp = &sub_buckets[b];
	while (*pp != HOT_SUB_NONE)
	{
		if (*pp == idx)
		{
			*pp = s->hash_next;
			break;
		}
		pp = &sub_slots[*pp].hash_next;
	}
	sub_lru_unlink(idx);
	cx = s->cx;
	memset(s, 0, sizeof(*s));
	s->hash_next = sub_free_head;
	s->lru_prev = HOT_SUB_NONE;
	s->lru_next = HOT_SUB_NONE;
	sub_free_head = idx;
	if (cx != NULL)
		sift_cache_delete_context(cx);
}

static int16
sub_find(const ScopeHotSubKey *key)
{
	int16		idx;

	if (!sub_init)
		return HOT_SUB_NONE;
	idx = sub_buckets[sub_hash(key)];
	while (idx != HOT_SUB_NONE)
	{
		if (sub_key_eq(&sub_slots[idx].key, key))
			return idx;
		idx = sub_slots[idx].hash_next;
	}
	return HOT_SUB_NONE;
}

static void
hot_drop(ScopeHotEntry *e)
{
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

	if (sub_lru_tail != HOT_SUB_NONE && sub_slots[sub_lru_tail].used < oldest)
		oldest = sub_slots[sub_lru_tail].used;
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (hot_slots[i].kind != HOT_EMPTY && hot_slots[i].used < oldest)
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

	if (sub_lru_tail != HOT_SUB_NONE && sub_slots[sub_lru_tail].used < oldest)
	{
		oldest = sub_slots[sub_lru_tail].used;
		best_pool = 4;
		best_idx = sub_lru_tail;
	}
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (hot_slots[i].kind != HOT_EMPTY && hot_slots[i].used < oldest)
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
	if (best_pool == 4)
		sub_drop((int16) best_idx);
	else if (best_pool == 0)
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
	while (sub_lru_tail != HOT_SUB_NONE)
		sub_drop(sub_lru_tail);
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (hot_slots[i].kind != HOT_EMPTY)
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
	if (sub_init)
	{
		for (int i = 0; i < HOT_SUB_SLOTS; i++)
			if (sub_slots[i].in_use && sift_f2_inval_hits(sub_slots[i].relhash, hashvalue))
				sub_drop((int16) i);
	}
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
	{
		ScopeHotEntry *e = &hot_slots[i];

		if (e->kind != HOT_EMPTY)
			hot_drop(e);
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

static Size
hot_bytes(void)
{
	Size		bytes = 0;

	for (int i = 0; i < HOT_SUB_SLOTS; i++)
		bytes += sift_cache_cx_bytes(sub_slots[i].cx);
	for (int i = 0; i < HOT_DV_SLOTS; i++)
		bytes += sift_cache_cx_bytes(dv_slots[i].cx);
	for (int i = 0; i < HOT_SLAB_SLOTS; i++)
		bytes += sift_cache_cx_bytes(slab_slots[i].cx);
	for (int i = 0; i < HOT_LIVE_SLOTS; i++)
		bytes += sift_cache_cx_bytes(live_slots[i].cx);
	return bytes;
}

static void
ensure_registered(void)
{
	static const SiftCacheKind kind = {"scope_hot", hot_oldest, hot_evict_one, hot_evict_all, &hot_counts, hot_bytes};

	if (!hot_registered)
	{
		sift_cache_register(&kind);
		sift_f2_invalidator_register(hot_invalidate);
		hot_registered = true;
	}
}

static bool
mvcc_matches(bool settled, FullTransactionId settled_after, const SiftSnapVisKey *saved,
			 Snapshot snap, FullTransactionId snap_xmin)
{
	if (settled && FullTransactionIdIsValid(snap_xmin) &&
		(!FullTransactionIdIsValid(settled_after) || FullTransactionIdPrecedes(settled_after, snap_xmin)))
		return true;
	return sift_snap_vis_equal(saved, snap);
}

static SiftSnapVisKey
copy_snap_in(MemoryContext cx, Snapshot snap)
{
	const Size	bytes = sift_snap_vis_bytes(snap);

	return sift_snap_vis_copy(snap, bytes > 0 ? MemoryContextAlloc(cx, bytes) : NULL);
}

static bool
need_covers(SiftScopeNeedMask have, SiftScopeNeedMask want)
{
	return (have.meas_mask & want.meas_mask) == want.meas_mask &&
		(have.dim_mask & want.dim_mask) == want.dim_mask &&
		(have.map_mask & want.map_mask) == want.map_mask;
}

const char *
sift_scope_hot_sub_get(const ScopeHotSubKey *key, uint32 *len)
{
	int16		idx = sub_find(key);

	SIFT_XS_CACHE(hot_sub, idx != HOT_SUB_NONE);
	if (!sift_cache_counted(&hot_counts, idx != HOT_SUB_NONE))
		return NULL;
	sub_slots[idx].used = sift_cache_tick();
	if (sub_lru_head != idx)
	{
		sub_lru_unlink(idx);
		sub_lru_push_head(idx);
	}
	*len = sub_slots[idx].len;
	return sub_slots[idx].bytes;
}

bool
sift_scope_hot_sub_put(const ScopeHotSubKey *key, uint32 relhash, const char *bytes, uint32 len)
{
	MemoryContext cx;
	char	   *copy;
	int16		idx;
	uint32		b;

	ensure_registered();
	sub_ensure_init();
	idx = sub_find(key);
	if (idx != HOT_SUB_NONE)
	{
		if (sub_slots[idx].len == len)
		{
			sub_slots[idx].used = sift_cache_tick();
			if (sub_lru_head != idx)
			{
				sub_lru_unlink(idx);
				sub_lru_push_head(idx);
			}
			return true;
		}
		sub_drop(idx);
	}
	if (!sift_cache_room(Max(len, 1)))
		return false;
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope hot stream");
	copy = MemoryContextAlloc(cx, Max(len, 1));
	if (len > 0)
		memcpy(copy, bytes, len);
	sift_cache_adopt(cx);
	if (sub_free_head == HOT_SUB_NONE)
		sub_drop(sub_lru_tail);
	idx = sub_free_head;
	sub_free_head = sub_slots[idx].hash_next;
	b = sub_hash(key);
	sub_slots[idx] = (SubChunkSlot) {
		.in_use = true,
		.key = *key,
		.relhash = relhash,
		.len = len,
		.used = sift_cache_tick(),
		.cx = cx,
		.bytes = copy,
		.hash_next = sub_buckets[b],
		.lru_prev = HOT_SUB_NONE,
		.lru_next = HOT_SUB_NONE
	};
	sub_buckets[b] = idx;
	sub_lru_push_head(idx);
	if (!sift_cache_commit())
	{
		sub_drop(idx);
		return false;
	}
	return true;
}

static ScopeHotEntry *
claim_stream_slot(void)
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
			if (victim == NULL || hot_slots[i].used < victim->used)
				victim = &hot_slots[i];
		hot_drop(victim);
	}
	return victim;
}

bool
sift_scope_exact_cache_get(const RelFileLocator *locator, uint64 part_gen, uint64 *mask)
{
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
	{
		ScopeHotEntry *e = &hot_slots[i];

		if (e->kind == HOT_EXACT_MASK && RelFileLocatorEquals(e->locator, *locator) && e->meta_gen == part_gen)
		{
			sift_cache_counted(&hot_counts, true);
			e->used = sift_cache_tick();
			*mask = e->exact_mask;
			return true;
		}
	}
	sift_cache_counted(&hot_counts, false);
	return false;
}

void
sift_scope_exact_cache_put(const RelFileLocator *locator, uint64 part_gen, uint64 mask)
{
	ScopeHotEntry *e;

	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (hot_slots[i].kind == HOT_EXACT_MASK && RelFileLocatorEquals(hot_slots[i].locator, *locator) &&
			hot_slots[i].meta_gen == part_gen)
		{
			hot_slots[i].exact_mask = mask;
			hot_slots[i].used = sift_cache_tick();
			return;
		}
	if (!sift_cache_room(sizeof(ScopeHotEntry)))
		return;
	e = claim_stream_slot();
	e->kind = HOT_EXACT_MASK;
	e->locator = *locator;
	e->meta_gen = part_gen;
	e->exact_mask = mask;
	e->used = sift_cache_tick();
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

/* n rows of width bytes, copied into the current context; NULL stays NULL */
static void *
dup_rows(const void *src, uint32 n, Size width)
{
	return src != NULL ? memcpy(palloc((Size) n * width), src, (Size) n * width) : NULL;
}

static DvSlot *
claim_dv_slot(const SiftDvDeltaKey *key)
{
	DvSlot	   *victim = NULL;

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
			mvcc_matches(e->settled, e->settled_after, &e->vis, snap, snap_xmin))
		{
			sift_cache_counted(&hot_counts, true);
			e->used = sift_cache_tick();
			SIFT_XS_CACHE(dv_delta, true);
			return e->val;
		}
	}
	sift_cache_counted(&hot_counts, false);
	SIFT_XS_CACHE(dv_delta, false);
	return NULL;
}

void
sift_scope_dv_delta_put(const SiftDvDeltaKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftDvDeltaEntry *val)
{
	const uint32 n = val->nrows;
	MemoryContext cx,
				old;
	SiftDvDeltaEntry *v;
	SiftSnapVisKey snap_copy;
	DvSlot	   *e;

	if (!sift_cache_room(dv_entry_bytes(val)))
		return;
	ensure_registered();
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope dv delta");
	snap_copy = copy_snap_in(cx, snap);
	old = MemoryContextSwitchTo(cx);
	v = palloc0(sizeof(*v));
	*v = (SiftDvDeltaEntry) {.nrows = n,.nmeas = val->nmeas,.ndims = val->ndims,.has_time = val->has_time};
	if (n > 0)
	{
		v->member = dup_rows(val->member, n, sizeof(int64));
		if (val->has_time)
		{
			v->time = dup_rows(val->time, n, sizeof(int64));
			v->time_null = val->time != NULL ? dup_rows(val->time_null, n, 1) : NULL;
		}
		for (uint16 d = 0; d < val->ndims; d++)
			v->dim[d] = dup_rows(val->dim[d], n, sizeof(int64));
		for (uint16 m = 0; m < val->nmeas; m++)
			if (val->meas[m] != NULL)
			{
				v->meas[m] = dup_rows(val->meas[m], n, sizeof(int64));
				v->meas_null[m] = dup_rows(val->meas_null[m], n, 1);
			}
	}
	MemoryContextSwitchTo(old);
	sift_cache_adopt(cx);
	e = claim_dv_slot(key);
	*e = (DvSlot) {.in_use = true,.key = *key,.settled = settled,.settled_after = settled_after,.vis = snap_copy,.val = v,.cx = cx,.used = sift_cache_tick()};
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
claim_slab_slot(const SiftSlabCacheKey *key)
{
	SlabSlot   *victim = NULL;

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
	return victim;
}

const SiftSlabCacheEntry *
sift_scope_slab_cache_get(const SiftSlabCacheKey *key, Snapshot snap, FullTransactionId snap_xmin)
{
	for (int i = 0; i < HOT_SLAB_SLOTS; i++)
	{
		SlabSlot   *e = &slab_slots[i];

		if (e->in_use && slab_key_eq(&e->key, key) &&
			mvcc_matches(e->settled, e->settled_after, &e->vis, snap, snap_xmin))
		{
			sift_cache_counted(&hot_counts, true);
			e->used = sift_cache_tick();
			SIFT_XS_CACHE(slab, true);
			return e->val;
		}
	}
	sift_cache_counted(&hot_counts, false);
	SIFT_XS_CACHE(slab, false);
	return NULL;
}

void
sift_scope_slab_cache_put(const SiftSlabCacheKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftSlabCacheEntry *val)
{
	const uint32 n = val->nrows;
	MemoryContext cx,
				old;
	SiftSlabCacheEntry *v;
	SiftSnapVisKey snap_copy;
	SlabSlot   *e;

	if (!sift_cache_room(slab_entry_bytes(val)))
		return;
	ensure_registered();
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope slab delta");
	snap_copy = copy_snap_in(cx, snap);
	old = MemoryContextSwitchTo(cx);
	v = palloc0(sizeof(*v));
	*v = (SiftSlabCacheEntry) {.nrows = n,.nmeas = val->nmeas,.ndims = val->ndims,.nrings = val->nrings,.has_time = val->has_time,
		.is_href = val->is_href,.exact = val->exact,.time_min = val->time_min,.time_max = val->time_max};
	if (n > 0)
	{
		v->member = dup_rows(val->member, n, sizeof(int64));
		v->tid = dup_rows(val->tid, n, sizeof(uint64));
		/* check-memory: allow bounded by SIFT_SLAB_CACHE_MAX_ROWS and sift_cache_room */
		v->raw_row = dup_rows(val->raw_row, n, sizeof(uint32));
		if (val->has_time)
		{
			v->time = dup_rows(val->time, n, sizeof(int64));
			v->time_null = val->time != NULL ? dup_rows(val->time_null, n, 1) : NULL;
		}
		for (uint8 q = 1; q < val->nrings; q++)
			if (val->ring[q - 1] != NULL)
			{
				v->ring[q - 1] = dup_rows(val->ring[q - 1], n, sizeof(int64));
				v->ring_null[q - 1] = dup_rows(val->ring_null[q - 1], n, 1);
			}
		for (uint16 d = 0; d < val->ndims; d++)
			v->dim[d] = dup_rows(val->dim[d], n, sizeof(int64));
		for (uint16 m = 0; m < val->nmeas; m++)
			if (val->meas[m] != NULL)
			{
				v->meas[m] = dup_rows(val->meas[m], n, sizeof(int64));
				v->meas_null[m] = dup_rows(val->meas_null[m], n, 1);
			}
	}
	MemoryContextSwitchTo(old);
	sift_cache_adopt(cx);
	e = claim_slab_slot(key);
	*e = (SlabSlot) {.in_use = true,.key = *key,.settled = settled,.settled_after = settled_after,.vis = snap_copy,.val = v,.cx = cx,.used = sift_cache_tick()};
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
claim_live_slot(const SiftLiveCubeKey *key)
{
	LiveCubeSlot *victim = NULL;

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
			mvcc_matches(e->settled, e->settled_after, &e->vis, snap, snap_xmin))
		{
			sift_cache_counted(&hot_counts, true);
			e->used = sift_cache_tick();
			if (e->cube == NULL)
				*is_empty = true;
			else
			{
				*is_empty = false;
				sift_scube_copy(out, e->cube);
			}
			SIFT_XS_CACHE(live_cube, true);
			return true;
		}
	}
	sift_cache_counted(&hot_counts, false);
	SIFT_XS_CACHE(live_cube, false);
	return false;
}

void
sift_scope_live_cube_put(const SiftLiveCubeKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftScopeCubeAcc *cube)
{
	MemoryContext cx,
				old;
	SiftScopeCubeAcc *c = NULL;
	SiftSnapVisKey snap_copy;
	LiveCubeSlot *e;

	if (!sift_cache_room(cube != NULL ? sift_scube_bytes(cube) : sizeof(LiveCubeSlot)))
		return;
	ensure_registered();
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope live cube");
	snap_copy = copy_snap_in(cx, snap);
	if (cube != NULL)
	{
		old = MemoryContextSwitchTo(cx);
		c = palloc(sizeof(*c));
		sift_scube_copy(c, cube);
		c->shape.bin_cut = NULL;
		MemoryContextSwitchTo(old);
	}
	sift_cache_adopt(cx);
	e = claim_live_slot(key);
	*e = (LiveCubeSlot) {.in_use = true,.key = *key,.settled = settled,.settled_after = settled_after,.vis = snap_copy,.cube = c,.cx = cx,.used = sift_cache_tick()};
	if (!sift_cache_commit())
		live_drop(e);
}

void
sift_scope_hot_cache_forget(const RelFileLocator *locator)
{
	if (sub_init)
	{
		for (int i = 0; i < HOT_SUB_SLOTS; i++)
			if (sub_slots[i].in_use && RelFileLocatorEquals(sub_slots[i].key.locator, *locator))
				sub_drop((int16) i);
	}
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (hot_slots[i].kind != HOT_EMPTY && RelFileLocatorEquals(hot_slots[i].locator, *locator))
			hot_drop(&hot_slots[i]);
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
