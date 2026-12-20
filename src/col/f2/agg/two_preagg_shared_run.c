/*
 * col/f2/agg/two_preagg_shared_run.c - shared cohort scan loop, hybrid-month coverage tracking, and cost gating.
 */
#include "postgres.h"

#include "catalog/pg_statistic.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "utils/date.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/syscache.h"

#include "col/f2/agg/preagg_cost_hdr.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/two_preagg_derived.h"
#include "col/f2/agg/two_preagg_shared_int.h"
#include "core/hash.h"
#include "core/horizon.h"
#include "core/memtrack.h"

static bool
arm_whole_done(const TwoSharedScan *sh, int i, uint64 gen)
{
	const uint32 *ht = sh->whole_ht[i];
	uint32		mask,
				at;

	if (sh->whole_n[i] == 0 || ht == NULL)
		return false;
	mask = sh->whole_hmask[i];
	at = (uint32) sift_fmix64(gen) & mask;
	while (ht[at] != 0)
	{
		if (sh->whole_gens[i][ht[at] - 1] == gen)
			return true;
		at = (at + 1) & mask;
	}
	return false;
}

static void
arm_whole_add(TwoSharedScan *sh, int i, uint64 gen)
{
	uint32		at;

	if (arm_whole_done(sh, i, gen))
		return;
	if (sh->whole_n[i] == sh->whole_cap[i])
	{
		const int	ncap = Max(sh->whole_cap[i] * 2, 8);

		sh->whole_gens[i] = sh->whole_gens[i] != NULL
			? repalloc_array(sh->whole_gens[i], uint64, ncap)
			: palloc_array(uint64, ncap);
		sh->whole_cap[i] = ncap;
	}
	if (sh->whole_ht[i] == NULL || (uint32) (sh->whole_n[i] + 1) * 2 > sh->whole_hmask[i] + 1)
	{
		const uint32 hcap = pg_nextpower2_32(Max((uint32) (sh->whole_n[i] + 1) * 4, 16u));
		uint32	   *ht = palloc0_array(uint32, hcap);
		const uint32 mask = hcap - 1;

		for (int k = 0; k < sh->whole_n[i]; k++)
		{
			uint32		pos = (uint32) sift_fmix64(sh->whole_gens[i][k]) & mask;

			while (ht[pos] != 0)
				pos = (pos + 1) & mask;
			ht[pos] = (uint32) (k + 1);
		}
		if (sh->whole_ht[i] != NULL)
			pfree(sh->whole_ht[i]);
		sh->whole_ht[i] = ht;
		sh->whole_hmask[i] = mask;
	}
	sh->whole_gens[i][sh->whole_n[i]] = gen;
	at = (uint32) sift_fmix64(gen) & sh->whole_hmask[i];
	while (sh->whole_ht[i][at] != 0)
		at = (at + 1) & sh->whole_hmask[i];
	sh->whole_ht[i][at] = (uint32) (++sh->whole_n[i]);
}

static void
cov_add(SiftTwoCoverage *cov, uint64 part_gen, uint32 granule, bool whole_granule, const SiftPreaggMonthPlan *mp)
{
	MemoryContext old;
	SiftTwoGranCov *e;
	uint32		pos;

	if (cov == NULL)
		return;
	old = MemoryContextSwitchTo(cov->cx);
	if (cov->nentries == cov->cap)
	{
		const int	ncap = Max(cov->cap * 2, 16);

		cov->entries = cov->entries != NULL
			? repalloc_array(cov->entries, SiftTwoGranCov, ncap)
			: palloc_array(SiftTwoGranCov, ncap);
		cov->cap = ncap;
	}
	if (cov->ht == NULL || (uint32) (cov->nentries + 1) * 2 > cov->hmask + 1)
	{
		const uint32 hcap = pg_nextpower2_32(Max((uint32) (cov->nentries + 1) * 4, 16u));
		uint32	   *ht = palloc0_array(uint32, hcap);
		const uint32 mask = hcap - 1;

		for (int k = 0; k < cov->nentries; k++)
		{
			uint32		p = sift_two_cov_hash(cov->entries[k].part_gen, cov->entries[k].granule) & mask;

			while (ht[p] != 0)
				p = (p + 1) & mask;
			ht[p] = (uint32) (k + 1);
		}
		if (cov->ht != NULL)
			pfree(cov->ht);
		cov->ht = ht;
		cov->hmask = mask;
	}
	e = &cov->entries[cov->nentries];
	*e = (SiftTwoGranCov) {.part_gen = part_gen,.granule = granule,.whole_granule = whole_granule};
	if (!whole_granule && mp != NULL && mp->nmonths > 0)
	{
		e->nmonths = (uint32) mp->nmonths;
		e->day_lo = palloc_array(int32, mp->nmonths);
		e->day_hi = palloc_array(int32, mp->nmonths);
		for (int m = 0; m < mp->nmonths; m++)
		{
			e->day_lo[m] = sift_pag_month_first_day(mp->months[m]);
			e->day_hi[m] = sift_pag_month_first_day(mp->months[m] + 1) - 1;
		}
		if (cov->date_leaf < 0)
			cov->date_leaf = mp->date_leaf;
	}
	pos = sift_two_cov_hash(part_gen, granule) & cov->hmask;
	while (cov->ht[pos] != 0)
		pos = (pos + 1) & cov->hmask;
	cov->ht[pos] = (uint32) (++cov->nentries);
	MemoryContextSwitchTo(old);
}

