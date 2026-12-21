/*
 * col/f2/scan/part_answer.c - a sink that answers a whole part from what its header holds (the dictionaries of the part, the zones of its granules) without a granule read.
 */
#include "postgres.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/scan/int.h"
#include "col/f2/view.h"
#include "utils/memutils.h"

void
sift_f2_call_sink(F2Scan *s, const SiftF2Batch *b)
{
	MemoryContext old = s->caller_cx != NULL ? MemoryContextSwitchTo(s->caller_cx) : CurrentMemoryContext;

	s->sink(s->sink_arg, b);
	if (s->caller_cx != NULL)
		MemoryContextSwitchTo(old);
}

bool
sift_f2_call_part_sink(F2Scan *s, const SiftPartDesc *d, bool clean, bool *tids_unneeded)
{
	MemoryContext old = s->caller_cx != NULL ? MemoryContextSwitchTo(s->caller_cx) : CurrentMemoryContext;
	bool		answered;

	*tids_unneeded = false;
	answered = s->part_sink(s->sink_arg, d, clean, tids_unneeded);

	if (s->caller_cx != NULL)
		MemoryContextSwitchTo(old);
	return answered;
}

bool
sift_f2_pending_granule(const SiftColDeltaPartMap *cd_map, uint32 g, const SiftPendDelIndex *px, const SiftTidIndexEntry *tix)
{
	return px != NULL && (tix == NULL || sift_cdi_map_remaps(cd_map, g) || sift_pdel_idx_may_hit_granule(px, tix));
}

bool
sift_f2_call_gran_sink(F2Scan *s, Relation rel, SiftF2PartPin *pin, const PartPreds *pp, const SiftColSchema *schema, uint32 g, uint32 g0, const SiftZone *const *zones,
						const SiftDvGran *dg, Snapshot snap, bool *decided, const SiftZone **offer_zones,
						bool *offer_exc, bool pend_hit, const SiftPendDelIndex *px)
{
	MemoryContext old;
	bool		ok;

	for (int k = 0; k < s->npreds; k++)
	{
		offer_zones[k] = zones[k] != NULL ? &zones[k][g - g0] : NULL;
		offer_exc[k] = pp->nexc > 0 && sift_f2_exc_has(pp->exc, pp->nexc, g, s->preds[k].col);
	}
	old = s->caller_cx != NULL ? MemoryContextSwitchTo(s->caller_cx) : CurrentMemoryContext;
	ok = s->gran_sink(s->gran_arg, &(SiftF2GranOffer) {.rel = rel,.part = pin->part,.desc = s->part,.schema = schema,.g = g,.gd = &pin->gdir[g],.dead = dg,.snap = snap,
					  .preds = s->preds,.psets = s->psets,.npreds = s->npreds,.decided = decided,.zones = offer_zones,.exceptions = offer_exc,.pend_hit = pend_hit,
					  .patch = sift_cdi_map_granule(pp->cd_map, g),.px = px,.vis = SIFT_GVIS_HEAP});
	if (s->caller_cx != NULL)
		MemoryContextSwitchTo(old);
	return ok;
}

bool
sift_f2_batch_leaf_zone(Relation rel, const SiftPart *part, const PartPreds *pp, uint32 g, uint32 nrows, bool has_cdi,
						int leaf, SiftZone *zone_out, uint32 *nrows_out)
{
	const SiftSecDirEntry *zs;

	if (part == NULL || has_cdi || leaf < 0 || (uint32) leaf >= part->hdr.ncols)
		return false;
	if (pp != NULL && ((pp->nexc > 0 && sift_f2_exc_has(pp->exc, pp->nexc, g, leaf)) ||
					   (pp->npatch > 0 && sift_f2_exc_has(pp->patch, pp->npatch, g, leaf))))
		return false;
	zs = sift_part_section(part, SEC_ZONES);
	if (zs == NULL || zs->len != (uint64) part->hdr.ncols * part->hdr.ngranules * sizeof(SiftZone))
		return false;
	sift_part_read_section_bytes(rel, part, zs, ((uint64) leaf * part->hdr.ngranules + g) * sizeof(SiftZone),
								 sizeof(SiftZone), zone_out);
	*nrows_out = nrows;
	return true;
}

bool
sift_f2_deferred_leaf_zone(void *ctx, int leaf, SiftZone *zone_out, uint32 *nrows_out)
{
	const F2DeferredLoadCtx *d = ctx;

	return sift_f2_batch_leaf_zone(d->rel, d->part, d->pp, d->g, (uint32) d->n, d->has_cdi, leaf, zone_out, nrows_out);
}

