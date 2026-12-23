/*
 * col/f2/cube/dayblock_widen.c - day tables of a summary whose map measures grew: days added before the growth read the new
 * measures as all NULL. Portable (core/host.h only).
 */
/* check-memory: allow-allocs a widened day table replaces its measure array, bounded like the table it widens */
#include "core/host.h"

#include "col/f2/cube/dayblock_int.h"

/* The leaves from FROM on of a day of ROWS rows that had no such measures: all NULL */
void
sift_sday_null_leaves(const SiftScopeShape *s, SiftScopeLeafAgg *leaf, uint32 from, uint64 rows)
{
	for (uint32 m = from; m < s->nmeas; m++)
		leaf[m] = (SiftScopeLeafAgg) {.zflags = sift_scube_leaf_flags(s, m), .nnull = rows};
}

/* The table gains the measures its days were added without: all their rows NULL */
void
sift_sday_widen(SiftScopeDayTable *t, const SiftScopeShape *to)
{
	const uint32 from = t->shape.nmeas;
	const SiftMeasMask kept = sift_mm_low_bits(from);
	const SiftMeasMask grown = sift_mm_andnot(sift_mm_low_bits(to->nmeas), kept);
	SiftScopeLeafAgg *meas = palloc((Size) t->cap * to->nmeas * sizeof(SiftScopeLeafAgg));

	t->shape.nmeas = to->nmeas;
	t->shape.float_meas = sift_mm_or(sift_mm_and(t->shape.float_meas, kept), sift_mm_and(to->float_meas, grown));
	t->shape.bin_meas = sift_mm_or(sift_mm_and(t->shape.bin_meas, kept), sift_mm_and(to->bin_meas, grown));
	for (uint32 i = 0; i < t->n; i++)
	{
		SiftScopeLeafAgg *leaf = meas + (Size) t->e[i].slot * to->nmeas;

		if (from > 0)
			memcpy(leaf, t->meas + (Size) t->e[i].slot * from, (Size) from * sizeof(*leaf));
		sift_sday_null_leaves(&t->shape, leaf, from, t->e[i].row_count);
	}
	if (t->meas != NULL)
		pfree(t->meas);
	t->meas = meas;
	t->bytes += (Size) t->cap * (to->nmeas - from) * sizeof(SiftScopeLeafAgg);
}

/* Widen whichever of dst or src has fewer measures so sift_scube_merge_leaves can fold them */
const SiftScopeCubeAcc *
sift_scube_align_leaves(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src,
						SiftScopeCubeAcc *tmp, SiftScopeLeafAgg *wide)
{
	if (dst->shape.nmeas < src->shape.nmeas)
	{
		SiftScopeShape to = dst->shape;
		const SiftMeasMask grown = sift_mm_andnot(sift_mm_low_bits(src->shape.nmeas), sift_mm_low_bits(dst->shape.nmeas));

		to.nmeas = src->shape.nmeas;
		to.float_meas = sift_mm_or(to.float_meas, sift_mm_and(src->shape.float_meas, grown));
		to.bin_meas = sift_mm_or(to.bin_meas, sift_mm_and(src->shape.bin_meas, grown));
		sift_scube_widen(dst, &to);
	}
	else if (src->shape.nmeas < dst->shape.nmeas)
	{
		SiftScopeShape wsh = {.nmeas = dst->shape.nmeas, .float_meas = dst->shape.float_meas, .bin_meas = dst->shape.bin_meas, .minmax = src->shape.minmax};

		sift_scube_view(tmp, wsh, wide);
		tmp->row_count = src->row_count;
		tmp->has_time = src->has_time;
		tmp->time_min = src->time_min;
		tmp->time_max = src->time_max;
		tmp->time_nn = src->time_nn;
		tmp->time_min_cnt = src->time_min_cnt;
		tmp->time_max_cnt = src->time_max_cnt;
		for (uint32 m = 0; m < src->shape.nmeas; m++)
		{
			SiftScopeLeafAgg empty;

			wide[m] = *sift_scube_leaf_at(src, m, &empty);
		}
		sift_sday_null_leaves(&wsh, wide, src->shape.nmeas, src->row_count);
		return tmp;
	}
	return src;
}
