#include "postgres.h"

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
	if (s->npreds == 0 || sift_part_section(pin->part, SEC_GRANULE_TSTRIDE) == NULL)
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
