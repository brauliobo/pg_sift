#ifndef SIFT_F2_SCOPE_HOT_CACHE_LAYOUT_H
#define SIFT_F2_SCOPE_HOT_CACHE_LAYOUT_H

#include "col/f2/scope/hot_cache.h"
#include "port/pg_bitutils.h"

static inline bool
sift_scope_need_columns_cover(SiftScopeNeedMask have, SiftScopeNeedMask want)
{
	return sift_mm_eq(sift_mm_and(have.meas_mask, want.meas_mask), want.meas_mask) &&
		(have.dim_mask & want.dim_mask) == want.dim_mask &&
		sift_mm_eq(sift_mm_and(have.map_mask, want.map_mask), want.map_mask);
}

static inline bool
sift_scope_need_covers(SiftScopeNeedMask have, SiftScopeNeedMask want)
{
	return sift_scope_need_columns_cover(have, want) &&
		(have.rollup_mask & want.rollup_mask) == want.rollup_mask &&
		(sift_need_dset_mask(have) & sift_need_dset_mask(want)) == sift_need_dset_mask(want) &&
		(!want.dim_bins || have.dim_bins);
}

static inline bool
dv_key_base_eq(const SiftDvDeltaKey *a, const SiftDvDeltaKey *b)
{
	return RelFileLocatorEquals(a->locator, b->locator) &&
		a->part_gen == b->part_gen && a->dv_gen == b->dv_gen &&
		RelFileLocatorEquals(a->summary, b->summary) &&
		a->ord == b->ord && a->meta_gen == b->meta_gen && a->excl_key == b->excl_key;
}

static inline bool
dv_stamp_eq(const SiftDvDeltaKey *a, const SiftDvDeltaKey *b)
{
	return a->dv_lsn == b->dv_lsn && a->dv_count == b->dv_count && a->dv_pages == b->dv_pages;
}

static inline bool
slab_key_base_eq(const SiftSlabCacheKey *a, const SiftSlabCacheKey *b)
{
	return RelFileLocatorEquals(a->locator, b->locator) &&
		a->part_id == b->part_id && a->slab_blk == b->slab_blk &&
		a->slab_lsn == b->slab_lsn && a->slab_count == b->slab_count && a->slab_pages == b->slab_pages &&
		a->pend_del_blk == b->pend_del_blk && a->pd_lsn == b->pd_lsn &&
		a->pd_count == b->pd_count && a->pd_pages == b->pd_pages &&
		RelFileLocatorEquals(a->summary, b->summary) &&
		a->ord == b->ord && a->meta_gen == b->meta_gen && a->excl_leaf == b->excl_leaf;
}

static inline bool
sift_delta_settled_visible(FullTransactionId settled_after, FullTransactionId snap_xmin)
{
	return FullTransactionIdIsValid(snap_xmin) &&
		(!FullTransactionIdIsValid(settled_after) || FullTransactionIdPrecedes(settled_after, snap_xmin));
}

typedef struct SiftDeltaLayout
{
	uint32		nrows;
	uint32		nselected;
	uint16		nmeas;
	uint16		ndims;
	bool		has_time;
	bool		time_array;
	bool		granule_array;
	uint8		ring_mask;
	uint32		dim_mask;
	SiftMeasMask meas_mask;
} SiftDeltaLayout;

static inline SiftDeltaLayout
sift_delta_layout(const SiftDvDeltaEntry *v, const SiftSlabCacheEntry *slab)
{
	SiftDeltaLayout l = {.nrows = v->nrows, .nselected = v->nselected, .nmeas = v->nmeas, .ndims = v->ndims,
		.has_time = v->has_time, .time_array = v->has_time && v->time != NULL};

	for (uint16 d = 0; d < v->ndims; d++)
		if (v->dim[d] != NULL)
			l.dim_mask |= UINT32_C(1) << d;
	for (uint16 m = 0; m < v->nmeas; m++)
		if (v->meas[m] != NULL)
			sift_mm_set(&l.meas_mask, m);
	if (slab != NULL)
	{
		l.granule_array = slab->granule != NULL;
		for (int q = 0; q + 1 < slab->nrings; q++)
			if (slab->ring[q] != NULL)
				l.ring_mask |= 1U << q;
	}
	return l;
}

static inline Size
sift_delta_bytes(const SiftDeltaLayout *l, bool slab)
{
	Size per_row = sizeof(int64) * (1 + pg_popcount32(l->dim_mask)) +
		(sizeof(int64) + 1) * (l->time_array + pg_popcount32(l->ring_mask) + sift_mm_popcount(l->meas_mask));

	if (slab)
		per_row += sizeof(uint64) + sizeof(uint32) * (1 + l->granule_array);
	return (Size) l->nselected * sizeof(uint64) + (Size) l->nrows * per_row;
}

static inline void *
sift_delta_lane(char **p, Size size, bool pack, const void *src)
{
	char *dst = *p;

	*p += size;
	if (pack)
	{
		if (src != NULL)
			memcpy(dst, src, size);
		else
			memset(dst, 0, size);
	}
	return dst;
}

static inline void
sift_delta_payload(const SiftDeltaLayout *l, SiftDvDeltaEntry *e, SiftSlabCacheEntry *slab, char *p,
				   const SiftDvDeltaEntry *src, const SiftSlabCacheEntry *slab_src)
{
	const Size n = l->nrows;
	const Size n8 = n * sizeof(int64);

	e->nrows = l->nrows;
	e->nmeas = l->nmeas;
	e->ndims = l->ndims;
	e->has_time = l->has_time;
	e->nselected = l->nselected;
#define LANE(dst, from, field, bytes) ((dst)->field = sift_delta_lane(&p, bytes, src != NULL, (from) != NULL ? (from)->field : NULL))
	if (l->nselected > 0)
		LANE(e, src, selected, (Size) l->nselected * sizeof(uint64));
	if (n == 0)
		return;
	LANE(e, src, member, n8);
	if (slab != NULL)
		LANE(slab, slab_src, tid, n8);
	if (l->time_array)
		LANE(e, src, time, n8);
	if (slab != NULL)
		for (int q = 0; q + 1 < slab->nrings; q++)
			if (l->ring_mask & (1U << q))
				LANE(slab, slab_src, ring[q], n8);
	for (uint16 d = 0; d < l->ndims; d++)
		if (l->dim_mask & (UINT32_C(1) << d))
			LANE(e, src, dim[d], n8);
	for (uint16 m = 0; m < l->nmeas; m++)
		if (sift_mm_test(l->meas_mask, m))
			LANE(e, src, meas[m], n8);
	if (slab != NULL)
	{
		LANE(slab, slab_src, raw_row, n * sizeof(uint32));
		if (l->granule_array)
			LANE(slab, slab_src, granule, n * sizeof(uint32));
	}
	if (l->time_array)
		LANE(e, src, time_null, n);
	if (slab != NULL)
		for (int q = 0; q + 1 < slab->nrings; q++)
			if (l->ring_mask & (1U << q))
				LANE(slab, slab_src, ring_null[q], n);
	for (uint16 m = 0; m < l->nmeas; m++)
		if (sift_mm_test(l->meas_mask, m))
			LANE(e, src, meas_null[m], n);
#undef LANE
}

#endif