void
sift_f2_deferred_load_elems(void *ctx, int leaf, const uint16 *elems, int nelems)
{
	F2DeferredLoadCtx *d = ctx;
	MemoryContext old;

	if (leaf < 0 || nelems <= 0)
		return;
	old = MemoryContextSwitchTo(d->gcx);
	if (!d->lg->loaded[leaf + 1])
	{
		const int	chunk = leaf + 1;

		sift_lazy_granule_load(d->rel, d->lg, &chunk, 1);
	}
	if (d->has_cdi && d->pp->cd_map != NULL)
	{
		if (d->views[leaf].isnull == NULL)
			d->views[leaf] = sift_f2_decode_view(&d->schema->cols[leaf], d->v, leaf, d->n, false, NULL, 0);
		(void) sift_cdi_map_patch(d->pp->cd_map, d->schema, d->g, d->views, NULL, d->n, d->gcx);
	}
	else
		sift_f2_decode_elem_view(&d->schema->cols[leaf], d->v, leaf, elems, nelems, &d->views[leaf]);
	MemoryContextSwitchTo(old);
}

/* Collect the column leaves the scan reads (predicates, returned columns, sink leaves, and parent group leaves). */
int
sift_f2_scan_used_cols(const F2Scan *s, const SiftColSchema *schema, bool *used, bool *all_used)
{
	int			n = 0;

	for (int k = 0; k < s->npreds; k++)
		for (int c = s->preds[k].col; c < s->preds[k].col + sift_f2_pred_nleaves(schema->cols, &s->preds[k]); c++)
			n += !used[c] && (used[c] = true);
	for (int j = 0; s->sink == NULL && j < s->nret; j++)
		n += !used[s->ret_leaf[j]] && (used[s->ret_leaf[j]] = true);
	for (int j = 0; j < s->nsink_leaves; j++)
		n += !used[s->sink_leaves[j]] && (used[s->sink_leaves[j]] = true);
	for (int c = 0; c < schema->ncols; c++)
		if (used[c] && schema->cols[c].parent >= 0)
		{
			int			par = schema->cols[c].parent;

			n += !used[par] && (used[par] = true);
		}
	*all_used = n == schema->ncols;
	return n;
}

/* When selective predicates remain undecided in the window, prefetch predicate leaves only and defer payload leaves. */
static int
collect_prefetch_cols(const F2Scan *s, const SiftColSchema *schema, const GranuleWindow *w, bool *used, bool *all_used, bool *want_tids)
{
	bool		defer_payload = false;

	if (s->npreds > 0 && !sift_afilt_dense(&s->lf.af))
	{
		const uint32 wn = w->end - w->base;
		const size_t np = Max(s->npreds, 1);

		for (uint32 i = 0; i < wn && !defer_payload; i++)
			if (!w->skipped[i])
				for (int k = 0; k < s->npreds; k++)
					if (!w->decided[i * np + k])
					{
						defer_payload = true;
						break;
					}
	}
	if (!defer_payload)
	{
		*want_tids = !s->tids_unneeded;
		return sift_f2_scan_used_cols(s, schema, used, all_used);
	}
	*want_tids = false;
	{
		int			n = 0;

		for (int k = 0; k < s->npreds; k++)
			for (int c = s->preds[k].col; c < s->preds[k].col + sift_f2_pred_nleaves(schema->cols, &s->preds[k]); c++)
				n += !used[c] && (used[c] = true);
		*all_used = n == schema->ncols;
		return n;
	}
}

/* Offer surviving granules of the window to gran_sink (SEC_PREAGG) before prefetching SEC_GRANULES for the ones left */
void
sift_f2_prefetch_window(Relation rel, F2Scan *s, SiftF2PartPin *pin, const PartPreds *pp, const SiftColSchema *schema, const SiftGranuleDesc *dir,
						const SiftZone *const *zones, const SiftZone *bound_zones, uint32 g0, GranuleWindow *w,
						const SiftTidIndexEntry *tix, Snapshot snap,
						const SiftZone **offer_zones, bool *offer_exc, const SiftPendDelIndex *px)
{
	const uint32 wn = w->end - w->base;
	const size_t np = Max(s->npreds, 1);
	uint32		spans[SIFT_PF_WINDOW_SPANS][2];
	int			ns;

	for (uint32 i = 0; i < wn; i++)
	{
		const uint32 g = w->base + i;
		const uint64 *mask;

		if (w->skipped[i])
			continue;
		if (bound_zones != NULL && sift_f2_bound_excludes(s->bound, &bound_zones[g], sift_f2_exc_has(pp->exc, pp->nexc, g, s->sink_leaves[s->bound_sink_leaf])))
		{
			F2_STAT(zone_skipped);
			F2_GRANS(s, pruned_zone);
			w->skipped[i] = true;
			continue;
		}
		if (s->survey)
			continue;
		mask = s->row_mask != NULL ? s->row_mask->rows(s->row_mask->arg, s->part->part_gen, g) : NULL;
		if (mask != NULL && sift_scan_mask_empty(mask, dir[g].nrows))
		{
			F2_GRANS(s, pruned_tid);
			w->skipped[i] = true;
			continue;
		}
		if (mask == NULL && s->gran_sink != NULL && s->bridge == NULL && s->cands == NULL)
		{
			const SiftDvGran *dg = sift_f2_pin_dv_granule(rel, pin, g);
			const bool	pend_hit = sift_f2_pending_granule(pp->cd_map, g, px, tix ? &tix[g] : NULL);

			if (sift_f2_call_gran_sink(s, rel, pin, pp, schema, g, g0, zones, dg, snap, w->decided + (Size) i * np, offer_zones, offer_exc, pend_hit, px))
				w->skipped[i] = true;
		}
	}
	if (s->survey || s->pinwin != NULL || dir == NULL || !sift_pf_window_wanted(w->base - g0, s->router != NULL || sift_afilt_dense(&s->lf.af)))
		return;
	ns = sift_pf_survivor_spans(w->skipped, w->base, wn, spans);
	if (ns > 0)
	{
		bool	   *used = palloc0(Max(schema->ncols, 1));
		bool		all_used = false,
					want_tids = false;
		int			nused = collect_prefetch_cols(s, schema, w, used, &all_used, &want_tids);

		if (nused > 0 || want_tids)
		{
			const uint64 pf = sift_f2_prefetch_cols(rel, pin->part, dir, (const uint32 (*)[2]) spans, ns, all_used ? NULL : used, want_tids);

			if (pf > 0)
			{
				F2_STAT_ADD(prefetched, pf);
				if (s->grans != NULL)
				{
					s->grans->aio_batches++;
					s->grans->aio_blocks += pf;
				}
			}
		}
		pfree(used);
	}
}

