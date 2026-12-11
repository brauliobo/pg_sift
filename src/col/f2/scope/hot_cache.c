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
#include "core/cache_slot.h"
#include "core/cachebudget.h"
#ifndef PGSHIM_H
#include "core/shm/block_cache.h"
#endif
#include "core/visibility/snapkey.h"

/* What every entry of the pools below keeps beside its slot: the relation it reads, for invalidation and forget */
typedef struct HotHead
{
	SiftCacheSlot slot;
	RelFileLocator locator;
	uint32		relhash;
	bool		has_relhash;	/* false: any invalidation drops it */
} HotHead;

/* When an MVCC entry answers a snapshot: always once it settled before its xmin, else under the snapshot it was made in */
typedef struct HotVis
{
	bool		settled;
	FullTransactionId settled_after;
	SiftSnapVisKey vis;
} HotVis;

typedef struct ExactSlot
{
	HotHead		h;
	uint64		part_gen;
	uint64		exact_mask;
} ExactSlot;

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
	HotHead		h;
	HotVis		mv;
	SiftDvDeltaKey key;
	SiftDvDeltaEntry *val;
} DvSlot;

typedef struct SlabSlot
{
	HotHead		h;
	HotVis		mv;
	SiftSlabCacheKey key;
	SiftSlabCacheEntry *val;
} SlabSlot;

typedef struct LiveCubeSlot
{
	HotHead		h;
	HotVis		mv;
	SiftLiveCubeKey key;
	SiftScopeCubeAcc *cube;
} LiveCubeSlot;

#define HOT_STREAM_SLOTS	32
#define HOT_DV_SLOTS		64
#define HOT_SLAB_SLOTS		64
#define HOT_LIVE_SLOTS		64

static ExactSlot exact_slots[HOT_STREAM_SLOTS];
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
static SiftPinCache exact_cache = SIFT_PIN_CACHE(exact_slots, NULL);
static SiftPinCache dv_cache = SIFT_PIN_CACHE(dv_slots, NULL);
static SiftPinCache slab_cache = SIFT_PIN_CACHE(slab_slots, NULL);
static SiftPinCache live_cache = SIFT_PIN_CACHE(live_slots, NULL);
static SiftPinCache *const pools[] = {&exact_cache, &dv_cache, &slab_cache, &live_cache};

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

	h ^= k->chunk_gen * UINT64CONST(0x9e3779b97f4a7c15);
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
		a->chunk_gen == b->chunk_gen && a->stream_id == b->stream_id && a->sub_idx == b->sub_idx;
}

static void
sub_lru_unlink(int16 idx)
{
	SubChunkSlot *s = &sub_slots[idx];

	*(s->lru_prev != HOT_SUB_NONE ? &sub_slots[s->lru_prev].lru_next : &sub_lru_head) = s->lru_next;
	*(s->lru_next != HOT_SUB_NONE ? &sub_slots[s->lru_next].lru_prev : &sub_lru_tail) = s->lru_prev;
	s->lru_prev = s->lru_next = HOT_SUB_NONE;
}

