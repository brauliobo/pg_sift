/*
 * col/f2/scope/over_dv.c - the rows a summary names that the snapshot does not see (deletion vectors, pending deletes, unsettled inserters, and non-NULL exclusion rows), cached by (key, span).
 */
/* check-memory: allow-allocs the rows kept are the overlay of one snapshot, which gone_open bounds */
#include "postgres.h"

#include "col/f2/cube/mask.h"
#include "col/f2/scope/hot_cache.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/tier/host.h"
#include "col/f2/cube/span.h"

struct GoneGranule
{
	SiftF2ScopeSlot *s;
	uint32		g;
	uint32		n;
	uint16	   *rows;
};

bool
sift_f2s_slot_dirty(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	if (s->pruned)
		return false;
	return s->dirty ||
		(((!p->gone_read || p->gone_span.all || s->excl_zones != NULL) &&
		  ((int) (s - p->s) >= p->n || p->need_summary_excl)) && sift_f2s_slot_excl(p, s));
}

static void
append_gone_granule(struct GoneGranule **gran, uint32 *ngran, uint32 *cap, uint32 *total, SiftF2ScopeSlot *s, uint32 g, const uint16 *rows, uint32 n)
{
	if (*ngran == *cap)
	{
		*cap = Max(*cap * 2, 16);
		*gran = *gran == NULL ? palloc(*cap * sizeof(struct GoneGranule)) : repalloc(*gran, *cap * sizeof(struct GoneGranule));
	}
	(*gran)[(*ngran)++] = (struct GoneGranule) {s, g, n, memcpy(palloc(n * sizeof(uint16)), rows, n * sizeof(uint16))};
	*total += n;
}

static bool
collect_granule(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, struct GoneGranule **gran, uint32 *ngran, uint32 *cap, uint64 max, uint32 *total)
{
	const uint16 *rows;
	uint32		n = sift_f2s_granule_gone(p, s, g, &rows);

	if (n == 0)
		return true;
	if (*total + n > max)
		return false;
	append_gone_granule(gran, ngran, cap, total, s, g, rows, n);
	return true;
}

/* The granules of the parts the summary names that hold rows the snapshot does not see, each with those rows; false when they are more than max */
static bool
gone_granules(SiftF2ScopeParts *p, struct GoneGranule **out, uint32 *ngran, uint64 max, uint32 *total)
{
	uint32		cap = 0;
	struct GoneGranule *gran = NULL;
	const SiftScopeReadMask none = {0};
	const SiftScopeReadMask *mask = p->meta != NULL && (p->nfkeys > 0 || !p->gone_span.all) ? sift_f2s_keys_mask(p, &p->gone_span) : &none;
	bool		ok = true;

	*total = 0;
	*ngran = 0;
	for (int i = 0; ok && i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];

		if (i % SIFT_TIER_FETCH_BATCH == 0)
			sift_f2s_prime_slots(p, i, Min(p->n, i + SIFT_TIER_FETCH_BATCH), mask, true);

		if (s->part_gen == 0 || !sift_rmask_want_span(mask, s->base, s->ng) || !sift_f2s_slot_dirty(p, s))
			continue;
		if (!s->unseen && !p->need_summary_excl)
		{
			const SiftDv *dv;

			if (sift_f2s_dv_meta_excludes(p, s, &p->gone_span))
				continue;
			(void) sift_f2s_slot_dv(p, s, 0);
			dv = s->dv;
			if (dv == NULL)
				continue;
			for (int d = 0; ok && d < dv->ndirty; d++)
			{
				const uint32 g = dv->gran[d].granule_id;

				if (g < s->phys_first || g >= s->phys_first + s->ng ||
					!sift_rmask_want(mask, s->base + (g - s->phys_first)))
					continue;
				ok = collect_granule(p, s, g, &gran, ngran, &cap, max, total);
			}
			continue;
		}
		if (!s->unseen)
		{
			const SiftDv *dv;
			const SiftGranuleDesc *dir = sift_f2s_slot_gdir(p, s);
			const bool	any_excl = sift_f2s_slot_excl(p, s);
			int			d = 0;

			(void) sift_f2s_slot_dv(p, s, 0);
			dv = s->dv;
			for (uint32 off = 0; ok && off < s->ng; off++)
			{
				const uint32 g = s->phys_first + off;
				bool		has_dv;

				if (!sift_rmask_want(mask, s->base + off))
					continue;
				while (dv != NULL && d < dv->ndirty && dv->gran[d].granule_id < g)
					d++;
				has_dv = dv != NULL && d < dv->ndirty && dv->gran[d].granule_id == g;
				if (!has_dv && (!any_excl || s->excl_zones[g].nnull == dir[g].nrows))
					continue;
				ok = collect_granule(p, s, g, &gran, ngran, &cap, max, total);
			}
			continue;
		}
		for (uint32 off = 0; ok && off < s->ng; off++)
		{
			if (!sift_rmask_want(mask, s->base + off))
				continue;
			ok = collect_granule(p, s, s->phys_first + off, &gran, ngran, &cap, max, total);
		}
	}
	*out = gran;
	return ok;
}

