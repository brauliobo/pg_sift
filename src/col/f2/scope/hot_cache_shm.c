/*
 * col/f2/scope/hot_cache_shm.c - shared DSA block_cache backing for settled
 * per-part DV mini-deltas and per-L0-slab mini-deltas so concurrent backends
 * share decoded deltas without evicting the 4 MB per-backend L1 cache.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/scope/hot_cache.h"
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
	uint32		nrows;
	uint16		nmeas;
	uint16		ndims;
	bool		has_time;
	bool		has_time_arr;
	uint64		dim_mask;
	uint64		meas_mask;
} DvShmHdr;

typedef struct SlabShmHdr
{
	SiftSlabCacheKey key;
	FullTransactionId settled_after;
	uint32		nrows;
	SiftSlabExact exact;
	uint16		nmeas;
	uint16		ndims;
	uint8		nrings;
	bool		has_time;
	bool		has_time_arr;
	bool		is_href;
	int64		time_min;
	int64		time_max;
	uint64		ring_mask;
	uint64		dim_mask;
	uint64		meas_mask;
} SlabShmHdr;

static inline void
pack_bytes(char **p, const void *src, Size bytes)
{
	if (src != NULL)
		memcpy(*p, src, bytes);
	else
		memset(*p, 0, bytes);
	*p += bytes;
}

static inline void *
unpack_bytes(const char **p, Size bytes)
{
	void	   *dst = unconstify(char *, *p);

	*p += bytes;
	return dst;
}

static inline bool
settled_visible(FullTransactionId settled_after, FullTransactionId snap_xmin)
{
	return FullTransactionIdIsValid(snap_xmin) &&
		(!FullTransactionIdIsValid(settled_after) || FullTransactionIdPrecedes(settled_after, snap_xmin));
}

static inline bool
dv_key_eq(const SiftDvDeltaKey *a, const SiftDvDeltaKey *b)
{
	return RelFileLocatorEquals(a->locator, b->locator) &&
		a->part_gen == b->part_gen && a->dv_gen == b->dv_gen &&
		a->dv_lsn == b->dv_lsn && a->dv_count == b->dv_count && a->dv_pages == b->dv_pages &&
		RelFileLocatorEquals(a->summary, b->summary) &&
		a->ord == b->ord && a->meta_gen == b->meta_gen && a->excl_key == b->excl_key;
}

static inline bool
dv_need_covers(SiftScopeNeedMask have, SiftScopeNeedMask want)
{
	return (have.meas_mask & want.meas_mask) == want.meas_mask &&
		(have.dim_mask & want.dim_mask) == want.dim_mask &&
		(have.map_mask & want.map_mask) == want.map_mask;
}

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
sift_scope_dv_shm_get(const SiftDvDeltaKey *key, FullTransactionId snap_xmin, SiftCachePin **out_pin)
{
	SiftShmBlockKey bkey;
	SiftShmBlockPin pin;
	const DvShmHdr *h;
	DvShmWrap  *w;
	SiftDvDeltaEntry *e;
	const char *p;
	uint32		n;
	Size		n8;

	if (!sift_shm_block_cache_enabled() || !FullTransactionIdIsValid(snap_xmin))
		return NULL;
	dv_bc_key(key, &bkey);
	if (!sift_shm_block_cache_pin_session(&bkey, &pin))
		return NULL;
	h = (const DvShmHdr *) pin.data;
	if (pin.bytes < MAXALIGN(sizeof(DvShmHdr)) ||
		!dv_key_eq(&h->key, key) || !dv_need_covers(h->key.need, key->need) ||
		!settled_visible(h->settled_after, snap_xmin))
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
	n = h->nrows;
	n8 = (Size) n * sizeof(int64);
	e->nrows = n;
	e->nmeas = h->nmeas;
	e->ndims = h->ndims;
	e->has_time = h->has_time;
	if (n == 0)
		return e;
	p = (const char *) pin.data + MAXALIGN(sizeof(DvShmHdr));
	e->member = unpack_bytes(&p, n8);
	if (h->has_time_arr)
		e->time = unpack_bytes(&p, n8);
	for (uint16 d = 0; d < h->ndims; d++)
		if (h->dim_mask & (UINT64_C(1) << d))
			e->dim[d] = unpack_bytes(&p, n8);
	for (uint16 m = 0; m < h->nmeas; m++)
		if (h->meas_mask & (UINT64_C(1) << m))
			e->meas[m] = unpack_bytes(&p, n8);
	if (h->has_time_arr)
		e->time_null = unpack_bytes(&p, n);
	for (uint16 m = 0; m < h->nmeas; m++)
		if (h->meas_mask & (UINT64_C(1) << m))
			e->meas_null[m] = unpack_bytes(&p, n);
	return e;
}

bool
sift_scope_dv_shm_put(const SiftDvDeltaKey *key, FullTransactionId settled_after,
					  const SiftDvDeltaEntry *v, Size dbytes)
{
	const uint32 n = v->nrows;
	const Size	n8 = (Size) n * sizeof(int64);
	Size		total;
	char	   *buf,
			   *p;
	DvShmHdr   *h;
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
	h->nrows = n;
	h->nmeas = v->nmeas;
	h->ndims = v->ndims;
	h->has_time = v->has_time;
	h->has_time_arr = v->has_time && v->time != NULL;
	p = buf + MAXALIGN(sizeof(DvShmHdr));
	if (n > 0)
	{
		pack_bytes(&p, v->member, n8);
		if (h->has_time_arr)
			pack_bytes(&p, v->time, n8);
		for (uint16 d = 0; d < v->ndims; d++)
			if (v->dim[d] != NULL)
			{
				h->dim_mask |= UINT64_C(1) << d;
				pack_bytes(&p, v->dim[d], n8);
			}
		for (uint16 m = 0; m < v->nmeas; m++)
			if (v->meas[m] != NULL)
			{
				h->meas_mask |= UINT64_C(1) << m;
				pack_bytes(&p, v->meas[m], n8);
			}
		if (h->has_time_arr)
			pack_bytes(&p, v->time_null, n);
		for (uint16 m = 0; m < v->nmeas; m++)
			if (v->meas[m] != NULL)
				pack_bytes(&p, v->meas_null[m], n);
	}
	dv_bc_key(key, &bkey);
	ok = sift_shm_block_cache_put(&bkey, buf, (uint32) total, 0, 0, NULL);
	pfree(buf);
	return ok;
}

static inline bool
slab_key_match(const SiftSlabCacheKey *a, const SiftSlabCacheKey *b)
{
	return RelFileLocatorEquals(a->locator, b->locator) &&
		a->part_id == b->part_id && a->slab_blk == b->slab_blk &&
		a->slab_lsn == b->slab_lsn && a->slab_count == b->slab_count && a->slab_pages == b->slab_pages &&
		a->pend_del_blk == b->pend_del_blk && a->pd_lsn == b->pd_lsn &&
		a->pd_count == b->pd_count && a->pd_pages == b->pd_pages &&
		RelFileLocatorEquals(a->summary, b->summary) &&
		a->ord == b->ord && a->meta_gen == b->meta_gen && a->excl_leaf == b->excl_leaf;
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
	const char *p;
	uint32		n;
	Size		n8;

	if (!sift_shm_block_cache_enabled() || !FullTransactionIdIsValid(snap_xmin))
		return NULL;
	slab_bc_key(key, &bkey);
	if (!sift_shm_block_cache_pin_session(&bkey, &pin))
		return NULL;
	h = (const SlabShmHdr *) pin.data;
	if (pin.bytes < MAXALIGN(sizeof(SlabShmHdr)) ||
		!slab_key_match(&h->key, key) || !settled_visible(h->settled_after, snap_xmin))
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
	n = h->nrows;
	n8 = (Size) n * sizeof(int64);
	e->nrows = n;
	e->nmeas = h->nmeas;
	e->ndims = h->ndims;
	e->nrings = h->nrings;
	e->has_time = h->has_time;
	e->is_href = h->is_href;
	e->exact = h->exact;
	e->time_min = h->time_min;
	e->time_max = h->time_max;
	if (n == 0)
		return e;
	p = (const char *) pin.data + MAXALIGN(sizeof(SlabShmHdr));
	e->member = unpack_bytes(&p, n8);
	e->tid = unpack_bytes(&p, n8);
	if (h->has_time_arr)
		e->time = unpack_bytes(&p, n8);
	for (uint8 q = 1; q < h->nrings; q++)
		if (h->ring_mask & (UINT64_C(1) << (q - 1)))
			e->ring[q - 1] = unpack_bytes(&p, n8);
	for (uint16 d = 0; d < h->ndims; d++)
		if (h->dim_mask & (UINT64_C(1) << d))
			e->dim[d] = unpack_bytes(&p, n8);
	for (uint16 m = 0; m < h->nmeas; m++)
		if (h->meas_mask & (UINT64_C(1) << m))
			e->meas[m] = unpack_bytes(&p, n8);
	e->raw_row = unpack_bytes(&p, (Size) n * sizeof(uint32));
	if (h->has_time_arr)
		e->time_null = unpack_bytes(&p, n);
	for (uint8 q = 1; q < h->nrings; q++)
		if (h->ring_mask & (UINT64_C(1) << (q - 1)))
			e->ring_null[q - 1] = unpack_bytes(&p, n);
	for (uint16 m = 0; m < h->nmeas; m++)
		if (h->meas_mask & (UINT64_C(1) << m))
			e->meas_null[m] = unpack_bytes(&p, n);
	return e;
}

bool
sift_scope_slab_shm_put(const SiftSlabCacheKey *key, FullTransactionId settled_after,
						const SiftSlabCacheEntry *v, Size dbytes)
{
	const uint32 n = v->nrows;
	const Size	n8 = (Size) n * sizeof(int64);
	Size		total;
	char	   *buf,
			   *p;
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
	h->nrows = n;
	h->exact = v->exact;
	h->nmeas = v->nmeas;
	h->ndims = v->ndims;
	h->nrings = v->nrings;
	h->has_time = v->has_time;
	h->has_time_arr = v->has_time && v->time != NULL;
	h->is_href = v->is_href;
	h->time_min = v->time_min;
	h->time_max = v->time_max;
	p = buf + MAXALIGN(sizeof(SlabShmHdr));
	if (n > 0)
	{
		pack_bytes(&p, v->member, n8);
		pack_bytes(&p, v->tid, n8);
		if (h->has_time_arr)
			pack_bytes(&p, v->time, n8);
		for (uint8 q = 1; q < v->nrings; q++)
			if (v->ring[q - 1] != NULL)
			{
				h->ring_mask |= UINT64_C(1) << (q - 1);
				pack_bytes(&p, v->ring[q - 1], n8);
			}
		for (uint16 d = 0; d < v->ndims; d++)
			if (v->dim[d] != NULL)
			{
				h->dim_mask |= UINT64_C(1) << d;
				pack_bytes(&p, v->dim[d], n8);
			}
		for (uint16 m = 0; m < v->nmeas; m++)
			if (v->meas[m] != NULL)
			{
				h->meas_mask |= UINT64_C(1) << m;
				pack_bytes(&p, v->meas[m], n8);
			}
		pack_bytes(&p, v->raw_row, (Size) n * sizeof(uint32));
		if (h->has_time_arr)
			pack_bytes(&p, v->time_null, n);
		for (uint8 q = 1; q < v->nrings; q++)
			if (v->ring[q - 1] != NULL)
				pack_bytes(&p, v->ring_null[q - 1], n);
		for (uint16 m = 0; m < v->nmeas; m++)
			if (v->meas[m] != NULL)
				pack_bytes(&p, v->meas_null[m], n);
	}
	slab_bc_key(key, &bkey);
	ok = sift_shm_block_cache_put(&bkey, buf, (uint32) total, 0, 0, NULL);
	pfree(buf);
	return ok;
}
