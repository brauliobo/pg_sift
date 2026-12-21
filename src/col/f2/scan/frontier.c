/*
 * col/f2/scan/frontier.c - best-first part and granule frontier for bounded Top-K sink scans (col/f2/scan/scan.c).
 *
 * Visits L0 slabs first (unbounded, tightening the threshold immediately), then eligible parts and granules ordered by conservative order bounds
 * (leading sort key, time column envelope, or zone-map min/max) with NULLS FIRST/LAST and exception/column-delta safety, stopping as soon as the
 * remaining frontier cannot beat the K-th accepted winner.
 */
/* check-memory: allow-allocs frontier arrays are bounded by the plan's parts or one part's granules and freed before return */
#include "postgres.h"

#include "miscadmin.h"

#include "col/f2/key_sig.h"
#include "col/f2/scan/par_int.h"
#include "col/f2/vacuum/run.h"
#include "core/f2/col_delta_anchor.h"
#include "core/f2/manifest/tail.h"
#include "core/range.h"

typedef struct FrontierPart
{
	int			pi;
	int			pj;
	bool		known;
	int64		best_val;
	int64		rank;
} FrontierPart;

typedef struct FrontierGran
{
	uint32		g;
	bool		known;
	int64		best_val;
	int64		rank;
} FrontierGran;

static inline bool
bound_excludes_val(const SiftF2Bound *b, int64 best_val)
{
	if (!b->active)
		return false;
	if (b->worst_null)
		return b->nulls_first;
	if (b->ties)
		return b->desc ? best_val < b->value : best_val > b->value;
	return b->desc ? best_val <= b->value : best_val >= b->value;
}

static bool
lead_int_of(const uint8 *packed, unsigned flags, int64 *v)
{
	SiftBound	b;
	int64		stored;

	if (!sift_bound_unpack(packed, &b) || sift_bound_comp(&b, 0, &stored) != SIFT_COMP_VALUE)
		return false;
	*v = (flags & SIFT_KEY_DESC) ? ~stored : stored;
	return true;
}

static bool
part_desc_bound(const SiftF2Rel *f, const SiftPartTailView *tv, const SiftPartDesc *d, bool lead_key, int time_slot, const SiftF2Bound *b, int64 *best_val)
{
	if (lead_key && !tv->has_col_delta)
	{
		int64		lo,
					hi;

		if (lead_int_of(d->key_lo, f->spec.sort_flags[0], &lo) && lead_int_of(d->key_hi, f->spec.sort_flags[0], &hi))
		{
			const int64 mn = Min(lo, hi),
						mx = Max(lo, hi);

			*best_val = b->desc ? mx : mn;
			return true;
		}
	}
	if (time_slot >= 0 && !b->nulls_first)
	{
		const uint16 dirty = time_slot == 0 ? SIFT_CDLA_DIRTY_TIME0 : SIFT_CDLA_DIRTY_TIME1;
		const uint16 has = time_slot == 0 ? SIFT_PART_FLAG_HAS_TIME0 : SIFT_PART_FLAG_HAS_TIME1;

		if ((!tv->has_col_delta || (tv->col_delta.flags & dirty) == 0) && (d->flags & has) != 0 && d->time_min[time_slot] <= d->time_max[time_slot])
		{
			*best_val = b->desc ? d->time_max[time_slot] : d->time_min[time_slot];
			return true;
		}
	}
	return false;
}

static bool
part_zone_bound(Relation rel, const SiftPartitionEntry *e, const SiftPartDesc *d, int bleaf, const SiftF2Bound *b, int64 *best_val)
{
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_scan_pin(rel, d, (uint32) e->part_id));
	const SiftZone *zones = sift_f2_pin_zones(rel, pin, bleaf);
	int			nexc = 0;
	const SiftVariantExcSummary *exc = sift_f2_pin_exc(rel, pin, &nexc);
	const uint32 ng = pin->part->hdr.ngranules;
	bool		ok = zones != NULL && ng > 0;
	int64		best = b->desc ? PG_INT64_MIN : PG_INT64_MAX;

	for (uint32 g = 0; ok && g < ng; g++)
	{
		const SiftZone *z = &zones[g];
		int64		zlo,
					zhi;

		if (sift_f2_exc_has(exc, nexc, g, bleaf) || !sift_f2_zone_ordered_range(z, &zlo, &zhi) || (b->nulls_first && z->nnull > 0))
			ok = false;
		else if (b->desc)
			best = Max(best, zhi);
		else
			best = Min(best, zlo);
	}
	sift_f2_pin_unhold(pin);
	if (ok)
		*best_val = best;
	return ok;
}