/* The rows of every granule of gran, decoded once: which keys they count for is told by the pairs of each read */
static struct SiftF2ScopeRowSet *
gone_rows(SiftF2ScopeParts *p, const struct GoneGranule *gran, uint32 ngran, uint32 total)
{
	struct SiftF2ScopeRowSet *a = sift_f2s_rowset_new(p, false);
	SiftPartReadPage *page = ngran > 0 ? palloc0(sizeof(*page)) : NULL;

	sift_f2s_rowset_room(a, total);
	for (uint32 k = 0; k < ngran; k++)
	{
		SiftScopeRows r = {0};
		SiftPart   *part = sift_f2s_slot_part(p, gran[k].s);
		SiftPartReadPage *saved = part->read_page;
		uint8		saved_mask = part->read_page_mask;
		MemoryContext old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));

		sift_part_set_read_page(part, page, 0);
		r.want_filter = p->meta_excl_covered;
		PG_TRY();
		{
			sift_f2s_decode_rows(p, gran[k].s, gran[k].g, gran[k].rows, gran[k].n, false, &r);
		}
		PG_FINALLY();
		{
			sift_part_set_read_page(part, saved, saved_mask);
		}
		PG_END_TRY();
		MemoryContextSwitchTo(old);
		sift_f2s_rowset_room(a, gran[k].n);
		for (uint32 i = 0; i < gran[k].n; i++)
			if (r.excluded == NULL || !r.excluded[i])
				sift_f2s_rowset_append(a, &r, i, gran[k].rows[i]);
	}
	if (page != NULL)
		pfree(page);
	sift_f2s_rowset_finish(p, a);
	return a;
}

static void
gone_open(SiftF2ScopeParts *p)
{
	struct GoneGranule *gran = NULL;
	uint32		ngran,
				total;
	MemoryContext gone_cx = sift_f2s_cx(p, &p->gone_cx, "sift scope gone rows");

	p->gone_read = false;
	p->gone = NULL;
	p->gone_many = false;
	MemoryContextReset(gone_cx);
	if (gone_granules(p, &gran, &ngran, sift_f2s_overlay_cap(p), &total))
	{
		MemoryContext old = MemoryContextSwitchTo(gone_cx);

		if (ngran > 0)
			p->gone = gone_rows(p, gran, ngran, total);
		MemoryContextSwitchTo(old);
	}
	else
		p->gone_many = true;
	SIFT_XS_ADD(gone_rows, p->gone != NULL ? p->gone->n : 0);
	SIFT_XS_ADD(gone_grans, ngran);
	for (uint32 i = 0; i < ngran; i++)
		pfree(gran[i].rows);
	if (gran != NULL)
		pfree(gran);
	p->gone_loaded = p->gone_span;
	p->gone_read = true;
}

static bool
span_covers(SiftScopeSpan outer, SiftScopeSpan inner)
{
	return outer.all || sift_scope_span_empty(inner) || (!inner.all && outer.lo <= inner.lo && (outer.hi_open || (!inner.hi_open && inner.hi <= outer.hi)));
}

/* gone read for a span that holds span: the rows read for another span do not tell those of this one */
static void
gone_cover(SiftF2ScopeParts *p, SiftScopeSpan span)
{
	if (p->gone_read && span_covers(p->gone_loaded, span))
		return;
	p->gone_span = sift_scope_span_union(p->gone_span, span);
	gone_open(p);
}

bool
sift_f2s_prepare_gone(SiftF2ScopeParts *p, SiftScopeSpan span)
{
	if (!p->any_dirty)
		return true;
	gone_cover(p, span);
	return !p->gone_many;
}

static bool
gone_cacheable(const SiftF2ScopeParts *p)
{
	return p->pair_gen != 0 && p->nchanged == 0 && sift_f2s_snap_cacheable(p);
}

