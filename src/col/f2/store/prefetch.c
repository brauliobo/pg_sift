/*
 * col/f2/store/prefetch.c - lookahead async ReadStream prefetch across spans and morsels for sift_table scans (col/f2/store/scan_int.h).
 */
#include "postgres.h"

#include "col/f2/marks.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/prefetch/prefetch.h"
#include "col/f2/scan/bridge_core.h"
#include "col/f2/store/scan_int.h"

static bool
granule_prefetched_wanted(const SiftStorePart *p, uint32 g)
{
	const SiftStoreScan *s = p->s;
	const SiftStoreScanOpts *o = s->o;
	const SiftGranuleDesc *gd = &p->pin->gdir[g];
	const SiftScanRowMask *filter = o->row_mask;
	const uint64 *mask = filter != NULL ? filter->rows(filter->arg, p->d->part_gen, g) : NULL;

	if (mask != NULL && sift_scan_mask_empty(mask, gd->nrows))
		return false;
	if (o->tid_range && sift_f2_tid_range_excludes(o->tid_lo, o->tid_hi, (p->e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0, gd->tid_min, gd->tid_max))
		return false;
	if (o->bridge != NULL)
	{
		const SiftTidIndexEntry *t = &sift_f2_pin_tidx(o->rel, p->pin)[g];

		if (!sift_tidbridge_granule_may_match(o->bridge, t->tid_min, t->tid_max, t->blk_bloom))
			return false;
	}
	return true;
}

static void
emit_prefetch(const SiftStoreScan *s, Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const uint32 spans[][2], int nspans)
{
	uint64		pf;

	if (nspans <= 0 || dir == NULL || (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) || part->wide != NULL)
		return;
	pf = sift_f2_prefetch_spans(rel, part, dir, spans, nspans);
	if (pf > 0 && s->o->grans != NULL)
	{
		s->o->grans->aio_batches++;
		s->o->grans->aio_blocks += pf;
	}
}

void
sift_store_prefetch_window(SiftStorePart *p)
{
	SiftPartRead *r = p->r;
	uint32		spans[SIFT_PF_WINDOW_GRANULES][2];
	int			ns = 0;
	int			taken = 0;

	if (r == NULL || r->order != NULL || p->s->replaying || p->pin == NULL)
		return;
	if (r->pf_span >= r->nspans)
		return;
	while (r->pf_span < r->nspans && taken < SIFT_PF_WINDOW_GRANULES)
	{
		uint32		lo = r->pf_span == r->span ? Max(r->pf_g, r->g) : r->pf_g;
		uint32		hi = r->spans.items[r->pf_span][1];

		if (lo < r->spans.items[r->pf_span][0])
			lo = r->spans.items[r->pf_span][0];
		while (lo < hi && taken < SIFT_PF_WINDOW_GRANULES)
		{
			if (granule_prefetched_wanted(p, lo))
			{
				if (ns > 0 && spans[ns - 1][1] == lo)
					spans[ns - 1][1]++;
				else
				{
					spans[ns][0] = lo;
					spans[ns][1] = lo + 1;
					ns++;
				}
			}
			lo++;
			taken++;
		}
		r->pf_g = lo;
		if (r->pf_g >= hi)
		{
			r->pf_span++;
			r->pf_g = r->pf_span < r->nspans ? r->spans.items[r->pf_span][0] : 0;
		}
	}
	emit_prefetch(p->s, p->s->o->rel, p->pin->part, p->pin->gdir, (const uint32 (*)[2]) spans, ns);
}

void
sift_store_prefetch_morsel(SiftStorePart *p, uint32 g_lo, uint32 g_hi)
{
	uint32		span[1][2];

	if (p == NULL || p->pin == NULL || p->s->replaying || g_lo >= g_hi)
		return;
	span[0][0] = g_lo;
	span[0][1] = g_hi;
	emit_prefetch(p->s, p->s->o->rel, p->pin->part, p->pin->gdir, (const uint32 (*)[2]) span, 1);
}