static bool
call_part_dict_sink(F2Scan *s, const SiftPartDesc *d, const SiftGranuleDict *dicts)
{
	MemoryContext old = s->caller_cx != NULL ? MemoryContextSwitchTo(s->caller_cx) : CurrentMemoryContext;
	bool		answered = s->part_dict_sink(s->sink_arg, d, dicts);

	if (s->caller_cx != NULL)
		MemoryContextSwitchTo(old);
	return answered;
}

static bool
call_zone_sink(F2Scan *s, const SiftPartDesc *d, const SiftF2PartZone *zone)
{
	MemoryContext old = s->caller_cx != NULL ? MemoryContextSwitchTo(s->caller_cx) : CurrentMemoryContext;
	bool		answered = s->zone_sink(s->sink_arg, d, zone);

	if (s->caller_cx != NULL)
		MemoryContextSwitchTo(old);
	return answered;
}

/* Whether the sink takes the part from the dictionaries of its leaves: the rows of the part are all of it, and each leaf the sink takes as codes has one */
bool
sift_f2_part_dicts_answer(Relation rel, F2Scan *s, const SiftPartitionEntry *e, bool has_col_delta, SiftF2PartPin *pin, const SiftPendDelIndex *px)
{
	SiftGranuleDict *dicts;
	bool		answered;

	if (s->part_dict_sink == NULL || s->sink_dict == NULL || !sift_f2_scan_whole_parts(s) || px != NULL || has_col_delta ||
		pin->desc.dv_blk != InvalidBlockNumber || pin->desc.ndead != 0)
		return false;
	dicts = palloc0(Max(s->nsink_leaves, 1) * sizeof(SiftGranuleDict));
	for (int j = 0; j < s->nsink_leaves; j++)
	{
		const SiftPartDict *pd = s->sink_dict[j] ? sift_part_dict_load(rel, pin->part, s->sink_leaves[j], SIFT_DICT_KIND_STR) : NULL;

		if (pd != NULL)
			dicts[j] = (SiftGranuleDict) {.n = pd->n,.off = pd->off,.bytes = pd->bytes,.part = true};
	}
	answered = call_part_dict_sink(s, &pin->desc, dicts);
	pfree(dicts);
	return answered;
}

/* Whether the zones of the sink leaves answer the part: no row of it is excluded or changed, and no granule of a leaf lacks a value */
bool
sift_f2_zones_answer(Relation rel, F2Scan *s, SiftF2PartPin *pin, const SiftPartitionEntry *e, bool has_col_delta, const SiftPartDesc *d, const SiftPendDelIndex *px)
{
	const uint32 ng = pin->part->hdr.ngranules;
	SiftF2PartZone *zone;
	int			nexc;

	if (s->zone_sink == NULL || !sift_f2_scan_whole_parts(s) || s->nsink_leaves == 0 || px != NULL || d->dv_blk != InvalidBlockNumber || has_col_delta)
		return false;
	(void) sift_f2_pin_exc(rel, pin, &nexc);
	if (nexc > 0)
		return false;
	zone = palloc(s->nsink_leaves * sizeof(SiftF2PartZone));
	for (int j = 0; j < s->nsink_leaves; j++)
	{
		const SiftZone *z = sift_f2_pin_zones(rel, pin, s->sink_leaves[j]);

		zone[j] = (SiftF2PartZone) {.min = PG_INT64_MAX,.max = PG_INT64_MIN};
		if (z == NULL || ng == 0)
			return false;
		for (uint32 g = 0; g < ng; g++)
		{
			if (z[g].flags & SIFT_ZONE_NONE)
				return false;
			zone[j].min = Min(zone[j].min, z[g].min);
			zone[j].max = Max(zone[j].max, z[g].max);
		}
	}
	return call_zone_sink(s, d, zone);
}
