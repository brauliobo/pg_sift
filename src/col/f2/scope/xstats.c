/*
 * col/f2/scope/xstats.c - the counters of a read of a summary for EXPLAIN (ANALYZE, SIFT) (col/f2/scope/xstats.h)
 */
#include "postgres.h"

#include "lib/stringinfo.h"

#include "col/f2/scope/xstats.h"
#include "core/explain.h"

bool		sift_scope_xs_on;
SiftScopeExecStats sift_scope_xs;

static void
cache_add(SiftXsCache *into, const SiftXsCache *c)
{
	into->hit += c->hit;
	into->miss += c->miss;
}

static void
xs_add(SiftScopeExecStats *into, const SiftScopeExecStats *x)
{
	into->cd_partitions += x->cd_partitions;
	into->cd_pages += x->cd_pages;
	into->cd_rows += x->cd_rows;
	into->years += x->years;
	into->months += x->months;
	into->dayblocks += x->dayblocks;
	into->slice_fallbacks += x->slice_fallbacks;
	into->slice_why = into->slice_why != NULL ? into->slice_why : x->slice_why;
	into->l1_mask_scans += x->l1_mask_scans;
	into->l1_mask_granules += x->l1_mask_granules;
	into->pd_memo += x->pd_memo;
	into->pd_hash += x->pd_hash;
	into->pd_granule += x->pd_granule;
	into->added_rows += x->added_rows;
	into->added_parts += x->added_parts;
	into->added_slabs += x->added_slabs;
	into->gone_rows += x->gone_rows;
	into->gone_grans += x->gone_grans;
	into->dv_rows_decoded += x->dv_rows_decoded;
	into->overlay_peak = Max(into->overlay_peak, x->overlay_peak);
	cache_add(&into->dv_delta, &x->dv_delta);
	cache_add(&into->slab, &x->slab);
	cache_add(&into->gone, &x->gone);
	cache_add(&into->hot_sub, &x->hot_sub);
	cache_add(&into->live_cube, &x->live_cube);
	into->bypass = into->bypass != NULL ? into->bypass : x->bypass;
}

void
sift_scope_xs_count(SiftScopeExecStats *into, void (*read) (void *), void *arg)
{
	const bool	was_on = sift_scope_xs_on;
	const SiftScopeExecStats was = sift_scope_xs;

	memset(&sift_scope_xs, 0, sizeof(sift_scope_xs));
	sift_scope_xs_on = into != NULL;
	PG_TRY();
	{
		read(arg);
		if (into != NULL)
			xs_add(into, &sift_scope_xs);
	}
	PG_FINALLY();
	{
		sift_scope_xs_on = was_on;
		sift_scope_xs = was;
	}
	PG_END_TRY();
}

static void
prop(ExplainState *es, const char *name, uint64 v)
{
	ExplainPropertyUInteger(name, NULL, v, es);
}

static void
work_structured(const SiftScopeExecStats *x, ExplainState *es)
{
	prop(es, "Years", x->years);
	prop(es, "Months", x->months);
	prop(es, "Day Blocks", x->dayblocks);
	prop(es, "Slice Fallbacks", x->slice_fallbacks);
	if (x->slice_why != NULL)
		ExplainPropertyText("Slice Fallback Reason", x->slice_why, es);
	prop(es, "L1 Mask Scans", x->l1_mask_scans);
	prop(es, "L1 Mask Granules", x->l1_mask_granules);
	prop(es, "Pending Delete TIDs From Memo", x->pd_memo);
	prop(es, "Pending Delete TIDs From Hash", x->pd_hash);
	prop(es, "Pending Delete TIDs From Granules", x->pd_granule);
	prop(es, "Overlay Added Rows", x->added_rows);
	prop(es, "Overlay Added Parts", x->added_parts);
	prop(es, "Overlay Added Slabs", x->added_slabs);
	prop(es, "Overlay Gone Rows", x->gone_rows);
	prop(es, "Overlay Gone Granules", x->gone_grans);
	prop(es, "DV Rows Decoded", x->dv_rows_decoded);
}