static bool
cache_has_key_span(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span)
{
	int32		lo_m,
				hi_m;
	SiftScopeL2Root scratch;
	const SiftScopeL2Root *r;
	uint32		nm;
	SiftScopeMonthBucket *bk;
	bool		ok = true;

	if (span.all)
		return sift_f2s_gone_cache_has(p, key, SIFT_SPAN_ALL);
	lo_m = sift_scope_month_of(span.lo);
	hi_m = sift_scope_span_last_month(&span);
	if (span.lo == sift_scope_month_first(lo_m) && (span.hi_open || (span.hi < PG_INT64_MAX && span.hi == sift_scope_month_end(hi_m))) && (int64) hi_m - lo_m < 64)
	{
		for (int32 m = lo_m; m <= hi_m; m++)
			if (!sift_f2s_gone_cache_has(p, key, sift_scope_span_month(m)))
				return false;
		return true;
	}
	if (p->meta == NULL)
		return false;
	r = sift_scope_l2_find(p->meta, key, &scratch);
	if (r == NULL)
		return true;
	nm = sift_scope_monthmap_nmonths(p->meta, r);
	if (nm == 0)
		return false;
	bk = palloc(nm * sizeof(*bk));
	(void) sift_scope_monthmap_buckets(p->meta, r, bk, nm);
	for (uint32 b = 0; ok && b < nm; b++)
		if (bk[b].month_id >= lo_m && bk[b].month_id <= hi_m)
			ok = sift_f2s_gone_cache_has(p, key, sift_scope_span_month(bk[b].month_id));
	pfree(bk);
	return ok;
}

static bool
cache_covers_exclusions(const SiftF2ScopeParts *p, SiftScopeSpan span)
{
	if (!gone_cacheable(p))
		return false;
	if (sift_scope_span_empty(span))
		return true;
	if (p->nfkeys > 0)
	{
		for (uint32 k = 0; k < p->nfkeys; k++)
			if (!cache_has_key_span(p, p->fkeys[k], span))
				return false;
		return true;
	}
	if (p->meta == NULL || p->meta->hdr.nkeys > 256)
		return false;
	for (uint32 i = 0; i < p->meta->hdr.nkeys; i++)
	{
		SiftScopeL2Root scratch;
		const SiftScopeL2Root *r = sift_scope_root_at(p->meta, i, &scratch);

		if (!cache_has_key_span(p, r->scope_key, span))
			return false;
	}
	return true;
}

bool
sift_f2_scope_prepare_exclusions(SiftF2Scope *sc, SiftScopeSpan span)
{
	SiftF2ScopeParts *p = sc->entity.arg;

	p->gone_span = span;
	if (!p->any_dirty)
	{
		p->gone_loaded = SIFT_SPAN_ALL;
		p->gone_read = true;
		return true;
	}
	if (!p->need_summary_excl)
		return true;
	if (cache_covers_exclusions(p, span))
		return true;
	gone_cover(p, span);
	return !p->gone_many;
}

SiftScopeGone
sift_f2s_gone_sink(SiftF2ScopeParts *p, int64 scope_key, SiftScopeSpan span, SiftF2sSink *k)
{
	if (!p->gone_read && sift_f2s_dv_delta_sink(p, scope_key, span, k))
		return SIFT_GONE_ROWS;
	sift_f2s_sink_reset(k);
	gone_cover(p, span);
	if (p->gone_many)
		return SIFT_GONE_ABORT;
	if (p->gone != NULL)
		sift_f2s_rowset_sink(p, p->gone, scope_key, span, k);
	return SIFT_GONE_ROWS;
}

/* The gone rows of the key in span as one cube, cached by (key, span) when the read can keep them; many is what too many rows to read answer */
static SiftScopeGone
gone_one(SiftF2ScopeParts *p, int64 scope_key, SiftScopeSpan span, SiftScopeGone many, SiftScopeCubeAcc *out)
{
	const bool	cacheable = gone_cacheable(p);
	SiftScopeGone what;
	SiftF2sSink k;

	if (cacheable && sift_f2s_gone_cache_get(p, scope_key, span, out, &what))
		return what;
	k = sift_f2s_sink_one(out, p->sc);
	if (sift_f2s_gone_sink(p, scope_key, span, &k) == SIFT_GONE_ABORT)
	{
		sift_scube_free(out);
		return many;
	}
	what = out->row_count > 0 ? SIFT_GONE_ROWS : SIFT_GONE_NONE;
	if (what == SIFT_GONE_NONE)
		sift_scube_free(out);
	if (cacheable)
		sift_f2s_gone_cache_put(p, scope_key, span, what == SIFT_GONE_ROWS ? out : NULL);
	return what;
}

SiftScopeGone
sift_f2s_gone_span_cube(SiftF2ScopeParts *p, int64 scope_key, SiftScopeSpan span, SiftScopeCubeAcc *out)
{
	return p->any_dirty ? gone_one(p, scope_key, span, SIFT_GONE_ABORT, out) : SIFT_GONE_NONE;
}

SiftScopeGone
sift_f2s_gone_cube(void *arg, int64 scope_key, int32 month, SiftScopeCubeAcc *out)
{
	SiftF2ScopeParts *p = arg;

	return gone_one(p, scope_key, sift_scope_span_month(month), SIFT_GONE_MANY, out);
}