static bool
month_plans_equal(const TwoPreaggCtx *a, const TwoPreaggCtx *b)
{
	if (a->gran_partial != b->gran_partial)
		return false;
	if (!a->gran_partial)
		return true;
	if (a->mplan.date_leaf != b->mplan.date_leaf || a->mplan.nmonths != b->mplan.nmonths)
		return false;
	return memcmp(a->mplan.months, b->mplan.months, (Size) a->mplan.nmonths * sizeof(int32)) == 0;
}

static bool
shared_disable_deferred(TwoSharedScan *sh, bool any_partial)
{
	sh->deferred_stream = false;
	for (int k = 0; k < sh->narms; k++)
		sh->ctxs[k].allow_partial_month = false;
	if (any_partial || (sh->cov != NULL && sh->cov->any_uncovered))
	{
		sh->bailed_all = true;
		return false;
	}
	return true;
}

static bool
shared_try_whole_part(void *arg, const SiftF2GranOffer *o)
{
	TwoSharedScan *sh = arg;
	bool		all_ok = true;
	int			first_ok = -1;
	bool		same_cov = true;
	bool		any_partial = false;

	if (sh->bailed_all)
		return false;
	two_preagg_shared_reset_cache(sh);
	for (int i = 0; i < sh->narms; i++)
	{
		if (!sh->active[i])
			continue;
		if (two_preagg_try_granule(&sh->ctxs[i], o))
		{
			if (first_ok < 0)
				first_ok = i;
			else if (!month_plans_equal(&sh->ctxs[first_ok], &sh->ctxs[i]))
				same_cov = false;
			any_partial |= sh->ctxs[i].gran_partial;
			arm_whole_add(sh, i, o->desc->part_gen);
		}
		else
		{
			all_ok = false;
			if (sh->cov != NULL && sh->allow_bail_all && sh->ctxs[i].gran_data_rejected &&
				!sh->cov->any_covered)
			{
				sh->bailed_all = true;
				return false;
			}
		}
	}
	two_preagg_shared_flush_all(sh);
	if (sh->deferred_stream && first_ok >= 0)
	{
		if (all_ok && same_cov)
		{
			const bool	whole = !sh->ctxs[first_ok].gran_partial;

			cov_add(sh->cov, o->desc->part_gen, UINT32_MAX, whole,
					whole ? NULL : &sh->ctxs[first_ok].mplan);
			sh->cov->any_covered = true;
			if (!whole)
				sh->cov->any_uncovered = true;
		}
		else if (!shared_disable_deferred(sh, any_partial))
			return false;
	}
	return all_ok;
}

