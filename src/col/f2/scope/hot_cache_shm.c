/*
 * col/f2/scope/hot_cache_shm.c - shared DSA block_cache backing for settled
 * per-part DV mini-deltas and per-L0-slab mini-deltas so concurrent backends
 * share decoded deltas without evicting the 4 MB per-backend L1 cache.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/scope/hot_cache_layout.h"
#include "core/shm/block_cache.h"

#define SCOPE_DELTA_SHM_MAX_BYTES	((Size) 16 * 1024 * 1024)

typedef struct DvShmWrap
{
	SiftDvDeltaEntry entry;
	SiftShmBlockPin block;
	SiftCachePin pin;
} DvShmWrap;

typedef struct SlabShmWrap
{
	SiftSlabCacheEntry entry;
	SiftShmBlockPin block;
	SiftCachePin pin;
} SlabShmWrap;

static void
release_block(void *arg)
{
	sift_shm_block_cache_unpin((SiftShmBlockPin *) arg);
}

typedef struct DvShmHdr
{
	SiftDvDeltaKey key;
	FullTransactionId settled_after;
	SiftDeltaLayout layout;
} DvShmHdr;

typedef struct SlabShmHdr
{
	SiftSlabCacheKey key;
	FullTransactionId settled_after;
	SiftDeltaLayout layout;
	SiftSlabExact exact;
	uint8		nrings;
	bool		is_href;
	int64		time_min;
	int64		time_max;
} SlabShmHdr;

static inline void
dv_bc_key(const SiftDvDeltaKey *k, SiftShmBlockKey *out)
{
	uint64		need_h = ((uint64) k->need.meas_mask << 32) ^
		((uint64) k->need.dim_mask * UINT64CONST(0xbf58476d1ce4e5b9)) ^
		((uint64) k->need.map_mask * UINT64CONST(0x94d049bb133111eb));
	uint64		pg = k->part_gen ^ (k->dv_gen * UINT64CONST(0x9e3779b97f4a7c15)) ^
		k->dv_lsn ^ (k->meta_gen * UINT64CONST(0x517cc1b727220a95)) ^ need_h ^ k->summary.relNumber;
	uint32		bid = (uint32) k->ord ^ ((uint32) (k->excl_key + 1) << 16) ^
		(uint32) (need_h ^ (need_h >> 32));
	uint32		sid = (uint32) k->dv_count ^ (k->dv_pages << 20) ^
		(k->need.meas_mask ^ (k->need.dim_mask << 8) ^ (k->need.map_mask << 16));

	sift_shm_block_key_init_fork(out, &k->locator, pg, bid, sid,
								 SIFT_SHM_BLK_RAW, 1, SIFT_SHM_BLK_F_F21 | SIFT_SHM_BLK_F_DECODED);
}

const SiftDvDeltaEntry *
sift_scope_dv_shm_get(const SiftDvDeltaKey *key, FullTransactionId snap_xmin, SiftCachePin **out_pin, FullTransactionId *settled_after)
{
	SiftShmBlockKey bkey;
	SiftShmBlockPin pin;
	const DvShmHdr *h;
	DvShmWrap  *w;
	SiftDvDeltaEntry *e;

	if (!sift_shm_block_cache_enabled() || !FullTransactionIdIsValid(snap_xmin))
		return NULL;
	dv_bc_key(key, &bkey);
	if (!sift_shm_block_cache_pin_session(&bkey, &pin))
		return NULL;
	h = (const DvShmHdr *) pin.data;
	if (pin.bytes < MAXALIGN(sizeof(DvShmHdr)) ||
		!dv_key_base_eq(&h->key, key) || !dv_stamp_eq(&h->key, key) || !sift_scope_need_columns_cover(h->key.need, key->need) ||
		!sift_delta_settled_visible(h->settled_after, snap_xmin))
	{
		sift_shm_block_cache_unpin(&pin);
		return NULL;
	}
	w = palloc_extended(sizeof(*w), MCXT_ALLOC_ZERO | MCXT_ALLOC_NO_OOM);
	if (w == NULL)
	{
		sift_shm_block_cache_unpin(&pin);
		return NULL;
	}
	w->block = pin;
	sift_cache_pin_register(&w->pin, CurrentMemoryContext, release_block, &w->block);
	*out_pin = &w->pin;
	if (settled_after != NULL)
		*settled_after = h->settled_after;
	e = &w->entry;
	sift_delta_payload(&h->layout, e, NULL, unconstify(char *, (const char *) pin.data) + MAXALIGN(sizeof(*h)), NULL, NULL);
	return e;
}

bool
sift_scope_dv_shm_put(const SiftDvDeltaKey *key, FullTransactionId settled_after,
					  const SiftDvDeltaEntry *v, Size dbytes)
{
	const SiftDeltaLayout layout = sift_delta_layout(v, NULL);
	SiftDvDeltaEntry target = {0};
	Size		total;
	char	   *buf;
	DvShmHdr *h;
	SiftShmBlockKey bkey;
	bool		ok;

	if (!sift_shm_block_cache_enabled() || dbytes > SCOPE_DELTA_SHM_MAX_BYTES)
		return false;
	total = MAXALIGN(sizeof(DvShmHdr)) + dbytes;
	/* check-memory: allow bounded by SCOPE_DELTA_SHM_MAX_BYTES */
	buf = palloc(total);
	h = (DvShmHdr *) buf;
	memset(h, 0, sizeof(*h));
	h->key = *key;
	h->settled_after = settled_after;
	h->layout = layout;
	sift_delta_payload(&layout, &target, NULL, buf + MAXALIGN(sizeof(*h)), v, NULL);
	dv_bc_key(key, &bkey);
	ok = sift_shm_block_cache_put(&bkey, buf, (uint32) total, 0, 0, NULL);
	pfree(buf);
	return ok;
}

