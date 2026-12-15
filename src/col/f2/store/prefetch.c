/*
 * col/f2/store/prefetch.c - lookahead async ReadStream prefetch across spans and morsels for sift_table scans (col/f2/store/scan_int.h).
 * Only zone/skip/point-surviving granules and projected columns are prefetched.
 */
#include "postgres.h"

#include "col/f2/marks.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/prefetch/prefetch.h"
#include "col/f2/scan/bridge_core.h"
#include "col/f2/store/scan_int.h"
#include "col/f2/tier/host.h"
#include "col/f2/tier/prefetch.h"

static bool
granule_prefetched_wanted(SiftStorePart *p, uint32 g)
{
	const SiftStoreScan *s = p->s;
	const SiftStoreScanOpts *o = s->o;
	const SiftGranuleDesc *gd = &p->pin->gdir[g];
	const SiftScanRowMask *filter = o->row_mask;
	const uint64 *mask = filter != NULL ? filter->rows(filter->arg, p->d->part_gen, g) : NULL;

	if (mask != NULL && sift_scan_mask_empty(mask, gd->nrows))
		return false;
	if (o->tid_range && sift_f2_tid_range_excludes(o->tid_lo, o->tid_hi, p->has_col_delta, gd->tid_min, gd->tid_max))
		return false;
	if (o->bridge != NULL)
	{
		const SiftTidIndexEntry *t = &sift_f2_pin_tidx(o->rel, p->pin)[g];

		if (!sift_tidbridge_granule_may_match(o->bridge, t->tid_min, t->tid_max, t->blk_bloom))
			return false;
	}
	if (sift_store_granule_prune(p, g, false, p->r->decided, p->r->exceptions) != SIFT_STORE_PRUNE_KEEP)
		return false;
	if (mask == NULL && o->bound == NULL && o->gran_sink != NULL)
	{
		bool		ans;

		if (o->npreds > 0)
			memcpy(s->offer_decided, p->r->decided, o->npreds);
		ans = sift_store_granule_answered(p, g);
		p->r->pf_checked_g[p->r->pf_nchecked] = g;
		p->r->pf_checked_ans[p->r->pf_nchecked] = ans;
		p->r->pf_nchecked++;
		if (ans)
			return false;
	}
	return true;
}

bool
sift_store_prefetch_was_offered(SiftPartRead *r, uint32 g, bool *answered)
{
	while (r->pf_check_cur < r->pf_nchecked && r->pf_checked_g[r->pf_check_cur] < g)
		r->pf_check_cur++;
	if (r->pf_check_cur < r->pf_nchecked && r->pf_checked_g[r->pf_check_cur] == g)
	{
		*answered = r->pf_checked_ans[r->pf_check_cur++];
		return true;
	}
	return false;
}

static void
emit_remote_prefetch(SiftStorePart *p, const uint32 spans[][2], int nspans)
{
	const SiftStoreScan *s = p->s;
	const SiftPart *part = p->pin->part;
	const SiftGranuleDesc *dir = p->pin->gdir;
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	SiftTierRawRange raw[SIFT_TIER_PF_WINDOW_GRANULES];
	int			nraw = 0;

	if (gs == NULL || dir == NULL || nspans <= 0 || part->remote == NULL)
		return;
	if (p->remote_pf == NULL)
		p->remote_pf = sift_tier_host_pf_open(s->o->rel, part->remote);
	if (p->remote_pf == NULL)
		return;
	for (int i = 0; i < nspans && nraw < SIFT_TIER_PF_WINDOW_GRANULES; i++)
		for (uint32 g = spans[i][0]; g < spans[i][1] && nraw < SIFT_TIER_PF_WINDOW_GRANULES; g++)
			if (g < part->hdr.ngranules && dir[g].data_len > 0)
				raw[nraw++] = (SiftTierRawRange) {.off = gs->off + dir[g].data_off,.len = dir[g].data_len};
	if (nraw == 0)
		return;
	sift_tier_pf_enqueue(p->remote_pf, raw, nraw);
	if (s->o->grans != NULL)
		s->o->grans->aio_batches++;
}