static bool
shared_try_granule(void *arg, const SiftF2GranOffer *o)
{
	TwoSharedScan *sh = arg;
	bool		lead_ok = false;
	int			n_active = 0,
				n_ok = 0,
				first_ok = -1;
	bool		same_cov = true;
	bool		any_partial = false;

	two_preagg_shared_reset_cache(sh);
	for (int i = 0; i < sh->narms; i++)
	{
		bool		ok;

		if (!sh->active[i])
			continue;
		n_active++;
		if (arm_whole_done(sh, i, o->desc->part_gen))
		{
			sh->ctxs[i].gran_partial = false;
			ok = true;
		}
		else
			ok = two_preagg_try_granule(&sh->ctxs[i], o);
		if (ok)
		{
			n_ok++;
			if (first_ok < 0)
				first_ok = i;
			else if (!month_plans_equal(&sh->ctxs[first_ok], &sh->ctxs[i]))
				same_cov = false;
			any_partial |= sh->ctxs[i].gran_partial;
		}
		else if (sh->cov != NULL && sh->allow_bail_all && sh->ctxs[i].gran_data_rejected &&
				 !sh->cov->any_covered)
		{
			sh->bailed_all = true;
			return false;
		}
		if (i == sh->lead_idx)
			lead_ok = ok;
		else if (ok)
			two_preagg_gran_set_add(sh->served[i], o);
		else
			sh->missed[i] = true;
	}
	if (sh->deferred_stream)
	{
		if (n_ok == 0)
		{
			sh->cov->any_uncovered = true;
			return true;
		}
		if (n_ok == n_active && same_cov)
		{
			const bool	whole = !sh->ctxs[first_ok].gran_partial;

			cov_add(sh->cov, o->desc->part_gen, o->g, whole,
					whole ? NULL : &sh->ctxs[first_ok].mplan);
			sh->cov->any_covered = true;
			if (!whole)
				sh->cov->any_uncovered = true;
			return true;
		}
		if (!shared_disable_deferred(sh, any_partial))
			return false;
	}
	return lead_ok;
}

typedef struct SharedProbeArg
{
	TwoSharedScan *sh;
	SiftTwoSharedArm *arms;
} SharedProbeArg;

static void
shared_probe_granule_cb(void *arg, const SiftF2GranOffer *o)
{
	SharedProbeArg *pa = arg;
	TwoSharedScan *sh = pa->sh;
	SiftTwoSharedArm *arms = pa->arms;
	const bool	no_emb = o->desc->level > 0 ||
		(o->rel->rd_rel->relkind == RELKIND_INDEX && !sift_f2_rel(o->rel)->spec.preagg);
	bool		any_bailed = false;
	bool		any_data_bail = false;

	for (int i = 0; i < sh->narms; i++)
	{
		TwoPreaggCtx *ctx = &sh->ctxs[i];

		two_preagg_probe_one(ctx, o, no_emb);
		if (arms[i].allow_bail && ctx->permanent_no_cube)
		{
			arms[i].bailed = true;
			sh->active[i] = false;
			any_bailed = true;
			if (ctx->gran_data_rejected)
				any_data_bail = true;
		}
	}
	if (any_bailed)
		shared_disable_deferred(sh, false);
	if (any_data_bail && sh->cov != NULL)
	{
		for (int i = 0; i < sh->narms; i++)
			if (arms[i].allow_bail)
			{
				arms[i].bailed = true;
				sh->active[i] = false;
			}
	}
	for (int i = 0; i < sh->narms; i++)
		if (arms[i].bailed && sh->ctxs[i].ext != NULL && sh->ctxs[i].ext->pair_ok_grans != NULL)
			for (int j = 0; j < sh->narms; j++)
				if (sh->ctxs[j].ext != NULL && sh->ctxs[j].ext->pair_check_grans == sh->ctxs[i].ext->pair_ok_grans)
				{
					arms[j].bailed = true;
					sh->active[j] = false;
				}
	sh->lead_idx = -1;
	for (int i = 0; i < sh->narms; i++)
		if (sh->active[i])
		{
			sh->lead_idx = i;
			break;
		}
}

/* The units of the stream model of a shared rollup (shared_rollup_worth_stored): one is about 0.4 ms of CPU */
#define TWO_STREAM_BASE_PAGE_COST 0.4
#define TWO_STREAM_ROW_COST 0.011
#define TWO_STORED_WORK_COST 0.000192

typedef struct StoredStats
{
	const SiftPreaggStored *st;
	PreaggCubeStatsCache cubes;
	double		parts;
} StoredStats;

