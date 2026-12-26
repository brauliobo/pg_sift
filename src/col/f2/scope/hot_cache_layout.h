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

#endif
