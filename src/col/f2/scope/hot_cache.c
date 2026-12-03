/*
 * col/f2/scope/hot_cache.c - cross-query LRU cache for Hot Scope v2 streams,
 * variant exactness masks, MVCC-safe per-part DV mini-deltas, per-L0-slab
 * mini-deltas, and rebuilt object-live cubes.
 */
#include "postgres.h"

#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/hot_cache.h"
#include "col/f2/store/store.h"
#include "core/cachebudget.h"
#ifndef PGSHIM_H
#include "core/shm/block_cache.h"
#endif

typedef enum HotSlotKind
{
	HOT_EMPTY = 0,
	HOT_EXACT_MASK
} HotSlotKind;

struct ScopeHotEntry
{
	HotSlotKind kind;
	RelFileLocator locator;
	uint32		relhash;
	bool		has_relhash;
	uint64		meta_gen;
	uint64		used;
	MemoryContext cx;
	uint64		exact_mask;
};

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

static void
slot_drop(void *slot, Size sz, MemoryContext cx)
{
	if (cx != NULL)
		sift_cache_delete_context(cx);
	memset(slot, 0, sz);
}

#define hot_drop(e)		slot_drop((e), sizeof(*(e)), (e)->cx)
#define dv_drop(e)		slot_drop((e), sizeof(*(e)), (e)->cx)
#define slab_drop(e)	slot_drop((e), sizeof(*(e)), (e)->cx)
#define live_drop(e)	slot_drop((e), sizeof(*(e)), (e)->cx)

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
	int			best_pool = -1,
				best_idx = -1;
	uint64		oldest = UINT64_MAX;

#define CHECK_OLDEST(pool, idx, used_val) \
	do { if ((used_val) < oldest) { oldest = (used_val); best_pool = (pool); best_idx = (idx); } } while (0)

	if (sub_lru_tail != HOT_SUB_NONE)
		CHECK_OLDEST(4, sub_lru_tail, sub_slots[sub_lru_tail].used);
	for (int i = 0; i < HOT_STREAM_SLOTS; i++)
		if (hot_slots[i].kind != HOT_EMPTY)
			CHECK_OLDEST(0, i, hot_slots[i].used);
	for (int i = 0; i < HOT_DV_SLOTS; i++)
		if (dv_slots[i].in_use)
			CHECK_OLDEST(1, i, dv_slots[i].used);
	for (int i = 0; i < HOT_SLAB_SLOTS; i++)
		if (slab_slots[i].in_use)
			CHECK_OLDEST(2, i, slab_slots[i].used);
	for (int i = 0; i < HOT_LIVE_SLOTS; i++)
		if (live_slots[i].in_use)
			CHECK_OLDEST(3, i, live_slots[i].used);
#undef CHECK_OLDEST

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

		if (e->kind != HOT_EMPTY && (!e->has_relhash || sift_f2_inval_hits(e->relhash, hashvalue)))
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