static bool
stored_stats(const SiftPreaggStored *st, StoredStats *out)
{
	const bool	guarded = sift_horizon_read_guard(st->index);
	SiftPreaggCostSynopsis syn;
	bool		has_syn = false;
	const SiftColMetaPageData meta = sift_preagg_cost_synopsis_read_meta(st->index, &syn, &has_syn);
	SiftDerivedLinkHeader header;

	*out = (StoredStats) {.st = st};
	(void) sift_agg_preagg_cached_header(st->index, &meta, has_syn ? &syn : NULL, &header, &out->cubes);
	sift_horizon_read_unguard(st->index, guarded);
	if (!out->cubes.valid || out->cubes.sample_part_bytes == 0)
		return false;
	out->parts = Max((double) header.total_derived_bytes / (double) out->cubes.sample_part_bytes, 1.0);
	return true;
}

/* Can the arm read the summary: not refused when it was opened, nor pruned by the calendar of the window */
static bool
arm_reads_stored(const TwoPreaggCtx *ctx, const SiftPreaggStored *st, int idx)
{
	return !st->rejected && (idx >= 64 || !((ctx->stored_rejected_mask >> idx) & 1));
}

/* The share of a summary the window reads: the months it holds whole of a whole-part summary, every granule it selects of a granule one */
static double
stored_share(const SiftPreaggStored *st, double month_share)
{
	return st->granularity == SIFT_PREAGG_PART ? month_share : 1.0;
}

/*
 * The cells an arm decodes from the summary it reads cheapest, pages and cells together: the cheapest cube holding the group
 * keys of the arm, a month cube of the months a whole-part summary holds whole or the cube of each granule of a granule
 * summary, whose granules the window selects as it selects the granules a stream reads. Sets *read to that summary, NULL
 * when none serves.
 */
static double
arm_decode_work(const TwoPreaggCtx *ctx, const StoredStats *stats, int nstats, double star_sel, double month_share,
				const SiftPreaggStored **read)
{
	const int	elem_dims = pg_popcount64(ctx->plan->inner_elem_dims);
	double		work = -1.0,
				best = -1.0;
	int			idx = 0;

	*read = NULL;

	foreach_ptr(SiftPreaggStored, st, ctx->stored)
	{
		for (int s = 0; s < nstats; s++)
		{
			if (stats[s].st != st || !arm_reads_stored(ctx, st, idx))
				continue;
			for (int k = 0; k < stats[s].cubes.ncubes && k < st->plan_layout.ncubes; k++)
			{
				const SiftPreaggCubeDesc *cd = &st->plan_layout.cube[k];
				const SiftPreaggCubeRead r = {
					.cells = stats[s].cubes.cube_cells[k] * stats[s].parts * stored_share(st, month_share),
					.blocks = stats[s].cubes.soa_blocks[k],
					.lead_keys = stats[s].cubes.lead_keys[k],
					.lead_sel = cd->ndims > 0 && cd->dim_kind[0] == SIFT_PDIM_INT64 ? star_sel : 1.0
				};
				const double w = sift_preagg_cube_decode_work(cd, cd->ndistinct > 0, &r);
				const double total = sift_preagg_stored_read_work(st->nblocks * stored_share(st, month_share), w);

				if ((st->granularity == SIFT_PREAGG_GRANULE || two_preagg_cube_has_month(cd)) &&
					cd->ndims - st->index->rd_index->indnatts == elem_dims && (best < 0.0 || total < best))
				{
					best = total;
					work = w;
					*read = st;
				}
			}
		}
		idx++;
	}
	return work;
}

/* The day of a date or timestamp datum; false for any other type */
static bool
datum_day(Oid type, Datum value, double *day)
{
	if (type == DATEOID)
		*day = (double) DatumGetDateADT(value);
	else if (type == TIMESTAMPOID || type == TIMESTAMPTZOID)
		*day = floor((double) DatumGetTimestamp(value) / (double) USECS_PER_DAY);
	else
		return false;
	return true;
}

/* The days the rows span on the range column of the window, from the bounds of its histogram; 0 when unknown */
static double
range_span_days(const TwoPreaggCtx *ctx, Relation heap)
{
	const SiftAggXDim *xd = &ctx->u->x->dim[ctx->range_dim];
	AttStatsSlot slot;
	double		lo,
				hi,
				days = 0.0;
	HeapTuple	tp;

	if (xd->nkeys != 1 || xd->fsrc[0] != SAGG_SRC_ATTR)
		return 0.0;
	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(heap)), Int16GetDatum(xd->fatt[0]),
						 BoolGetDatum(false));
	if (!HeapTupleIsValid(tp))
		return 0.0;
	if (get_attstatsslot(&slot, tp, STATISTIC_KIND_HISTOGRAM, InvalidOid, ATTSTATSSLOT_VALUES))
	{
		if (slot.nvalues >= 2 && datum_day(slot.valuetype, slot.values[0], &lo) &&
			datum_day(slot.valuetype, slot.values[slot.nvalues - 1], &hi))
			days = hi - lo + 1.0;
		free_attstatsslot(&slot);
	}
	ReleaseSysCache(tp);
	return days;
}