static void
sub_lru_push_head(int16 idx)
{
	SubChunkSlot *s = &sub_slots[idx];

	s->lru_prev = HOT_SUB_NONE;
	s->lru_next = sub_lru_head;
	*(sub_lru_head != HOT_SUB_NONE ? &sub_slots[sub_lru_head].lru_prev : &sub_lru_tail) = idx;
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

/* The oldest entry nobody pins in the pools and the sub-chunks: its pool (NULL for the sub-chunk tail) */
static SiftCacheSlot *
hot_victim(const SiftPinCache **pool, uint64 *oldest)
{
	SiftCacheSlot *best = NULL;

	*pool = NULL;
	*oldest = sub_lru_tail != HOT_SUB_NONE ? sub_slots[sub_lru_tail].used : UINT64_MAX;
	for (int i = 0; i < lengthof(pools); i++)
	{
		SiftCacheSlot *s = sift_pin_cache_victim(pools[i]);

		if (s != NULL && s->used < *oldest)
		{
			*oldest = s->used;
			*pool = pools[i];
			best = s;
		}
	}
	return best;
}

static uint64
hot_oldest(void *ctx pg_attribute_unused())
{
	const SiftPinCache *pool;
	uint64		oldest;

	(void) hot_victim(&pool, &oldest);
	return oldest;
}

static bool
hot_evict_one(void *ctx pg_attribute_unused())
{
	const SiftPinCache *pool;
	uint64		oldest;
	SiftCacheSlot *s = hot_victim(&pool, &oldest);

	if (s != NULL)
		sift_pin_cache_drop(pool, s);
	else if (sub_lru_tail != HOT_SUB_NONE)
		sub_drop(sub_lru_tail);
	else
		return false;
	return true;
}

static void
hot_evict_all(void *ctx pg_attribute_unused())
{
	while (sub_lru_tail != HOT_SUB_NONE)
		sub_drop(sub_lru_tail);
	for (int i = 0; i < lengthof(pools); i++)
		sift_pin_cache_drop_all(pools[i]);
}

static bool
head_inval_hit(const SiftCacheSlot *s, const void *arg)
{
	const HotHead *h = (const HotHead *) s;

	return !h->has_relhash || sift_f2_inval_hits(h->relhash, *(const uint32 *) arg);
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
	for (int i = 0; i < lengthof(pools); i++)
		sift_pin_cache_drop_if(pools[i], head_inval_hit, &hashvalue);
}

static Size
hot_bytes(void *ctx pg_attribute_unused())
{
	Size		bytes = 0;

	for (int i = 0; i < HOT_SUB_SLOTS; i++)
		bytes += sift_cache_cx_bytes(sub_slots[i].cx);
	for (int i = 0; i < lengthof(pools); i++)
		bytes += sift_pin_cache_bytes(pools[i]);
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

/* A slot of pool for an entry built in cx, after the entries of the same key went (stale while pinned); NULL, cx gone, when every slot is pinned */
static HotHead *
hot_claim(const SiftPinCache *pool, bool (*same) (const SiftCacheSlot *s, const void *key), const void *key, MemoryContext cx)
{
	SiftCacheSlot *s;

	ensure_registered();
	if ((s = sift_pin_cache_replace(pool, same, key)) == NULL)
	{
		if (cx != NULL)
			sift_cache_delete_context(cx);
		return NULL;
	}
	if (cx != NULL)
		sift_cache_adopt(cx);
	sift_pin_cache_fill(s, cx);
	return (HotHead *) s;
}

static void
hot_commit(const SiftPinCache *pool, HotHead *h, const RelFileLocator *locator, uint32 relhash, bool has_relhash)
{
	h->locator = *locator;
	h->relhash = relhash;
	h->has_relhash = has_relhash;
	if (!sift_cache_commit())
		sift_pin_cache_drop(pool, &h->slot);
}

static HotVis
hot_vis(MemoryContext cx, Snapshot snap, bool settled, FullTransactionId settled_after)
{
	const Size	bytes = sift_snap_vis_bytes(snap);

	return (HotVis) {.settled = settled,.settled_after = settled_after,.vis = sift_snap_vis_copy(snap, bytes > 0 ? MemoryContextAlloc(cx, bytes) : NULL)};
}

/* A hit of a lookup: counted, its entry pinned to the reader when pin is asked */
static bool
hot_hit(const SiftPinCache *pool, HotHead *h, SiftCachePin **pin)
{
	sift_cache_counted(&hot_counts, h != NULL);
	if (h == NULL)
		return false;
	if (pin != NULL)
		*pin = sift_pin_cache_pin(pool, &h->slot, CurrentMemoryContext);
	else
		h->slot.used = sift_cache_tick();
	return true;
}

static bool
settled_visible(const HotVis *mv, FullTransactionId snap_xmin)
{
	return mv->settled && FullTransactionIdIsValid(snap_xmin) &&
		(!FullTransactionIdIsValid(mv->settled_after) || FullTransactionIdPrecedes(mv->settled_after, snap_xmin));
}

static bool
mvcc_matches(const HotVis *mv, Snapshot snap, FullTransactionId snap_xmin)
{
	return settled_visible(mv, snap_xmin) || sift_snap_vis_equal(&mv->vis, snap);
}

static bool
need_covers(SiftScopeNeedMask have, SiftScopeNeedMask want)
{
	return (have.meas_mask & want.meas_mask) == want.meas_mask &&
		(have.dim_mask & want.dim_mask) == want.dim_mask &&
		(have.map_mask & want.map_mask) == want.map_mask &&
		(!want.distinct || have.distinct) && (!want.dim_bins || have.dim_bins);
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

#ifndef PGSHIM_H
static inline void
sub_bc_key(const ScopeHotSubKey *key, SiftShmBlockKey *out)
{
	sift_shm_block_key_init(out, &key->locator, key->chunk_gen, key->stream_id, key->sub_idx,
							SIFT_SHM_BLK_RAW, SIFT_SHM_BLK_F_F21 | SIFT_SHM_BLK_F_DECODED);
}
#endif

bool
sift_scope_hot_sub_copy(const ScopeHotSubKey *key, uint32 off, uint32 len, uint32 expect_total, char *dst)
{
	uint32		clen = 0;
	const char *cached;

#ifndef PGSHIM_H
	if (sift_shm_block_cache_enabled())
	{
		SiftShmBlockKey bkey;
		SiftShmBlockPin pin;

		sub_bc_key(key, &bkey);
		if (sift_shm_block_cache_get(&bkey, &pin))
		{
			bool		ok = (pin.bytes == expect_total && off <= pin.bytes && len <= pin.bytes - off);

			if (ok && len > 0)
				memcpy(dst, (const char *) pin.data + off, len);
			sift_shm_block_cache_unpin(&pin);
			if (ok)
				return true;
		}
	}
#endif
	cached = sift_scope_hot_sub_get(key, &clen);
	if (cached == NULL || clen != expect_total || off > clen || len > clen - off)
		return false;
	if (len > 0)
		memcpy(dst, cached + off, len);
	return true;
}

bool
sift_scope_hot_sub_put(const ScopeHotSubKey *key, uint32 relhash, const char *bytes, uint32 len)
{
	MemoryContext cx;
	char	   *copy;
	int16		idx;
	uint32		b;

#ifndef PGSHIM_H
	if (sift_shm_block_cache_enabled())
	{
		SiftShmBlockKey bkey;

		sub_bc_key(key, &bkey);
		if (sift_shm_block_cache_put(&bkey, bytes, len, 0, 0, NULL))
			return true;
	}
#endif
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

static bool
exact_same(const SiftCacheSlot *s, const void *key)
{
	const ExactSlot *e = (const ExactSlot *) s;
	const ExactSlot *k = key;

	return RelFileLocatorEquals(e->h.locator, k->h.locator) && e->part_gen == k->part_gen;
}

static ExactSlot *
exact_find(const RelFileLocator *locator, uint64 part_gen)
{
	const ExactSlot k = {.h = {.locator = *locator},.part_gen = part_gen};

	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (sift_cache_slot_live(&exact_slots[i].h.slot) && exact_same(&exact_slots[i].h.slot, &k))
			return &exact_slots[i];
	return NULL;
}

bool
sift_scope_exact_cache_get(const RelFileLocator *locator, uint64 part_gen, uint64 *mask)
{
	ExactSlot  *e = exact_find(locator, part_gen);

	if (!hot_hit(&exact_cache, e != NULL ? &e->h : NULL, NULL))
		return false;
	*mask = e->exact_mask;
	return true;
}

void
sift_scope_exact_cache_put(const RelFileLocator *locator, uint64 part_gen, uint64 mask)
{
	const ExactSlot k = {.h = {.locator = *locator},.part_gen = part_gen};
	ExactSlot  *e;

	if (!sift_cache_room(sizeof(ExactSlot)) || (e = (ExactSlot *) hot_claim(&exact_cache, exact_same, &k, NULL)) == NULL)
		return;
	e->part_gen = part_gen;
	e->exact_mask = mask;
	hot_commit(&exact_cache, &e->h, locator, 0, false);
}

static bool
dv_key_base_eq(const SiftDvDeltaKey *a, const SiftDvDeltaKey *b)
{
	return RelFileLocatorEquals(a->locator, b->locator) &&
		a->part_gen == b->part_gen && a->dv_gen == b->dv_gen &&
		RelFileLocatorEquals(a->summary, b->summary) &&
		a->ord == b->ord && a->meta_gen == b->meta_gen && a->excl_key == b->excl_key;
}

static bool
dv_stamp_eq(const SiftDvDeltaKey *a, const SiftDvDeltaKey *b)
{
	return a->dv_lsn == b->dv_lsn && a->dv_count == b->dv_count && a->dv_pages == b->dv_pages;
}

static bool
dv_same(const SiftCacheSlot *s, const void *key)
{
	const DvSlot *e = (const DvSlot *) s;
	const DvSlot *v = key;

	return dv_key_base_eq(&e->key, &v->key) &&
		((dv_stamp_eq(&e->key, &v->key) && (!e->mv.settled || v->mv.settled)) ||
		 (e->mv.settled && v->mv.settled && e->key.dv_pages < v->key.dv_pages && need_covers(v->key.need, e->key.need)));
}

static inline void *
pack_copy(char **p, const void *src, Size bytes)
{
	void	   *dst = *p;

	if (src != NULL)
		memcpy(dst, src, bytes);
	else
		memset(dst, 0, bytes);
	*p += bytes;
	return dst;
}

static Size
dv_data_bytes(const SiftDvDeltaEntry *v)
{
	Size		per_row = sizeof(int64) + ((v->has_time && v->time != NULL) ? sizeof(int64) + 1 : 0);

	for (uint16 d = 0; d < v->ndims; d++)
		if (v->dim[d] != NULL)
			per_row += sizeof(int64);
	for (uint16 m = 0; m < v->nmeas; m++)
		if (v->meas[m] != NULL)
			per_row += sizeof(int64) + 1;
	return (Size) v->nrows * per_row;
}

const SiftDvDeltaEntry *
sift_scope_dv_delta_get(const SiftDvDeltaKey *key, Snapshot snap, FullTransactionId snap_xmin, SiftCachePin **pin, bool *exact)
{
	DvSlot	   *hit = NULL;
	DvSlot	   *prefix = NULL;

	*exact = true;
#ifndef PGSHIM_H
	const SiftDvDeltaEntry *shm = sift_scope_dv_shm_get(key, snap_xmin, pin);

	if (shm != NULL)
	{
		SIFT_XS_CACHE(dv_delta, true);
		return shm;
	}
#endif
	for (int i = 0; hit == NULL && i < HOT_DV_SLOTS; i++)
	{
		DvSlot	   *e = &dv_slots[i];

		if (!sift_cache_slot_live(&e->h.slot) || !dv_key_base_eq(&e->key, key) || !need_covers(e->key.need, key->need))
			continue;
		if (dv_stamp_eq(&e->key, key) && mvcc_matches(&e->mv, snap, snap_xmin))
			hit = e;
		else if (e->val->nselected > 0 && e->key.dv_pages < key->dv_pages && settled_visible(&e->mv, snap_xmin) &&
				 (prefix == NULL || prefix->key.dv_pages < e->key.dv_pages))
			prefix = e;
	}
	SIFT_XS_CACHE(dv_delta, hit != NULL);
	*exact = hit != NULL;
	if (hit == NULL)
		hit = prefix;
	return hot_hit(&dv_cache, hit != NULL ? &hit->h : NULL, pin) ? hit->val : NULL;
}

void
sift_scope_dv_delta_put(const SiftDvDeltaKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftDvDeltaEntry *val)
{
	const Size	dbytes = dv_data_bytes(val);
	const Size	selected_bytes = (Size) val->nselected * sizeof(uint64);
	const Size	sz = MAXALIGN(sizeof(*val)) + selected_bytes + dbytes;
	const uint32 n = val->nrows;
	MemoryContext cx,
				old;
	SiftDvDeltaEntry *v;
	HotVis		mv;
	DvSlot	   *e;

#ifndef PGSHIM_H
	if (settled && sift_scope_dv_shm_put(key, settled_after, val, dbytes) && selected_bytes == 0)
		return;
#endif
	if (!sift_cache_room(sz))
		return;
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope dv delta");
	mv = hot_vis(cx, snap, settled, settled_after);
	old = MemoryContextSwitchTo(cx);
	{
		char	   *buf = palloc(sz);
		char	   *p = buf + MAXALIGN(sizeof(*v));

		v = (SiftDvDeltaEntry *) buf;
		*v = (SiftDvDeltaEntry) {.nrows = n,.nmeas = val->nmeas,.ndims = val->ndims,.has_time = val->has_time};
		if (selected_bytes > 0)
		{
			v->nselected = val->nselected;
			v->selected = pack_copy(&p, val->selected, selected_bytes);
		}
		if (n > 0)
		{
			const Size	n8 = (Size) n * sizeof(int64);

			v->member = pack_copy(&p, val->member, n8);
			if (val->has_time && val->time != NULL)
				v->time = pack_copy(&p, val->time, n8);
			for (uint16 d = 0; d < val->ndims; d++)
				if (val->dim[d] != NULL)
					v->dim[d] = pack_copy(&p, val->dim[d], n8);
			for (uint16 m = 0; m < val->nmeas; m++)
				if (val->meas[m] != NULL)
					v->meas[m] = pack_copy(&p, val->meas[m], n8);
			if (val->has_time && val->time != NULL)
				v->time_null = pack_copy(&p, val->time_null, n);
			for (uint16 m = 0; m < val->nmeas; m++)
				if (val->meas[m] != NULL)
					v->meas_null[m] = pack_copy(&p, val->meas_null[m], n);
		}
	}
	MemoryContextSwitchTo(old);
	const DvSlot claim = {.key = *key,.mv = mv};

	if ((e = (DvSlot *) hot_claim(&dv_cache, dv_same, &claim, cx)) == NULL)
		return;
	e->mv = mv;
	e->key = *key;
	e->val = v;
	hot_commit(&dv_cache, &e->h, &key->locator, key->relhash, key->has_relhash);
}

static bool
slab_key_eq(const SiftSlabCacheKey *a, const SiftSlabCacheKey *b)
{
	return RelFileLocatorEquals(a->locator, b->locator) &&
		a->part_id == b->part_id && a->slab_blk == b->slab_blk &&
		a->part_gen == b->part_gen && a->dv_gen == b->dv_gen &&
		a->dv_lsn == b->dv_lsn && a->dv_count == b->dv_count && a->dv_pages == b->dv_pages &&
		a->keyed == b->keyed && (!a->keyed || a->scope_key == b->scope_key) &&
		need_covers(a->need, b->need) && need_covers(b->need, a->need) &&
		a->slab_lsn == b->slab_lsn && a->slab_count == b->slab_count && a->slab_pages == b->slab_pages &&
		a->pend_del_blk == b->pend_del_blk && a->pd_lsn == b->pd_lsn &&
		a->pd_count == b->pd_count && a->pd_pages == b->pd_pages &&
		RelFileLocatorEquals(a->summary, b->summary) &&
		a->ord == b->ord && a->meta_gen == b->meta_gen && a->excl_leaf == b->excl_leaf;
}

static bool
slab_same(const SiftCacheSlot *s, const void *key)
{
	return slab_key_eq(&((const SlabSlot *) s)->key, key);
}

static Size
slab_data_bytes(const SiftSlabCacheEntry *v)
{
	Size		per_row = sizeof(int64) + sizeof(uint64) + sizeof(uint32) + (v->granule != NULL ? sizeof(uint32) : 0) +
		((v->has_time && v->time != NULL) ? sizeof(int64) + 1 : 0);

	for (uint8 q = 1; q < v->nrings; q++)
		if (v->ring[q - 1] != NULL)
			per_row += sizeof(int64) + 1;
	for (uint16 d = 0; d < v->ndims; d++)
		if (v->dim[d] != NULL)
			per_row += sizeof(int64);
	for (uint16 m = 0; m < v->nmeas; m++)
		if (v->meas[m] != NULL)
			per_row += sizeof(int64) + 1;
	return (Size) v->nrows * per_row;
}

const SiftSlabCacheEntry *
sift_scope_slab_cache_get(const SiftSlabCacheKey *key, Snapshot snap, FullTransactionId snap_xmin, SiftCachePin **pin)
{
#ifndef PGSHIM_H
	const SiftSlabCacheEntry *shm = key->part_gen == 0 ? sift_scope_slab_shm_get(key, snap_xmin, pin) : NULL;

	if (shm != NULL)
	{
		SIFT_XS_CACHE(slab, true);
		return shm;
	}
#endif
	SlabSlot   *hit = NULL;

	for (int i = 0; hit == NULL && i < HOT_SLAB_SLOTS; i++)
	{
		SlabSlot   *e = &slab_slots[i];

		if (sift_cache_slot_live(&e->h.slot) && slab_key_eq(&e->key, key) && mvcc_matches(&e->mv, snap, snap_xmin))
			hit = e;
	}
	SIFT_XS_CACHE(slab, hit != NULL);
	return hot_hit(&slab_cache, hit != NULL ? &hit->h : NULL, pin) ? hit->val : NULL;
}

void
sift_scope_slab_cache_put(const SiftSlabCacheKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftSlabCacheEntry *val)
{
	const Size	dbytes = slab_data_bytes(val);
	const Size	sz = MAXALIGN(sizeof(*val)) + dbytes;
	const uint32 n = val->nrows;
	MemoryContext cx,
				old;
	SiftSlabCacheEntry *v;
	HotVis		mv;
	SlabSlot   *e;

#ifndef PGSHIM_H
	if (key->part_gen == 0 && settled && sift_scope_slab_shm_put(key, settled_after, val, dbytes))
		return;
#endif
	if (!sift_cache_room(sz))
		return;
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope slab delta");
	mv = hot_vis(cx, snap, settled, settled_after);
	old = MemoryContextSwitchTo(cx);
	{
		/* check-memory: allow bounded by SIFT_SLAB_CACHE_MAX_ROWS and sift_cache_room */
		char	   *buf = palloc(sz);
		char	   *p = buf + MAXALIGN(sizeof(*v));

		v = (SiftSlabCacheEntry *) buf;
		*v = (SiftSlabCacheEntry) {.nrows = n,.nmeas = val->nmeas,.ndims = val->ndims,.nrings = val->nrings,.has_time = val->has_time,
			.is_href = val->is_href,.exact = val->exact,.time_min = val->time_min,.time_max = val->time_max};
		if (n > 0)
		{
			const Size	n8 = (Size) n * sizeof(int64);

			v->member = pack_copy(&p, val->member, n8);
			v->tid = pack_copy(&p, val->tid, n8);
			if (val->has_time && val->time != NULL)
				v->time = pack_copy(&p, val->time, n8);
			for (uint8 q = 1; q < val->nrings; q++)
				if (val->ring[q - 1] != NULL)
					v->ring[q - 1] = pack_copy(&p, val->ring[q - 1], n8);
			for (uint16 d = 0; d < val->ndims; d++)
				if (val->dim[d] != NULL)
					v->dim[d] = pack_copy(&p, val->dim[d], n8);
			for (uint16 m = 0; m < val->nmeas; m++)
				if (val->meas[m] != NULL)
					v->meas[m] = pack_copy(&p, val->meas[m], n8);
			v->raw_row = pack_copy(&p, val->raw_row, (Size) n * sizeof(uint32));
			if (val->granule != NULL)
				v->granule = pack_copy(&p, val->granule, (Size) n * sizeof(uint32));
			if (val->has_time && val->time != NULL)
				v->time_null = pack_copy(&p, val->time_null, n);
			for (uint8 q = 1; q < val->nrings; q++)
				if (val->ring[q - 1] != NULL)
					v->ring_null[q - 1] = pack_copy(&p, val->ring_null[q - 1], n);
			for (uint16 m = 0; m < val->nmeas; m++)
				if (val->meas[m] != NULL)
					v->meas_null[m] = pack_copy(&p, val->meas_null[m], n);
		}
	}
	MemoryContextSwitchTo(old);
	if ((e = (SlabSlot *) hot_claim(&slab_cache, slab_same, key, cx)) == NULL)
		return;
	e->mv = mv;
	e->key = *key;
	e->val = v;
	hot_commit(&slab_cache, &e->h, &key->locator, key->relhash, key->has_relhash);
}

static bool
live_key_base_eq(const SiftLiveCubeKey *a, const SiftLiveCubeKey *b)
{
	return RelFileLocatorEquals(a->locator, b->locator) &&
		RelFileLocatorEquals(a->summary, b->summary) && a->meta_gen == b->meta_gen && a->dv_sig == b->dv_sig &&
		a->ord == b->ord && a->excl_leaf == b->excl_leaf &&
		a->unfiltered_excl == b->unfiltered_excl &&
		a->distinct == b->distinct &&
		a->scope_key == b->scope_key && a->month_id == b->month_id;
}

static bool
live_same(const SiftCacheSlot *s, const void *key)
{
	return live_key_base_eq(&((const LiveCubeSlot *) s)->key, key);
}

bool
sift_scope_live_cube_get(const SiftLiveCubeKey *key, Snapshot snap, FullTransactionId snap_xmin, SiftScopeCubeAcc *out, bool *is_empty)
{
	LiveCubeSlot *hit = NULL;

	for (int i = 0; hit == NULL && i < HOT_LIVE_SLOTS; i++)
	{
		LiveCubeSlot *e = &live_slots[i];

		if (sift_cache_slot_live(&e->h.slot) && live_key_base_eq(&e->key, key) && need_covers(e->key.need, key->need) && mvcc_matches(&e->mv, snap, snap_xmin))
			hit = e;
	}
	SIFT_XS_CACHE(live_cube, hit != NULL);
	if (!hot_hit(&live_cache, hit != NULL ? &hit->h : NULL, NULL))
		return false;
	*is_empty = hit->cube == NULL;
	if (hit->cube != NULL)
		sift_scube_copy(out, hit->cube);
	return true;
}

void
sift_scope_live_cube_put(const SiftLiveCubeKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftScopeCubeAcc *cube)
{
	MemoryContext cx,
				old;
	SiftScopeCubeAcc *c = NULL;
	HotVis		mv;
	LiveCubeSlot *e;

	if (!sift_cache_room(cube != NULL ? sift_scube_bytes(cube) : sizeof(LiveCubeSlot)))
		return;
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope live cube");
	mv = hot_vis(cx, snap, settled, settled_after);
	if (cube != NULL)
	{
		old = MemoryContextSwitchTo(cx);
		c = palloc(sizeof(*c));
		sift_scube_copy(c, cube);
		MemoryContextSwitchTo(old);
	}
	if ((e = (LiveCubeSlot *) hot_claim(&live_cache, live_same, key, cx)) == NULL)
		return;
	e->mv = mv;
	e->key = *key;
	e->cube = c;
	hot_commit(&live_cache, &e->h, &key->locator, key->relhash, key->has_relhash);
}

static bool
head_of_rel(const SiftCacheSlot *s, const void *locator)
{
	return RelFileLocatorEquals(((const HotHead *) s)->locator, *(const RelFileLocator *) locator);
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
	for (int i = 0; i < lengthof(pools); i++)
		sift_pin_cache_drop_if(pools[i], head_of_rel, locator);
#ifndef PGSHIM_H
	sift_shm_block_cache_invalidate_rel(locator);
#endif
}