static void
cache_structured(const char *name, const SiftXsCache *c, ExplainState *es)
{
	ExplainOpenGroup(name, name, true, es);
	prop(es, "Hits", c->hit);
	prop(es, "Misses", c->miss);
	ExplainCloseGroup(name, name, true, es);
}

static void
cache_text(StringInfo b, const char *name, const SiftXsCache *c)
{
	appendStringInfo(b, "%s%s=" UINT64_FORMAT "/" UINT64_FORMAT, b->len > 0 ? ", " : "", name, c->hit, c->miss);
}

void
sift_scope_xs_explain(const SiftScopeExecStats *x, ExplainState *es)
{
	StringInfoData b;

	const bool details = sift_explain_wanted(es);

	if (!details && es->format == EXPLAIN_FORMAT_TEXT && x->cd_partitions == 0)
		return;
	ExplainPropertyUInteger("Column Delta Partitions Read", NULL, x->cd_partitions, es);
	ExplainPropertyUInteger("Column Delta Pages Read", NULL, x->cd_pages, es);
	ExplainPropertyUInteger("Column Delta Rows Corrected", NULL, x->cd_rows, es);
	ExplainPropertyUInteger("Overlay Peak Bytes", NULL, x->overlay_peak, es);
	if (!details)
		return;
	if (es->format != EXPLAIN_FORMAT_TEXT)
	{
		ExplainOpenGroup("Scope Summary Work", "Scope Summary Work", true, es);
		work_structured(x, es);
		ExplainCloseGroup("Scope Summary Work", "Scope Summary Work", true, es);
		ExplainOpenGroup("Scope Caches", "Scope Caches", true, es);
		cache_structured("DV Delta", &x->dv_delta, es);
		cache_structured("Slab", &x->slab, es);
		cache_structured("Gone", &x->gone, es);
		cache_structured("Hot Sub", &x->hot_sub, es);
		cache_structured("Live Cube", &x->live_cube, es);
		if (x->bypass != NULL)
			ExplainPropertyText("Bypass", x->bypass, es);
		ExplainCloseGroup("Scope Caches", "Scope Caches", true, es);
		return;
	}
	initStringInfo(&b);
	appendStringInfo(&b, "years=" UINT64_FORMAT ", months=" UINT64_FORMAT ", dayblocks=" UINT64_FORMAT ", slice_fallbacks=" UINT64_FORMAT,
					 x->years, x->months, x->dayblocks, x->slice_fallbacks);
	if (x->slice_why != NULL)
		appendStringInfo(&b, " (%s)", x->slice_why);
	appendStringInfo(&b, ", l1_mask_scans=" UINT64_FORMAT " (granules=" UINT64_FORMAT "), pend_del_tids: memo=" UINT64_FORMAT " hash=" UINT64_FORMAT " granule=" UINT64_FORMAT,
					 x->l1_mask_scans, x->l1_mask_granules, x->pd_memo, x->pd_hash, x->pd_granule);
	appendStringInfo(&b, ", overlay: added=" UINT64_FORMAT " rows (" UINT64_FORMAT " parts, " UINT64_FORMAT " slabs), gone=" UINT64_FORMAT " rows (" UINT64_FORMAT " grans)",
					 x->added_rows, x->added_parts, x->added_slabs, x->gone_rows, x->gone_grans);
	ExplainPropertyText("Scope Summary Work", b.data, es);
	resetStringInfo(&b);
	cache_text(&b, "dv_delta", &x->dv_delta);
	cache_text(&b, "slab", &x->slab);
	cache_text(&b, "gone", &x->gone);
	cache_text(&b, "hot_sub", &x->hot_sub);
	cache_text(&b, "live_cube", &x->live_cube);
	if (x->bypass != NULL)
		appendStringInfo(&b, ", bypass: %s", x->bypass);
	ExplainPropertyText("Scope Caches", b.data, es);
	pfree(b.data);
}
