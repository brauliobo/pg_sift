/*
 * col/f2/cube/object_excl.c - the exclusion section readers of a scope summary object: per-key, month, year, day-range and ring exclusion lookups.
 */
#include "core/host.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/object_stored.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/wire.h"

static inline SiftScopeNeedMask
legacy_need(bool distinct, bool dim_bins)
{
	return (SiftScopeNeedMask){
		.meas_mask = SIFT_MM_ALL,
		.dim_mask = UINT32_MAX,
		.map_mask = SIFT_MM_ALL,
		.rollup_mask = UINT16_MAX,
		.dset_mask = distinct ? UINT8_MAX : 0,
		.distinct = distinct,
		.dim_bins = dim_bins
	};
}

static bool
excl_find_key(const SiftScopeMeta *m, uint32 key_ord, SiftScopeExclFooter *ft, SiftScopeExclKey *ek)
{
	uint32		lo = 0,
				hi;
	if (m->excl.len < sizeof(*ft))
		return false;
	sift_scope_bytes_read(&m->excl, m->excl.len - sizeof(*ft), sizeof(*ft), ft);
	if (ft->nkeys == 0 || ft->keys_off > m->excl.len || ft->years_off > m->excl.len ||
		ft->months_off > m->excl.len || ft->dayblocks_off > m->excl.len)
		return false;
	hi = ft->nkeys;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		sift_scope_bytes_read(&m->excl, ft->keys_off + (uint64) mid * sizeof(*ek), sizeof(*ek), ek);
		if (ek->key_ord == key_ord)
			return true;
		if (ek->key_ord < key_ord)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

static bool
excl_find_cell(const SiftScopeMeta *m, uint64 base, uint32 n, Size size, Size key_at, int32 key, void *cell)
{
	uint32		lo = 0,
				hi = n;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		int32		k;
		sift_scope_bytes_read(&m->excl, base + (uint64) mid * size, size, cell);
		memcpy(&k, (char *) cell + key_at, sizeof(k));
		if (k == key)
			return true;
		if (k < key)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

bool
sift_scope_excl_cube_mask_stored(const SiftScopeMeta *m, uint32 key_ord, int32 month, SiftScopeNeedMask need, SiftScopeCubeAcc *out)
{
	SiftScopeExclFooter ft;
	SiftScopeExclKey ek;
	SiftScopeExclMonthCell mc;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_excl_cube(m, key_ord, month, need.distinct, out);
	if (!excl_find_key(m, key_ord, &ft, &ek))
		return false;
	if (month == SIFT_SCOPE_NO_MONTH)
		return sift_scube_read_ext(m, &m->excl, ek.all_off, ek.all_len, need, out);
	return excl_find_cell(m, ft.months_off + (uint64) ek.month_dir_off * sizeof(mc), ek.nmonths, sizeof(mc),
						  offsetof(SiftScopeExclMonthCell, month_id), month, &mc) &&
		sift_scube_read_ext(m, &m->excl, mc.cube_off, mc.cube_len, need, out);
}

bool sift_scope_excl_cube(const SiftScopeMeta *m, uint32 key_ord, int32 month, bool distinct, SiftScopeCubeAcc *out) { return sift_scope_excl_cube_mask(m, key_ord, month, legacy_need(distinct, true), out); }
bool
sift_scope_excl_year_cube_mask_stored(const SiftScopeMeta *m, uint32 key_ord, int32 year, SiftScopeNeedMask need, SiftScopeCubeAcc *out)
{
	SiftScopeExclFooter ft;
	SiftScopeExclKey ek;
	SiftScopeYearCell yc;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_excl_year_cube(m, key_ord, year, need.distinct, out);
	return excl_find_key(m, key_ord, &ft, &ek) &&
		excl_find_cell(m, ft.years_off + (uint64) ek.year_dir_off * sizeof(yc), ek.nyears, sizeof(yc),
					   offsetof(SiftScopeYearCell, year), year, &yc) &&
		sift_scube_read_ext(m, &m->excl, yc.cube_off, yc.cube_len, need, out);
}
bool sift_scope_excl_year_cube(const SiftScopeMeta *m, uint32 key_ord, int32 year, bool distinct, SiftScopeCubeAcc *out) { return sift_scope_excl_year_cube_mask(m, key_ord, year, legacy_need(distinct, true), out); }

bool
sift_scope_excl_dayrange_cube_stored(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out)
{
	SiftScopeExclFooter ft;
	bool		any = false;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_excl_dayrange_cube(m, key_ord, lo_day, hi_day, out);
	if (lo_day > hi_day || m->excl.len < sizeof(ft)) return false;
	sift_scope_bytes_read(&m->excl, m->excl.len - sizeof(ft), sizeof(ft), &ft);
	if (ft.ndayblocks == 0 || !sift_scope_bytes_fit(&m->excl, ft.dayblocks_off, (uint64) ft.ndayblocks * sizeof(SiftScopeDayBlockEntry))) return false;
	return sift_scope_dayblocks_range_read(&m->excl, ft.dayblocks_off, ft.ndayblocks, key_ord, lo_day, hi_day, out, &any, false) && any;
}

bool
sift_scope_excl_days_cubes_stored(const SiftScopeMeta *m, uint32 key_ord, int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has)
{
	SiftScopeExclFooter ft;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_excl_days_cubes(m, key_ord, lo_day, hi_day, day, has);
	if (lo_day > hi_day || m->excl.len == 0)
		return true;
	if (m->excl.len < sizeof(ft))
		return false;
	sift_scope_bytes_read(&m->excl, m->excl.len - sizeof(ft), sizeof(ft), &ft);
	if (ft.ndayblocks == 0)
		return true;
	return sift_scope_bytes_fit(&m->excl, ft.dayblocks_off, (uint64) ft.ndayblocks * sizeof(SiftScopeDayBlockEntry)) &&
		sift_scope_dayblocks_range_read(&m->excl, ft.dayblocks_off, ft.ndayblocks, key_ord, lo_day, hi_day, day, has, true);
}

uint32
sift_scope_excl_months(const SiftScopeMeta *m, uint32 key_ord, int32 **months)
{
	SiftScopeExclFooter ft;
	SiftScopeExclKey ek;
	int32	   *out;
	*months = NULL;
	if (sift_v3_key_is_part_local(m, key_ord)) return sift_v3_excl_months(m, key_ord, months);
	if (!excl_find_key(m, key_ord, &ft, &ek) || ek.nmonths == 0)
		return 0;
	out = palloc(ek.nmonths * sizeof(int32));
	for (uint32 i = 0; i < ek.nmonths; i++)
	{
		SiftScopeExclMonthCell mc;
		sift_scope_bytes_read(&m->excl, ft.months_off + (uint64) (ek.month_dir_off + i) * sizeof(mc), sizeof(mc), &mc);
		out[i] = mc.month_id;
	}
	*months = out;
	return ek.nmonths;
}

uint64
sift_scope_ring_excl_mask_ord(const SiftScopeMeta *m, uint32 ord, uint32 ring)
{
	SiftScopeExclFooter ft;
	SiftScopeExclKey ek;
	if (!(m->hdr.flags & SIFT_SMETA_DUAL_EXCL) || m->excl.len == 0 || ring >= SIFT_SCOPE_TOPK_RINGS_CAP ||
		ord == UINT32_MAX || !excl_find_key(m, ord, &ft, &ek))
		return 0;
	return ek.ring_excl_mask[ring];
}

uint64
sift_scope_ring_excl_mask(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint32 ring)
{
	if (!(m->hdr.flags & SIFT_SMETA_DUAL_EXCL) || m->excl.len == 0 || ring >= SIFT_SCOPE_TOPK_RINGS_CAP)
		return 0;
	return sift_scope_ring_excl_mask_ord(m, sift_scope_root_ordinal(m, r), ring);
}
