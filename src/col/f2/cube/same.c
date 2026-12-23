/*
 * col/f2/cube/same.c - whether two scope cubes hold the same aggregates, but for the parts the caller names (SIFT_SAME_*): what a check of a
 * subtraction or of a rebuilt summary compares.
 */
#include "core/host.h"

#include "core/cmp.h"
#include "col/f2/cube/int.h"

static bool
group_same(const SiftScopeCubeAcc *a, const char *x, const char *y, uint32 nk, uint32 ignore)
{
	const SiftScopeGroupM *mx = sift_rec_m((char *) x, nk), *my = sift_rec_m((char *) y, nk);
	const SiftScopeGroupExt *ex = a->shape.minmax ? sift_rec_ext(&a->shape, (char *) x, nk) : NULL,
				   *ey = a->shape.minmax ? sift_rec_ext(&a->shape, (char *) y, nk) : NULL;
	const SiftScopeGroupBins *bx = (a->shape.dim_bins && sift_mm_any(a->shape.bin_meas)) ? sift_rec_bins(&a->shape, (char *) x, nk) : NULL,
				   *by = (a->shape.dim_bins && sift_mm_any(a->shape.bin_meas)) ? sift_rec_bins(&a->shape, (char *) y, nk) : NULL;

	if (memcmp(x, y, sizeof(int64) * nk) != 0 || *sift_rec_cnt((char *) x, nk) != *sift_rec_cnt((char *) y, nk))
		return false;
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		if (mx[m].nn != my[m].nn || (sift_mm_test(a->shape.float_meas, m) ? sift_f8_cmp(mx[m].sum_f, my[m].sum_f) != 0 : mx[m].sum != my[m].sum))
			return false;
		if (ex != NULL && !(ignore & SIFT_SAME_EXTREMES) && mx[m].nn > 0 &&
			(sift_scube_measure_cmp(a, m, ex[m].min, ey[m].min) != 0 || sift_scube_measure_cmp(a, m, ex[m].max, ey[m].max) != 0))
			return false;
		if (bx != NULL && sift_mm_test(a->shape.bin_meas, m))
		{
			const uint32 bi = sift_shape_bin_ord(&a->shape, (int) m);

			if (memcmp(bx[bi].bin_n, by[bi].bin_n, sizeof(bx[bi].bin_n)) != 0)
				return false;
		}
	}
	return true;
}

bool
sift_scube_same(const SiftScopeCubeAcc *a, const SiftScopeCubeAcc *b, uint32 ignore)
{
	SiftScopeShape s = a->shape;

	if (!sift_scope_shape_equal(&s, &b->shape) || a->row_count != b->row_count || (!(ignore & SIFT_SAME_TIME) && a->has_time != b->has_time))
		return false;
	sift_scube_sort(a);
	sift_scube_sort(b);
	if (!(ignore & SIFT_SAME_TIME) && a->has_time && (a->time_min != b->time_min || a->time_max != b->time_max))
		return false;
	for (uint32 m = 0; m < s.nmeas; m++)
	{
		const SiftScopeLeafAgg *x = &a->leaf[m],
				   *y = &b->leaf[m];
		bool		has = a->row_count > x->nnull;

		if (x->nnull != y->nnull || x->sum != y->sum || sift_f8_cmp(x->sum_f, y->sum_f) != 0)
			return false;
		if (has && !(ignore & SIFT_SAME_EXTREMES) && (sift_scube_measure_cmp(a, m, x->min, y->min) != 0 || sift_scube_measure_cmp(a, m, x->max, y->max) != 0))
			return false;
	}
	for (uint32 i = 0; i < s.ndims + s.nrollups; i++)
	{
		const SiftScopeDim *x = i < s.ndims ? &a->dim[i] : &a->rollup[i - s.ndims],
				   *y = i < s.ndims ? &b->dim[i] : &b->rollup[i - s.ndims];

		if (x->overflow != y->overflow || x->ngroups != y->ngroups)
			return false;
		for (uint32 g = 0; g < x->ngroups; g++)
			if (!group_same(a, sift_dim_rec(&s, x, g), sift_dim_rec(&s, y, g), x->nk, ignore))
				return false;
	}
	if (!(ignore & SIFT_SAME_DSETS))
		for (uint32 d = 0; d < s.ndsets; d++)
		{
			uint32		nx,
						ny;
			const int64 *ix = sift_scube_dset_ids(a, d, &nx),
					   *iy = sift_scube_dset_ids(b, d, &ny);
			bool		ox = a->dset[d] != NULL && a->dset[d]->overflow;
			bool		oy = b->dset[d] != NULL && b->dset[d]->overflow;

			if (ox != oy || (!ox && (nx != ny || (nx > 0 && memcmp(ix, iy, sizeof(int64) * nx) != 0))))
				return false;
		}
	return true;
}

bool sift_scube_equal(const SiftScopeCubeAcc *a, const SiftScopeCubeAcc *b) { return sift_scube_same(a, b, 0); }