static double
rollup_star_sel(const TwoPreaggCtx *ctx, Relation heap, double base_rows)
{
	const UnRun *lead = ctx->u;
	const SiftAggExt *x = lead->x;
	double		star_sel = 1.0;

	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];
		const SiftStarDim *dim = lead->pipe->dim[d];
		HeapTuple	tp;

		if (d == ctx->range_dim || sift_star_keeps_fact(xd->mode) ||
			xd->nkeys != 1 || xd->fsrc[0] != SAGG_SRC_ATTR || dim == NULL || dim->nrng > 0)
			continue;
		tp = SearchSysCache3(STATRELATTINH,
							 ObjectIdGetDatum(RelationGetRelid(heap)),
							 Int16GetDatum(xd->fatt[0]),
							 BoolGetDatum(false));
		if (HeapTupleIsValid(tp))
		{
			const float4 sd = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
			const double ndv = sd > 0.0f ? (double) sd : (sd < 0.0f ? -(double) sd * base_rows : 0.0);

			if (ndv > 0.0)
				star_sel = Min(star_sel, Min(1.0, (double) dim->nrows / ndv));
			ReleaseSysCache(tp);
		}
	}
	return star_sel;
}

/*
 * Price the stored read of a shared rollup against one selective raw stream before opening any stored payload, in units of
 * the stream model. The stream reads the unpruned base pages and folds only the surviving rows. The stored read reads once
 * the pages of the summaries its arms answer from and each arm decodes the cells of the selected entities in the cheapest cube
 * holding its group keys: of a whole-part summary the share of the months the window holds whole among the days its rows span,
 * of a granule summary the granules the window selects as it selects those of the stream. A hybrid read
 * streams the days outside the whole calendar months beside the month cubes, and an arm no summary serves streams them all.
 * One unit is about 0.4 ms of CPU.
 */
static bool
shared_rollup_worth_stored(const TwoSharedScan *sh, Relation heap, Relation index)
{
	const TwoPreaggCtx *ctx = &sh->ctxs[0];
	const UnRun *lead = ctx->u;
	double		base_rows,
				star_sel,
				stream_cost,
				stored_cost,
				full_days,
				window_days,
				span_days,
				month_share = 1.0,
				pages = 0.0,
				decode_work = 0.0,
				streamed = 0.0;
	StoredStats *stats;
	const SiftPreaggStored **read = palloc_array(const SiftPreaggStored *, sh->narms);
	bool		any_part = false;
	int			nstats = 0,
				cap = 0;

	if (sift_agg_force || sh->cov == NULL || !sh->allow_bail_all ||
		ctx->stored == NIL || lead->star == NULL || lead->pipe == NULL || lead->x == NULL)
		return true;
	for (int i = 0; i < sh->narms; i++)
		cap += list_length(sh->ctxs[i].stored);
	stats = palloc_array(StoredStats, cap);
	for (int i = 0; i < sh->narms; i++)
	{
		int			idx = 0;

		foreach_ptr(SiftPreaggStored, st, sh->ctxs[i].stored)
		{
			bool		seen = false;

			for (int s = 0; s < nstats && !seen; s++)
				seen = stats[s].st == st;
			if (!seen && arm_reads_stored(&sh->ctxs[i], st, idx))
			{
				if (!stored_stats(st, &stats[nstats]))
					return true;
				nstats++;
			}
			idx++;
		}
	}
	base_rows = Max((double) heap->rd_rel->reltuples, 1.0);
	star_sel = rollup_star_sel(ctx, heap, base_rows);
	window_days = two_preagg_window_days(ctx, &full_days);
	span_days = ctx->range_dim >= 0 ? range_span_days(ctx, heap) : 0.0;
	if (span_days > 0.0)
		month_share = Min(full_days / span_days, 1.0);
	for (int i = 0; i < sh->narms; i++)
	{
		const double w = arm_decode_work(&sh->ctxs[i], stats, nstats, star_sel, month_share, &read[i]);

		if (read[i] == NULL)
			streamed = 1.0;
		else
		{
			decode_work += w;
			pages += read[i]->nblocks * stored_share(read[i], month_share);
			if (read[i]->granularity == SIFT_PREAGG_PART)
				any_part = true;
		}
	}
	/* A granule-only arm whose stream cost is fully covered never pays a deferred-stream fraction. */
	if (sh->deferred_stream && any_part && window_days > 0.0)
		streamed = Max(streamed, 1.0 - full_days / window_days);
	stream_cost = Max((double) RelationGetNumberOfBlocks(index), 1.0) * (0.08 + 0.92 * star_sel) * TWO_STREAM_BASE_PAGE_COST +
		star_sel * base_rows * TWO_STREAM_ROW_COST;
	stored_cost = sift_preagg_stored_read_work(pages, decode_work) * TWO_STORED_WORK_COST + streamed * stream_cost;
	SIFT_PREAGG_RSTAT(rollup_priced);
	SIFT_PREAGG_RSTAT_ADD(rollup_priced_pages, (uint64) rint(pages));
	return stored_cost <= stream_cost;
}