static int
frontier_part_cmp(const void *a, const void *b)
{
	const FrontierPart *x = a,
			   *y = b;

	if (x->known != y->known)
		return x->known ? 1 : -1;
	if (x->rank != y->rank)
		return x->rank < y->rank ? -1 : 1;
	if (x->pi != y->pi)
		return x->pi < y->pi ? -1 : 1;
	return (x->pj > y->pj) - (x->pj < y->pj);
}

static int
frontier_gran_cmp(const void *a, const void *b)
{
	const FrontierGran *x = a,
			   *y = b;

	if (x->known != y->known)
		return x->known ? 1 : -1;
	if (x->rank != y->rank)
		return x->rank < y->rank ? -1 : 1;
	return (x->g > y->g) - (x->g < y->g);
}

static void
note_pruned_granules(F2Scan *s, uint32 n)
{
	F2_STAT_ADD(zone_skipped, n);
	if (s->grans != NULL)
		s->grans->pruned_zone += n;
}

void
sift_f2_walk_units_frontier(Relation rel, F2Scan *s, const SiftPlanSnapshot *plan, Snapshot snap, const uint64 *staged, int nstaged, F2UnitFn fn, void *arg)
{
	const SiftF2Rel *f = sift_f2_rel(rel);
	const SiftF2Bound *b = s->bound;
	const int	bleaf = s->sink_leaves[s->bound_sink_leaf];
	const bool	lead_key = f->nkey > 0 && f->key_cols[0] == bleaf;
	const int	time_slot = f->spec.time_cols[0] == bleaf + 1 ? 0 : f->spec.time_cols[1] == bleaf + 1 ? 1 : -1;
	const uint8 *lo = s->keys.hull.has_lo ? s->keys.hull.lo : NULL,
			   *hi = s->keys.hull.has_hi ? s->keys.hull.hi : NULL;
	const SiftPendDelIndex *staged_px = sift_f2_staged_index(staged, nstaged);
	const SiftPartTailView *tails = plan->tails != NULL ? plan->tails : sift_plan_hydrate_tails(rel, &plan, s->cx);
	const int	first = sift_f2_first_reaching(plan, lo);
	int			total_parts = 0,
				ncands = 0;
	FrontierPart *cands;

	for (int i = first; i < plan->npartitions; i++)
	{
		if (!sift_manifest_overlaps(plan->partitions[i].key_lo, plan->partitions[i].key_hi, NULL, hi))
			break;
		total_parts += plan->partlists[i].nparts;
	}
	cands = total_parts > 0 ? palloc((Size) total_parts * sizeof(FrontierPart)) : NULL;
	for (int i = first; i < plan->npartitions; i++)
	{
		const SiftPartitionEntry *e = &plan->partitions[i];
		const SiftPlanPartList *list = &plan->partlists[i];
		const SiftPartTailView *tv = &tails[i];
		SiftF2TimeWin win;
		bool		in_window,
					slab_ok;

		CHECK_FOR_INTERRUPTS();
		if (!sift_manifest_overlaps(e->key_lo, e->key_hi, NULL, hi))
			break;
		if (!sift_f2_select_entry(e, tv, &s->keys, &s->time, &win))
			continue;
		in_window = sift_f2_entry_meets_time(e, &win);
		sift_f2_maint_note_parts(rel, e, 1, false);
		slab_ok = sift_f2_l0_bounds_wanted(tv, &s->keys, &s->time, sift_f2_spec_key_sig(&f->spec));
		if (!in_window && !slab_ok)
		{
			F2_STAT(partitions_time_skipped);
			F2_STAT_ADD(parts_time_skipped, list->nparts);
			continue;
		}
		if (slab_ok && sift_f2_slab_wanted(rel, s, e, tv))
		{
			SiftPendDelIndex *px = sift_f2_pending_index_head(rel, e->part_id, tv->pd_head, snap, staged_px);

			fn(s, rel, &(F2Unit) {e, NULL, px, tv, plan->manifest_version}, arg);
			if (px != NULL)
				sift_pdel_idx_release(px, staged_px);
		}
		for (int p = 0; p < list->nparts; p++)
		{
			const SiftPartDesc *d = &list->parts[p];
			int64		best_val = 0;
			bool		known;

			if (!sift_f2_part_wanted(s, tv, d))
				continue;
			if (!in_window || !sift_f2_part_meets_time(d, &win))
			{
				F2_STAT(parts_time_skipped);
				continue;
			}
			known = part_desc_bound(f, tv, d, lead_key, time_slot, b, &best_val);
			if (known && bound_excludes_val(b, best_val))
			{
				note_pruned_granules(s, d->ngranules);
				continue;
			}
			cands[ncands++] = (FrontierPart) {
				.pi = i,
				.pj = p,
				.known = known,
				.best_val = best_val,
				.rank = known ? (b->desc ? ~best_val : best_val) : PG_INT64_MIN
			};
		}
	}
	if (ncands > 1)
		for (int k = 0; k < ncands; k++)
		{
			const SiftPartitionEntry *e = &plan->partitions[cands[k].pi];
			const SiftPartTailView *tv = &tails[cands[k].pi];
			const SiftPartDesc *d = &plan->partlists[cands[k].pi].parts[cands[k].pj];
			int64		best_val = 0;

			if (!cands[k].known && !tv->has_col_delta && part_zone_bound(rel, e, d, bleaf, b, &best_val))
			{
				cands[k].known = true;
				cands[k].best_val = best_val;
				cands[k].rank = b->desc ? ~best_val : best_val;
			}
		}
	if (ncands > 1)
		qsort(cands, ncands, sizeof(FrontierPart), frontier_part_cmp);
	for (int k = 0; k < ncands; k++)
	{
		const SiftPartitionEntry *e = &plan->partitions[cands[k].pi];
		const SiftPartTailView *tv = &tails[cands[k].pi];
		const SiftPartDesc *d = &plan->partlists[cands[k].pi].parts[cands[k].pj];
		SiftPendDelIndex *px;

		CHECK_FOR_INTERRUPTS();
		if (cands[k].known && bound_excludes_val(b, cands[k].best_val))
		{
			for (int m = k; m < ncands; m++)
				note_pruned_granules(s, plan->partlists[cands[m].pi].parts[cands[m].pj].ngranules);
			break;
		}
		px = sift_f2_pending_index_head(rel, e->part_id, tv->pd_head, snap, staged_px);
		fn(s, rel, &(F2Unit) {e, d, px, tv, plan->manifest_version}, arg);
		if (px != NULL)
			sift_pdel_idx_release(px, staged_px);
	}
	if (cands != NULL)
		pfree(cands);
}