static inline void
slab_bc_key(const SiftSlabCacheKey *k, SiftShmBlockKey *out)
{
	uint64		pg = k->part_id ^ (k->slab_lsn * UINT64CONST(0x9e3779b97f4a7c15)) ^ k->pd_lsn ^
		(k->meta_gen * UINT64CONST(0x517cc1b727220a95)) ^ k->summary.relNumber;
	uint32		sid = k->pend_del_blk ^ ((uint32) k->ord << 24) ^ ((uint32) (k->excl_leaf + 1) << 16);

	sift_shm_block_key_init_fork(out, &k->locator, pg, k->slab_blk, sid,
								 SIFT_SHM_BLK_RAW, 2, SIFT_SHM_BLK_F_F21 | SIFT_SHM_BLK_F_DECODED);
}

const SiftSlabCacheEntry *
sift_scope_slab_shm_get(const SiftSlabCacheKey *key, FullTransactionId snap_xmin, SiftCachePin **out_pin)
{
	SiftShmBlockKey bkey;
	SiftShmBlockPin pin;
	const SlabShmHdr *h;
	SlabShmWrap *w;
	SiftSlabCacheEntry *e;

	if (!sift_shm_block_cache_enabled() || !FullTransactionIdIsValid(snap_xmin))
		return NULL;
	slab_bc_key(key, &bkey);
	if (!sift_shm_block_cache_pin_session(&bkey, &pin))
		return NULL;
	h = (const SlabShmHdr *) pin.data;
	if (pin.bytes < MAXALIGN(sizeof(SlabShmHdr)) ||
		!slab_key_base_eq(&h->key, key) || !sift_delta_settled_visible(h->settled_after, snap_xmin))
	{
		sift_shm_block_cache_unpin(&pin);
		return NULL;
	}
	w = palloc_extended(sizeof(*w), MCXT_ALLOC_ZERO | MCXT_ALLOC_NO_OOM);
	if (w == NULL)
	{
		sift_shm_block_cache_unpin(&pin);
		return NULL;
	}
	w->block = pin;
	sift_cache_pin_register(&w->pin, CurrentMemoryContext, release_block, &w->block);
	*out_pin = &w->pin;
	e = &w->entry;
	e->nrings = h->nrings;
	e->is_href = h->is_href;
	e->exact = h->exact;
	e->time_min = h->time_min;
	e->time_max = h->time_max;
	sift_delta_payload(&h->layout, &e->columns, e, unconstify(char *, (const char *) pin.data) + MAXALIGN(sizeof(*h)), NULL, NULL);
	return e;
}

bool
sift_scope_slab_shm_put(const SiftSlabCacheKey *key, FullTransactionId settled_after,
						const SiftSlabCacheEntry *v, Size dbytes)
{
	const SiftDeltaLayout layout = sift_delta_layout(&v->columns, v);
	SiftSlabCacheEntry target = {.nrings = v->nrings};
	Size		total;
	char	   *buf;
	SlabShmHdr *h;
	SiftShmBlockKey bkey;
	bool		ok;

	if (!sift_shm_block_cache_enabled() || dbytes > SCOPE_DELTA_SHM_MAX_BYTES)
		return false;
	total = MAXALIGN(sizeof(SlabShmHdr)) + dbytes;
	/* check-memory: allow bounded by SCOPE_DELTA_SHM_MAX_BYTES */
	buf = palloc(total);
	h = (SlabShmHdr *) buf;
	memset(h, 0, sizeof(*h));
	h->key = *key;
	h->settled_after = settled_after;
	h->layout = layout;
	h->exact = v->exact;
	h->nrings = v->nrings;
	h->is_href = v->is_href;
	h->time_min = v->time_min;
	h->time_max = v->time_max;
	/* Only L0 slab entries (part_gen 0) are shared, and they carry no granule lane. */
	Assert(!layout.granule_array);
	sift_delta_payload(&layout, &target.columns, &target, buf + MAXALIGN(sizeof(*h)), &v->columns, v);
	slab_bc_key(key, &bkey);
	ok = sift_shm_block_cache_put(&bkey, buf, (uint32) total, 0, 0, NULL);
	pfree(buf);
	return ok;
}