static void
emit_prefetch(SiftStorePart *p, const uint32 spans[][2], int nspans)
{
	const SiftStoreScan *s = p->s;
	const SiftPartRead *r = p->r;
	const SiftPart *part = p->pin->part;
	const SiftGranuleDesc *dir = p->pin->gdir;
	const bool *want;
	bool		want_tids;
	uint64		pf;

	if (nspans <= 0 || dir == NULL || s->o->pinwin != NULL || (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) || r->has_cands)
		return;
	if (part->remote != NULL)
	{
		emit_remote_prefetch(p, spans, nspans);
		return;
	}
	if (r->pf_win > 0 && !sift_afilt_dense(&s->lf.af))
		return;
	if (s->o->npreds > 0 && sift_store_pred_likely_selective(p) && (s->lf.af.granules_seen == 0 || !sift_afilt_dense(&s->lf.af)))
	{
		want = r->phys_pred_want;
		want_tids = false;
	}
	else
	{
		want = r->all_phys_want ? NULL : r->phys_want;
		want_tids = !s->o->tids_unneeded;
	}
	pf = sift_f2_prefetch_cols(s->o->rel, part, dir, spans, nspans, want, want_tids);
	if (pf > 0 && s->o->grans != NULL)
	{
		s->o->grans->aio_batches++;
		s->o->grans->aio_blocks += pf;
	}
}

void
sift_store_prefetch_window(SiftStorePart *p, uint32 cur_g)
{
	SiftPartRead *r = p->r;
	uint32		spans[SIFT_TIER_PF_WINDOW_GRANULES][2];
	int			win;
	int			ns = 0;
	int			taken = 0;

	if (r == NULL || r->order != NULL || p->s->replaying || p->pin == NULL || r->has_cands)
		return;
	win = p->pin->part->remote != NULL ? SIFT_TIER_PF_WINDOW_GRANULES : SIFT_PF_WINDOW_GRANULES;
	if (r->pf_span < r->span)
	{
		r->pf_span = r->span;
		r->pf_g = cur_g;
	}
	if (r->pf_span >= r->nspans)
		return;
	r->pf_nchecked = 0;
	r->pf_check_cur = 0;
	while (r->pf_span < r->nspans && taken < win)
	{
		uint32		lo = r->pf_span == r->span ? Max(r->pf_g, cur_g) : r->pf_g;
		uint32		hi = r->spans.items[r->pf_span][1];

		if (lo < r->spans.items[r->pf_span][0])
			lo = r->spans.items[r->pf_span][0];
		while (lo < hi && taken < win)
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
	emit_prefetch(p, (const uint32 (*)[2]) spans, ns);
	r->pf_win++;
}

void
sift_store_prefetch_morsel(SiftStorePart *p, uint32 g_lo, uint32 g_hi)
{
	uint32		spans[SIFT_TIER_PF_WINDOW_GRANULES][2];
	int			win;
	int			ns = 0;
	int			taken = 0;

	if (p == NULL || p->pin == NULL || p->r == NULL || p->s->replaying || p->r->has_cands || g_lo >= g_hi)
		return;
	win = p->pin->part->remote != NULL ? SIFT_TIER_PF_WINDOW_GRANULES : SIFT_PF_WINDOW_GRANULES;
	p->r->pf_nchecked = 0;
	p->r->pf_check_cur = 0;
	for (uint32 g = g_lo; g < g_hi && taken < win; g++, taken++)
	{
		if (!granule_prefetched_wanted(p, g))
			continue;
		if (ns > 0 && spans[ns - 1][1] == g)
			spans[ns - 1][1]++;
		else
		{
			spans[ns][0] = g;
			spans[ns][1] = g + 1;
			ns++;
		}
	}
	emit_prefetch(p, (const uint32 (*)[2]) spans, ns);
	p->r->pf_win++;
}

void
sift_store_prefetch_advance(SiftStorePart *p, uint32 cur_g)
{
	const SiftSecDirEntry *gs;
	uint64		cursor_off = 0;

	if (p == NULL || p->remote_pf == NULL || p->pin == NULL)
		return;
	gs = sift_part_section(p->pin->part, SEC_GRANULES);
	if (gs != NULL && cur_g < p->pin->part->hdr.ngranules)
		cursor_off = gs->off + p->pin->gdir[cur_g].data_off;
	sift_tier_pf_advance(p->remote_pf, cursor_off);
}

void
sift_store_prefetch_close(SiftStorePart *p)
{
	if (p != NULL && p->remote_pf != NULL)
	{
		sift_tier_pf_close(p->remote_pf);
		p->remote_pf = NULL;
	}
}