static void
shared_probe_cohort(TwoSharedScan *sh, SiftTwoSharedArm *arms, Snapshot snap)
{
	const UnRun *lead = sh->ctxs[0].u;
	bool		any_bail = false;
	SharedProbeArg pa = {.sh = sh,.arms = arms};

	for (int i = 0; i < sh->narms; i++)
	{
		sh->active[i] = true;
		any_bail |= arms[i].allow_bail;
	}
	sh->lead_idx = 0;
	if (!any_bail)
		return;
	sift_preagg_probe_first_granule(lead->vet.heap, lead->host, snap, shared_probe_granule_cb, &pa);
}

bool
sift_agg_unnest_two_level_multi(SiftTwoSharedArm *arms, int narms,
								Relation heap, Relation index, ScanKey keys, int nkeys,
								Snapshot snap, const struct SiftScopeRouter *router)
{
	UnRun	   *runs;
	TwoPreaggCtx *ctxs;
	TwoSharedScan sh = {0};
	volatile int n_init = 0;
	List	   *volatile cohort_stored = NIL;
	bool		ok = true;
	MemoryContext caller_cx = CurrentMemoryContext;
	MemoryContext sh_cx;

	if (narms < 1)
		return false;
	sh_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two shared");
	runs = MemoryContextAllocAligned(sh_cx, (Size) narms * sizeof(UnRun), _Alignof(UnRun), MCXT_ALLOC_ZERO);
	ctxs = MemoryContextAllocAligned(sh_cx, (Size) narms * sizeof(TwoPreaggCtx), _Alignof(TwoPreaggCtx), MCXT_ALLOC_ZERO);
	sh.ctxs = ctxs;
	sh.narms = narms;
	sh.active = palloc0_array(bool, narms);
	sh.missed = palloc0_array(bool, narms);
	sh.served = palloc0_array(struct TwoGranSet *, narms);
	sh.whole_gens = palloc0_array(uint64 *, narms);
	sh.whole_n = palloc0_array(int, narms);
	sh.whole_cap = palloc0_array(int, narms);
	sh.whole_ht = palloc0_array(uint32 *, narms);
	sh.whole_hmask = palloc0_array(uint32, narms);
	sh.cache_cx = sift_mem_allocset_create(sh_cx, "sift agg two shared payload");
	sh.span_cx = sift_mem_allocset_create(sh_cx, "sift agg two shared spans");
	sh.part_cx = sift_mem_allocset_create(sh_cx, "sift agg two shared parts");
	sh.cov = arms[0].cov;
	sh.deferred_stream = false;
	sh.allow_bail_all = true;
	for (int i = 0; i < narms; i++)
		sh.allow_bail_all &= arms[i].allow_bail;
	for (int i = 0; i < narms; i++)
		sh.served[i] = two_preagg_gran_set_new(sh_cx);

	PG_TRY();
	{
		const List **vetos = MemoryContextAlloc(sh_cx, (Size) narms * sizeof(*vetos));

		for (int i = 0; i < narms; i++)
			vetos[i] = arms[i].inner_spec->derived_list_veto;
		MemoryContextSwitchTo(sh_cx);
		cohort_stored = sift_preagg_stored_open_shared(heap, index != NULL ? index : heap,
													   arms[0].inner_spec->fact_quals,
													   arms[0].inner_spec->ext != NULL ? arms[0].inner_spec->ext->elem.group_leaf : -1,
													   vetos, narms);
		MemoryContextSwitchTo(caller_cx);
		for (int i = 0; i < narms; i++)
		{
			const SiftTwoExtPlan *ext = ((const SiftTwoExtPlan *) arms[i].plan)->magic == SIFT_TWO_EXT_MAGIC
				? (const SiftTwoExtPlan *) arms[i].plan : NULL;

			arms[i].used_fallback = false;
			arms[i].needs_stream = false;
			arms[i].handled = false;
			arms[i].bailed = false;
			if (!two_preagg_ctx_init(&ctxs[i], &runs[i], arms[i].outer_spec, arms[i].outer_group,
									 arms[i].plan, ext, arms[i].inner_spec, arms[i].inner_group,
									 heap, index, keys, nkeys, snap, router, arms[i].stats, arms[i].star,
									 cohort_stored, &sh))
			{
				ok = false;
				break;
			}
			ctxs[i].allow_partial_month = false;
			n_init = i + 1;
		}
		if (ok)
		{
			bool		any_viable = false;

			for (int i = 0; i < narms; i++)
			{
				ctxs[i].allow_partial_month = arms[i].allow_partial;
				if (!two_preagg_prune_stored_static(&ctxs[i], index) && arms[i].allow_bail)
					arms[i].bailed = true;
				else
					any_viable = true;
			}
			if (!any_viable)
				ok = false;
			else if (sh.cov != NULL)
			{
				for (int i = 0; i < narms; i++)
					if (!arms[i].bailed && two_preagg_ctx_needs_hybrid_month(&ctxs[i]))
					{
						sh.deferred_stream = true;
						break;
					}
			}
			for (int i = 0; i < narms; i++)
				ctxs[i].allow_partial_month = sh.deferred_stream && arms[i].allow_partial;
		}
		/* a lone arm only joins a cohort for the hybrid; its own runner serves the rest */
		if (ok && narms == 1 && !sh.deferred_stream)
			ok = false;
		if (ok && !shared_rollup_worth_stored(&sh, heap, index))
		{
			for (int i = 0; i < narms; i++)
				arms[i].bailed = true;
			ok = false;
		}
		if (ok)
			shared_probe_cohort(&sh, arms, snap);
		if (ok && sh.lead_idx < 0)
			ok = false;
		if (ok)
		{
			UnRun	   *lead = ctxs[sh.lead_idx].u;
			const SiftF2ExtBatch *b;
			SiftF2PullSpec lead_ps;
			TwoSlabArmMap *smap = MemoryContextAllocZero(sh_cx, (Size) narms * sizeof(TwoSlabArmMap));
			bool	   *slab_shared = MemoryContextAllocZero(sh_cx, (Size) narms * sizeof(bool));

			List	   *active_stored = NIL;

			for (int i = 0; i < narms; i++)
				if (sh.active[i])
				{
					ctxs[i].progress = (TwoPullProgress) {.grans0 = ctxs[i].u->stats->grans_preagg};
					foreach_ptr(SiftPreaggStored, s, ctxs[i].stored)
						active_stored = list_append_unique_ptr(active_stored, s);
				}
			if (active_stored != NIL &&
				(lead->star == NULL || (ctxs[sh.lead_idx].ext != NULL && ctxs[sh.lead_idx].ext->dead_left_dim < 0)))
				lead->ps.plan = sift_preagg_cover_parts(lead->vet.heap, lead->host, snap, lead->ps.router, active_stored,
														&lead->ps.skip_gens, &lead->ps.nskip_gens,
														shared_try_whole_part, &sh);
			if (sh.bailed_all)
			{
				for (int i = 0; i < narms; i++)
					arms[i].bailed = true;
				ok = false;
			}
			else
			{
				lead->ps.gran_sink = shared_try_granule;
				lead->ps.gran_flush = two_preagg_shared_flush_all;
				lead->ps.gran_arg = &sh;
				lead->ps.gran_bail = sh.cov != NULL && sh.allow_bail_all ? &sh.bailed_all : NULL;
				lead_ps = lead->ps;
				two_preagg_prepare_slab_fanout(sh.ctxs, sh.active, sh.narms, sh.lead_idx, sh_cx, &lead_ps, smap, slab_shared);
				SIFT_PREAGG_RSTAT(source_traversals);
				lead->pull = sift_f2_pull_begin(lead->host, snap, &lead_ps);
				while ((b = sift_f2_pull_next(lead->pull)) != NULL)
				{
					two_preagg_batch_flush(&ctxs[sh.lead_idx]);
					if (two_preagg_shared_can_bail(ctxs, sh.active, arms, narms, sh.lead_idx,
												   b->part != NULL && sh.cov != NULL && sh.allow_bail_all))
					{
						sift_f2_unnest_pull_end(lead);
						for (int i = 0; i < narms; i++)
							if (sh.active[i] && arms[i].allow_bail)
								arms[i].bailed = true;
						ok = false;
						break;
					}
					if (!arms[sh.lead_idx].used_fallback && lead->star != NULL)
					{
						sift_agg_star_open_raw(lead->star);
						sift_agg_star_attach(lead->star, lead->pipe);
					}
					ctxs[sh.lead_idx].progress.used_fallback = true;
					arms[sh.lead_idx].used_fallback = true;
					sift_f2_unnest_batch(lead, b);
					if (b->part == NULL)
						two_preagg_fanout_slab_batch(sh.ctxs, sh.narms, sh.lead_idx, arms, smap, slab_shared, b);
				}
				if (ok && sh.bailed_all)
				{
					sift_f2_unnest_pull_end(lead);
					for (int i = 0; i < narms; i++)
						arms[i].bailed = true;
					ok = false;
				}
			}
			if (ok)
			{
				two_preagg_shared_flush_all(&sh);
				sift_f2_unnest_pull_end(lead);
				if (sh.deferred_stream)
				{
					if (!sh.cov->any_covered && sh.cov->any_uncovered)
					{
						for (int i = 0; i < narms; i++)
							if (sh.active[i] && arms[i].allow_bail)
								arms[i].bailed = true;
						ok = false;
					}
					else
					{
						for (int i = 0; i < narms; i++)
							if (sh.active[i])
							{
								arms[i].handled = true;
								arms[i].needs_stream = sh.cov->any_uncovered;
							}
					}
				}
				else
					arms[sh.lead_idx].handled = true;
			}

			for (int i = 0; ok && !sh.deferred_stream && i < narms; i++)
			{
				if (!sh.active[i] || i == sh.lead_idx)
					continue;
				if (sh.missed[i])
				{
					UnRun	   *u = ctxs[i].u;

					u->ps.skip_gens = sh.whole_gens[i];
					u->ps.nskip_gens = sh.whole_n[i];
					u->ps.plan = sh.whole_n[i] > 0 ? lead->ps.plan : NULL;
					u->ps.gran_sink = two_preagg_gran_set_skip;
					u->ps.gran_flush = NULL;
					u->ps.gran_arg = sh.served[i];
					u->ps.skip_slabs = slab_shared[i];
					u->pull = sift_f2_pull_begin(u->host, snap, &u->ps);
					while ((b = sift_f2_pull_next(u->pull)) != NULL)
					{
						if (!arms[i].used_fallback && u->star != NULL)
						{
							sift_agg_star_open_raw(u->star);
							sift_agg_star_attach(u->star, u->pipe);
						}
						arms[i].used_fallback = true;
						sift_f2_unnest_batch(u, b);
					}
					sift_f2_unnest_pull_end(u);
				}
				arms[i].handled = true;
			}
		}
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(caller_cx);
		for (int i = n_init - 1; i >= 0; i--)
			two_preagg_ctx_finish(&ctxs[i]);
		for (int i = sh.npart_cache - 1; i >= 0; i--)
			if (sh.part_cache[i].derived != NULL)
			{
				sift_derived_list_unlock(sh.part_cache[i].derived);
				sift_derived_list_close(sh.part_cache[i].derived);
			}
		sift_derived_list_close_mvcc_cache(sh.mvcc_cache);
		sift_preagg_stored_close_list(cohort_stored);
		MemoryContextDelete(sh_cx);
	}
	PG_END_TRY();
	return ok;
}
