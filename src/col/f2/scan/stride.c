#include "postgres.h"

#include "col/f2/daymask.h"
#include "col/f2/marks.h"
#include "col/f2/scan/int.h"
#include "col/f2/point_dir.h"
#include "col/f2/scope/route.h"
#include "core/page_io.h"
#include "core/simd_kern.h"

void
sift_f2_scan_stride_begin(Relation rel, const F2Scan *s, SiftF2PartPin *pin, PartPreds *pp)
{
	bool		use;

	pp->stride_zones = NULL;
	pp->daymask = NULL;
	pp->dm_use = false;
	pp->sub_km = NULL;
	pp->sub_plan = NULL;
	pp->sub_time_use = false;
	if (s->npreds == 0)
		return;
	pp->daymask = sift_f2_pin_daymask(rel, pin);
	if (pp->daymask != NULL &&
		!sift_f2_time_window_leaf(pp->daymask->col, s->preds, s->npreds, &pp->dm_use, &pp->dm_lo, &pp->dm_hi))
		pp->dm_use = false;
	{
		const SiftF2Rel *f = sift_f2_rel(rel);
		const SiftKeyMarks *km = sift_part_key_marks(rel, pin->part, f);

		if (km != NULL && km->has_sub)
		{
			pp->sub_km = km;
			if (s->keyplan.state == SIFT_KEY_PLAN_RANGES)
				pp->sub_plan = &s->keyplan;
			if (km->sub_time_col > 0 &&
				!sift_f2_time_window_leaf((int) km->sub_time_col - 1, s->preds, s->npreds,
										  &pp->sub_time_use, &pp->sub_time_lo, &pp->sub_time_hi))
				pp->sub_time_use = false;
		}
	}
	if (sift_part_section(pin->part, SEC_GRANULE_TSTRIDE) == NULL)
		return;
	pp->stride_leaf = sift_f2_rel(rel)->spec.time_col - 1;
	if (pp->stride_leaf >= 0 &&
		sift_f2_time_window_leaf(pp->stride_leaf, s->preds, s->npreds, &use, &pp->stride_lo, &pp->stride_hi) && use)
		pp->stride_zones = sift_f2_pin_zones(rel, pin, pp->stride_leaf);
}

void
sift_f2_scan_stride_mask(Relation rel, const SiftPart *part, const PartPreds *pp, uint32 g, int nrows, uint64 *active)
{
	const SiftZone *z;
	SiftTimeStride *strides;
	int			n;

	if (pp->sub_km != NULL && pp->sub_km->has_sub && (pp->sub_plan != NULL || pp->sub_time_use))
	{
		const SiftKeyMarks *km = pp->sub_km;
		const SiftF2Rel *f = sift_f2_rel(rel);
		uint32		nf = sift_key_marks_sub_count(km, g);
		bool		key_ok = pp->sub_plan != NULL;
		bool		time_ok = pp->sub_time_use && km->sub_time_col > 0 &&
			!sift_f2_exc_has(pp->patch, pp->npatch, g, (int) km->sub_time_col - 1) &&
			!sift_f2_exc_has(pp->exc, pp->nexc, g, (int) km->sub_time_col - 1);

		for (int k = 0; key_ok && k < f->nkey && k < km->nkey; k++)
			if (sift_f2_exc_has(pp->patch, pp->npatch, g, f->key_cols[k]) ||
				sift_f2_exc_has(pp->exc, pp->nexc, g, f->key_cols[k]))
				key_ok = false;
		if ((key_ok || time_ok) && nf == (uint32) ((nrows + SIFT_KEY_SUBGRAN_ROWS - 1) / SIFT_KEY_SUBGRAN_ROWS))
		{
			for (uint32 i = 0; i < nf; i++)
			{
				bool		keep = true;

				if (key_ok && !sift_key_plan_overlaps(pp->sub_plan, sift_key_marks_sub_lo(km, g, i),
													  sift_key_marks_sub_hi(km, g, i), km->key_bytes))
					keep = false;
				if (keep && time_ok)
				{
					int64		tmin,
								tmax;

					if (sift_key_marks_sub_time(km, g, i, &tmin, &tmax) &&
						(tmin > tmax || !sift_time_meets(tmin, tmax, pp->sub_time_lo, pp->sub_time_hi)))
						keep = false;
				}
				if (!keep)
				{
					uint64	   *words = active + (Size) i * (SIFT_KEY_SUBGRAN_ROWS / 64);

					F2_STAT_ADD(strides_pruned, sift_col_bits_any(words, SIFT_KEY_SUBGRAN_ROWS));
					memset(words, 0, SIFT_KEY_SUBGRAN_ROWS / 8);
				}
			}
		}
	}
	if (pp->stride_zones == NULL || sift_f2_exc_has(pp->exc, pp->nexc, g, pp->stride_leaf))
		return;
	z = &pp->stride_zones[g];
	if (z->min >= pp->stride_lo && z->max <= pp->stride_hi)
		return;
	strides = sift_part_read_tstride(rel, part, g, &n);
	if (n != (nrows + SIFT_TSTRIDE_ROWS - 1) / SIFT_TSTRIDE_ROWS)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The time stride count does not match granule %u.", g);
	for (int i = 0; i < n; i++)
		if (!sift_time_meets(strides[i].time_min, strides[i].time_max, pp->stride_lo, pp->stride_hi))
		{
			uint64	   *words = active + i * (SIFT_TSTRIDE_ROWS / 64);

			F2_STAT_ADD(strides_pruned, sift_col_bits_any(words, SIFT_TSTRIDE_ROWS));
			memset(words, 0, SIFT_TSTRIDE_ROWS / 8);
		}
	pfree(strides);
}

SiftPointCands *
sift_f2_scan_point(Relation rel, const F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, bool patched, SiftPointCands *cands)
{
	const SiftPointDir *pd;

	if (s->npreds == 0 || patched || (s->router != NULL && sift_scope_router_sparse(s->router, pin->desc.part_gen, pin->part->hdr.ngranules)))
		return NULL;
	pd = sift_f2_pin_point(rel, pin);
	return pd != NULL && sift_point_dir_cands(rel, pin->part, pd, schema, s->preds, s->npreds, CurrentMemoryContext, cands) ? cands : NULL;
}