void
sift_f2_scan_pinned_frontier(Relation rel, F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, const PartPreds *pp, const SiftF2Spans *spans, int nspans, const SiftPendDelIndex *px, Snapshot snap)
{
	const SiftF2Bound *b = s->bound;
	const int	bleaf = s->sink_leaves[s->bound_sink_leaf];
	const SiftZone *bound_zones = sift_f2_pin_zones(rel, pin, bleaf);
	const SiftPointCands *pc = s->cands;
	uint32		total = 0,
				ng = 0;
	FrontierGran *cands;

	if (bound_zones == NULL)
	{
		for (int i = 0; i < nspans; i++)
			scan_span(rel, s, schema, pin, pp, spans->items[i][0], spans->items[i][1], px, snap);
		return;
	}
	for (int i = 0; i < nspans; i++)
		total += spans->items[i][1] - spans->items[i][0];
	if (total == 0)
		return;
	cands = palloc((Size) total * sizeof(FrontierGran));
	for (int i = 0; i < nspans; i++)
	{
		const uint32 lo = spans->items[i][0],
					hi = spans->items[i][1];

		for (uint32 g = pc != NULL ? sift_point_cands_next(pc, lo) : lo; g < hi; g = pc != NULL ? sift_point_cands_next(pc, g + 1) : g + 1)
		{
			const SiftZone *z = &bound_zones[g];
			const bool	has_exc = sift_f2_exc_has(pp->exc, pp->nexc, g, bleaf);
			int64		zlo,
						zhi;

			if (has_exc || !sift_f2_zone_ordered_range(z, &zlo, &zhi) || (b->nulls_first && z->nnull > 0))
				cands[ng++] = (FrontierGran) {.g = g,.known = false,.best_val = 0,.rank = PG_INT64_MIN};
			else
			{
				const int64 best_val = b->desc ? zhi : zlo;

				if (bound_excludes_val(b, best_val))
				{
					note_pruned_granules(s, 1);
					continue;
				}
				cands[ng++] = (FrontierGran) {.g = g,.known = true,.best_val = best_val,.rank = b->desc ? ~best_val : best_val};
			}
		}
	}
	if (ng > 1)
		qsort(cands, ng, sizeof(FrontierGran), frontier_gran_cmp);
	for (uint32 k = 0; k < ng; k++)
	{
		CHECK_FOR_INTERRUPTS();
		if (cands[k].known && bound_excludes_val(b, cands[k].best_val))
		{
			note_pruned_granules(s, ng - k);
			break;
		}
		scan_span(rel, s, schema, pin, pp, cands[k].g, cands[k].g + 1, px, snap);
	}
	pfree(cands);
}
