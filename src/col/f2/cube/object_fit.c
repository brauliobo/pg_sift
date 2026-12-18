/*
 * col/f2/cube/object_fit.c - the cubes of a scope summary object at the current width of its map measures.
 */
#include "core/host.h"

#include "col/f2/cube/object_stored.h"

/* The cubes a reader gets have every measure of the summary: a node written before a measure was added gains it, all its rows NULL */
bool
sift_scope_key_cube_mask(const SiftScopeMeta *m, const SiftScopeL2Root *r, int32 month, SiftScopeNeedMask need, SiftScopeCubeAcc *out)
{
	return sift_scope_meta_fitted(m, sift_scope_key_cube_mask_stored(m, r, month, need, out), out);
}

bool
sift_scope_node_cube_needs(const SiftScopeMeta *m, const SiftScopeL1Node *n, int32 month, bool distinct, bool dim_bins, SiftScopeCubeAcc *out)
{
	return sift_scope_meta_fitted(m, sift_scope_node_cube_needs_stored(m, n, month, distinct, dim_bins, out), out);
}

bool
sift_scope_slice_cube_needs(const SiftScopeMeta *m, uint32 slice_id, bool distinct, bool dim_bins, SiftScopeCubeAcc *out)
{
	return sift_scope_meta_fitted(m, sift_scope_slice_cube_needs_stored(m, slice_id, distinct, dim_bins, out), out);
}

bool
sift_scope_key_year_cube_mask(const SiftScopeMeta *m, uint32 key_ord, int32 year, SiftScopeNeedMask need, SiftScopeCubeAcc *out)
{
	return sift_scope_meta_fitted(m, sift_scope_key_year_cube_mask_stored(m, key_ord, year, need, out), out);
}

bool
sift_scope_key_dayrange_cube(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out)
{
	return sift_scope_meta_fitted(m, sift_scope_key_dayrange_cube_stored(m, key_ord, lo_day, hi_day, out), out);
}

bool
sift_scope_excl_cube_mask(const SiftScopeMeta *m, uint32 key_ord, int32 month, SiftScopeNeedMask need, SiftScopeCubeAcc *out)
{
	return sift_scope_meta_fitted(m, sift_scope_excl_cube_mask_stored(m, key_ord, month, need, out), out);
}

bool
sift_scope_excl_year_cube_mask(const SiftScopeMeta *m, uint32 key_ord, int32 year, SiftScopeNeedMask need, SiftScopeCubeAcc *out)
{
	return sift_scope_meta_fitted(m, sift_scope_excl_year_cube_mask_stored(m, key_ord, year, need, out), out);
}

bool
sift_scope_excl_dayrange_cube(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out)
{
	return sift_scope_meta_fitted(m, sift_scope_excl_dayrange_cube_stored(m, key_ord, lo_day, hi_day, out), out);
}

bool
sift_scope_key_days_cubes(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has)
{
	if (!sift_scope_key_days_cubes_stored(m, key_ord, lo_day, hi_day, day, has))
		return false;
	for (int32 d = 0; d <= hi_day - lo_day; d++)
		if (has[d])
			sift_scope_meta_fit(m, &day[d]);
	return true;
}

bool
sift_scope_excl_days_cubes(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has)
{
	if (!sift_scope_excl_days_cubes_stored(m, key_ord, lo_day, hi_day, day, has))
		return false;
	for (int32 d = 0; d <= hi_day - lo_day; d++)
		if (has[d])
			sift_scope_meta_fit(m, &day[d]);
	return true;
}