const char *
sift_scope_hot_sub_get(const ScopeHotSubKey *key, uint32 *len)
{
	int16		idx = sub_find(key);

	if (idx == HOT_SUB_NONE)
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
	sift_shm_block_key_init(out, &key->locator, key->part_gen, key->stream_id, key->sub_idx,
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
	/* Allocate and populate before touching any slot so OOM cannot leak or corrupt a slot */
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope hot stream");
	copy = MemoryContextAlloc(cx, Max(len, 1));
	if (len > 0)
		memcpy(copy, bytes, len);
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
	sift_cache_adopt(cx);
	if (!sift_cache_commit())
	{
		sub_drop(idx);
		return false;
	}
	return true;
}

/* Legacy hot_cache.h stream API compat stubs (superseded by per-sub-chunk cache) */
ScopeHotEntry *sift_scope_hot_acquire(const RelFileLocator *locator, int ord, uint64 meta_gen, uint16 nchunks, uint32 hot_hdr_crc) { return NULL; }
void sift_scope_hot_set_relhash(ScopeHotEntry *e, uint32 relhash) {}
void sift_scope_hot_unpin(void *entry) {}
const char *sift_scope_hot_get_hdr(ScopeHotEntry *e, uint32 *len) { return NULL; }
void sift_scope_hot_put_hdr(ScopeHotEntry *e, const char *bytes, uint32 len) {}
const char *sift_scope_hot_get_chunk(ScopeHotEntry *e, uint16 c, uint32 *len) { return NULL; }
void sift_scope_hot_put_chunk(ScopeHotEntry *e, uint16 c, const char *bytes, uint32 len) {}

static ScopeHotEntry *
alloc_stream_slot(MemoryContext cx)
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
	victim->cx = cx;
	victim->used = sift_cache_tick();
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
	MemoryContext cx;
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
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope exact mask");
	e = alloc_stream_slot(cx);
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

static inline void *
pack_copy(char **p, const void *src, Size bytes)
{
	void	   *dst = *p;

	memcpy(dst, src, bytes);
	*p += bytes;
	return dst;
}

#define ALLOC_CACHE_SLOT(SlotT, arr, cap, eq_fn, drop_fn, key, cx_name, out) \
	do { \
		SlotT *_v = NULL; \
		ensure_registered(); \
		for (int _i = 0; _i < (cap); _i++) \
			if ((arr)[_i].in_use && eq_fn(&(arr)[_i].key, (key))) { drop_fn(&(arr)[_i]); _v = &(arr)[_i]; break; } \
		for (int _i = 0; _v == NULL && _i < (cap); _i++) \
			if (!(arr)[_i].in_use) _v = &(arr)[_i]; \
		if (_v == NULL) { \
			for (int _i = 0; _i < (cap); _i++) \
				if (_v == NULL || (arr)[_i].used < _v->used) _v = &(arr)[_i]; \
			drop_fn(_v); \
		} \
		_v->cx = sift_cache_create_context_in(CurrentMemoryContext, (cx_name)); \
		_v->used = sift_cache_tick(); \
		(out) = _v; \
	} while (0)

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
sift_scope_dv_delta_get(const SiftDvDeltaKey *key, Snapshot snap, FullTransactionId snap_xmin)
{
#ifndef PGSHIM_H
	const SiftDvDeltaEntry *shm = sift_scope_dv_shm_get(key, snap_xmin);

	if (shm != NULL)
		return shm;
#endif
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
	const Size	dbytes = dv_data_bytes(val);
	const Size	sz = MAXALIGN(sizeof(*val)) + dbytes;
	const uint32 n = val->nrows;
	DvSlot	   *e;
	MemoryContext old;

#ifndef PGSHIM_H
	if (settled && sift_scope_dv_shm_put(key, settled_after, val, dbytes))
		return;
#endif
	if (!sift_cache_room(sz))
		return;
	ALLOC_CACHE_SLOT(DvSlot, dv_slots, HOT_DV_SLOTS, dv_key_base_eq, dv_drop, key, "sift cache scope dv delta", e);
	e->in_use = true;
	e->key = *key;
	e->settled = settled;
	e->settled_after = settled_after;
	e->snap = copy_snap_in(e->cx, snap);
	old = MemoryContextSwitchTo(e->cx);
	{
		char	   *buf = palloc(sz);
		char	   *p = buf + MAXALIGN(sizeof(*e->val));

		e->val = (SiftDvDeltaEntry *) buf;
		memset(e->val, 0, sizeof(*e->val));
		e->val->nrows = n;
		e->val->nmeas = val->nmeas;
		e->val->ndims = val->ndims;
		e->val->has_time = val->has_time;
		if (n > 0)
		{
			const Size	n8 = (Size) n * sizeof(int64);

			e->val->member = pack_copy(&p, val->member, n8);
			if (val->has_time && val->time != NULL)
				e->val->time = pack_copy(&p, val->time, n8);
			for (uint16 d = 0; d < val->ndims; d++)
				if (val->dim[d] != NULL)
					e->val->dim[d] = pack_copy(&p, val->dim[d], n8);
			for (uint16 m = 0; m < val->nmeas; m++)
				if (val->meas[m] != NULL)
					e->val->meas[m] = pack_copy(&p, val->meas[m], n8);
			if (val->has_time && val->time != NULL)
				e->val->time_null = pack_copy(&p, val->time_null, n);
			for (uint16 m = 0; m < val->nmeas; m++)
				if (val->meas[m] != NULL)
					e->val->meas_null[m] = pack_copy(&p, val->meas_null[m], n);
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
slab_data_bytes(const SiftSlabCacheEntry *v)
{
	Size		per_row = sizeof(int64) + sizeof(uint64) + sizeof(uint32) +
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
sift_scope_slab_cache_get(const SiftSlabCacheKey *key, Snapshot snap, FullTransactionId snap_xmin)
{
#ifndef PGSHIM_H
	const SiftSlabCacheEntry *shm = sift_scope_slab_shm_get(key, snap_xmin);

	if (shm != NULL)
		return shm;
#endif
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
	const Size	dbytes = slab_data_bytes(val);
	const Size	sz = MAXALIGN(sizeof(*val)) + dbytes;
	const uint32 n = val->nrows;
	SlabSlot   *e;
	MemoryContext old;

#ifndef PGSHIM_H
	if (settled && sift_scope_slab_shm_put(key, settled_after, val, dbytes))
		return;
#endif
	if (!sift_cache_room(sz))
		return;
	ALLOC_CACHE_SLOT(SlabSlot, slab_slots, HOT_SLAB_SLOTS, slab_key_eq, slab_drop, key, "sift cache scope slab delta", e);
	e->in_use = true;
	e->key = *key;
	e->settled = settled;
	e->settled_after = settled_after;
	e->snap = copy_snap_in(e->cx, snap);
	old = MemoryContextSwitchTo(e->cx);
	{
		/* check-memory: allow bounded by SIFT_SLAB_CACHE_MAX_ROWS and sift_cache_room */
		char	   *buf = palloc(sz);
		char	   *p = buf + MAXALIGN(sizeof(*e->val));

		e->val = (SiftSlabCacheEntry *) buf;
		memset(e->val, 0, sizeof(*e->val));
		e->val->nrows = n; e->val->nmeas = val->nmeas; e->val->ndims = val->ndims;
		e->val->nrings = val->nrings; e->val->has_time = val->has_time; e->val->is_href = val->is_href;
		e->val->path_exact_mask = val->path_exact_mask; e->val->time_min = val->time_min; e->val->time_max = val->time_max;
		if (n > 0)
		{
			const Size	n8 = (Size) n * sizeof(int64);

			e->val->member = pack_copy(&p, val->member, n8);
			e->val->tid = pack_copy(&p, val->tid, n8);
			if (val->has_time && val->time != NULL)
				e->val->time = pack_copy(&p, val->time, n8);
			for (uint8 q = 1; q < val->nrings; q++)
				if (val->ring[q - 1] != NULL)
					e->val->ring[q - 1] = pack_copy(&p, val->ring[q - 1], n8);
			for (uint16 d = 0; d < val->ndims; d++)
				if (val->dim[d] != NULL)
					e->val->dim[d] = pack_copy(&p, val->dim[d], n8);
			for (uint16 m = 0; m < val->nmeas; m++)
				if (val->meas[m] != NULL)
					e->val->meas[m] = pack_copy(&p, val->meas[m], n8);
			e->val->raw_row = pack_copy(&p, val->raw_row, (Size) n * sizeof(uint32));
			if (val->has_time && val->time != NULL)
				e->val->time_null = pack_copy(&p, val->time_null, n);
			for (uint8 q = 1; q < val->nrings; q++)
				if (val->ring[q - 1] != NULL)
					e->val->ring_null[q - 1] = pack_copy(&p, val->ring_null[q - 1], n);
			for (uint16 m = 0; m < val->nmeas; m++)
				if (val->meas[m] != NULL)
					e->val->meas_null[m] = pack_copy(&p, val->meas_null[m], n);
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
		a->distinct == b->distinct &&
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
#ifndef PGSHIM_H
	sift_shm_block_cache_invalidate_rel(locator);
#endif
}
