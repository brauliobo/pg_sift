/*
 * col/f2/agg/two_preagg_shared_run.c - shared cohort scan loop, hybrid-month coverage tracking, and cost gating.
 */
#include "postgres.h"

#include "access/relation.h"
#include "catalog/pg_statistic.h"
#include "nodes/nodeFuncs.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "utils/date.h"
#include "utils/datetime.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/syscache.h"

#include "agg/cost/derived_preagg.h"
#include "col/f2/agg/preagg_cost_hdr.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/two_preagg_derived.h"
#include "col/f2/agg/two_preagg_shared_int.h"
#include "core/hash.h"
#include "core/horizon.h"
#include "core/memtrack.h"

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
	bool		any_data_rej = false;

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
			two_preagg_shared_arm_whole_add(sh, i, o->desc->part_gen);
		}
		else
		{
			all_ok = false;
			if (sh->ctxs[i].gran_data_rejected)
				any_data_rej = true;
		}
	}
	if (any_data_rej && sh->cov != NULL && sh->allow_bail_all && !sh->cov->any_covered)
	{
		if (first_ok < 0)
		{
			sh->bailed_all = true;
			return false;
		}
		all_ok = true;
		for (int i = 0; i < sh->narms; i++)
		{
			if (!sh->active[i])
				continue;
			if (sh->ctxs[i].gran_data_rejected)
			{
				sh->arm_bailed[i] = true;
				sh->active[i] = false;
			}
		}
		sh->lead_idx = first_ok;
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
	bool		any_data_rej = false;

	two_preagg_shared_reset_cache(sh);
	for (int i = 0; i < sh->narms; i++)
	{
		bool		ok;

		if (!sh->active[i])
			continue;
		n_active++;
		if (two_preagg_shared_arm_whole_done(sh, i, o->desc->part_gen))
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
		else if (sh->ctxs[i].gran_data_rejected)
			any_data_rej = true;
		if (i == sh->lead_idx)
			lead_ok = ok;
		else if (ok)
			two_preagg_gran_set_add(sh->served[i], o);
		else
			sh->missed[i] = true;
	}
	if (any_data_rej && sh->cov != NULL && sh->allow_bail_all && !sh->cov->any_covered)
	{
		if (n_ok == 0)
		{
			sh->bailed_all = true;
			return false;
		}
		for (int i = 0; i < sh->narms; i++)
		{
			if (!sh->active[i])
				continue;
			if (sh->ctxs[i].gran_data_rejected ||
				(i == sh->lead_idx ? !lead_ok : sh->missed[i]))
			{
				sh->arm_bailed[i] = true;
				sh->active[i] = false;
				sh->missed[i] = false;
				n_active--;
			}
		}
		if (sh->arm_bailed[sh->lead_idx])
		{
			sh->lead_idx = first_ok;
			lead_ok = true;
		}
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

	for (int i = 0; i < sh->narms; i++)
	{
		TwoPreaggCtx *ctx = &sh->ctxs[i];

		two_preagg_probe_one(ctx, o, no_emb);
		if (arms[i].allow_bail && ctx->permanent_no_cube)
		{
			arms[i].bailed = true;
			sh->active[i] = false;
			any_bailed = true;
		}
	}
	if (any_bailed)
		shared_disable_deferred(sh, false);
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

/* The units of the stream model of a shared rollup: one is about 0.4 ms of CPU */
#define TWO_STREAM_BASE_PAGE_COST 0.4
#define TWO_STREAM_ROW_COST 0.011
#define TWO_STORED_WORK_COST 0.000192

extern bool sift_f2_preagg_cohort_worth_stored(const SiftAggSpec *const *specs, int nspecs, double star_sel, double dead_probe_cost);

static bool
seen_oid_add(Oid *seen, int *nseen, int max_seen, Oid oid)
{
	for (int s = 0; s < *nseen; s++)
		if (seen[s] == oid)
			return false;
	if (*nseen < max_seen)
		seen[(*nseen)++] = oid;
	return true;
}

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

static double
whole_month_days(double lo_day, double hi_day)
{
	int			y,
				m,
				d;
	int			ms,
				me;

	if (hi_day < lo_day)
		return 0.0;
	j2date((int) lo_day + POSTGRES_EPOCH_JDATE, &y, &m, &d);
	if (d > 1)
	{
		if (++m > 12)
		{
			m = 1;
			y++;
		}
	}
	ms = date2j(y, m, 1) - POSTGRES_EPOCH_JDATE;
	j2date((int) hi_day + 1 + POSTGRES_EPOCH_JDATE, &y, &m, &d);
	me = date2j(y, m, 1) - POSTGRES_EPOCH_JDATE;
	return me > ms ? (double) (me - ms) : 0.0;
}

static double
hist_span_days(Oid heap_oid, AttrNumber attno)
{
	AttStatsSlot slot;
	double		lo,
				hi,
				days = 0.0;
	HeapTuple	tp;

	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(heap_oid), Int16GetDatum(attno), BoolGetDatum(false));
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

static bool
bounds_date_range(const SiftAggInput *in, const SiftAggBound *bounds, int nb,
				  double *lo, double *hi, AttrNumber *att)
{
	for (int s = 0; s < in->ncols; s++)
	{
		bool		has_lo = false,
					has_hi = false;
		double		l = 0.0,
					h = 0.0,
					v;
		Oid			typid = in->col[s].typid;

		for (int i = 0; i < nb; i++)
		{
			const SiftAggBound *b = &bounds[i];

			if (b->isnull || b->slot != s)
				continue;
			if (b->has_lo && datum_day(typid, Int64GetDatum(b->lo), &v))
			{
				l = has_lo ? Max(l, v) : v;
				has_lo = true;
			}
			if (b->has_hi && datum_day(typid, Int64GetDatum(b->hi), &v))
			{
				h = has_hi ? Min(h, v) : v;
				has_hi = true;
			}
		}
		if (has_lo && has_hi && h >= l)
		{
			*lo = l;
			*hi = h;
			*att = in->col[s].attno;
			return true;
		}
	}
	return false;
}

static bool
qual_range_days_via_bounds(Relation heap, Relation index, const List *quals, Index relid,
						   double *full_days, double *window_days, double *span_days)
{
	SiftAggInput in = {0};
	SiftAggBound bounds[SIFT_AGG_MAX_BOUNDS];
	int			nb = 0;
	double		lo,
				hi;
	AttrNumber	range_att = InvalidAttrNumber;

	*full_days = 0.0;
	*window_days = 0.0;
	*span_days = 0.0;
	if (quals == NIL)
		return false;
	if (index != NULL)
		sift_agg_input_init_rel(&in, index);
	else
		sift_agg_input_init_table(&in, heap);
	foreach_ptr(Node, clause, quals)
	{
		SiftAggRangeSet rset = {0};

		sift_agg_bounds_of(clause, relid, NULL, &in, &nb, bounds);
		if (sift_agg_or_ranges_of(CurrentMemoryContext, clause, relid, NULL, &in, &rset))
		{
			for (int r = 0; r < rset.nranges; r++)
			{
				if (bounds_date_range(&in, rset.range[r].bound, rset.range[r].nbounds,
									  &lo, &hi, &range_att))
				{
					*window_days += hi - lo + 1.0;
					*full_days += whole_month_days(lo, hi);
				}
			}
			if (rset.range != NULL)
				pfree(rset.range);
		}
	}
	if (bounds_date_range(&in, bounds, nb, &lo, &hi, &range_att))
	{
		*window_days = hi - lo + 1.0;
		*full_days = whole_month_days(lo, hi);
	}
	if (*window_days <= 0.0 || !AttributeNumberIsValid(range_att))
		return false;
	*span_days = hist_span_days(RelationGetRelid(heap),
								(AttrNumber) sift_agg_input_attno(&in, range_att));
	return true;
}

static bool
derived_is_month_only(Relation drel, const SiftColMetaPageData *meta)
{
	SiftPreaggFamilyMeta fm;
	bool		saw_month = false;

	if ((meta->common.compat_flags & SIFT_F24_CUBE_FAMILY_META) == 0 ||
		!sift_agg_preagg_cached_family_meta(drel, meta, false, &fm))
		return false;
	for (uint16 k = 0; k < fm.hdr.ncubes && k < SIFT_PREAGG_MAX_CUBES; k++)
	{
		if ((fm.cube[k].cal_transforms & SIFT_CFAM_CAL_DAY) != 0)
			return false;
		if ((fm.cube[k].cal_transforms & SIFT_CFAM_CAL_MONTH) != 0)
			saw_month = true;
	}
	return saw_month;
}

bool
sift_agg_spec_range_days(Relation heap, Relation index, const SiftAggSpec *spec,
						 double *full_days, double *window_days, double *span_days)
{
	return qual_range_days_via_bounds(heap, index, spec->fact_quals, 1, full_days, window_days, span_days) ||
		qual_range_days_via_bounds(heap, index, spec->indexqual, INDEX_VAR, full_days, window_days, span_days) ||
		(spec->ext != NULL &&
		 qual_range_days_via_bounds(heap, index, spec->ext->where, INDEX_VAR, full_days, window_days, span_days));
}

bool
sift_preagg_plan_is_month_only(const SiftPreaggIndexSpec *definition)
{
	bool		saw_month = false;
	bool		saw_day = false;

	if (definition == NULL)
		return false;
	for (int k = 0; k < definition->plan.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &definition->plan.cube[k];

		for (int d = 0; d < cd->ndims; d++)
		{
			const SiftPreaggDimKind kind = cd->dim_kind[d];

			if (kind == SIFT_PDIM_MONTH || sift_preagg_trunc_stride(kind) == SIFT_DATEBIN_MONTH)
				saw_month = true;
			else if (sift_preagg_trunc_stride(kind) == SIFT_DATEBIN_DAY)
				saw_day = true;
		}
	}
	return saw_month && !saw_day;
}

static inline double
two_stream_page_share(double star_sel)
{
	return 0.08 + 0.92 * star_sel;
}

static bool
arm_best_stored_candidate(Relation derived_rel, double star_sel, double month_share, double range_share,
						  double *arm_best, double *arm_work, double *arm_pages, bool *arm_month_only)
{
	bool		guarded;
	SiftPreaggCostSynopsis syn;
	bool		has_syn = false;
	SiftColMetaPageData meta;
	SiftDerivedLinkHeader header;
	PreaggCubeStatsCache cubes;
	double		total_blocks = (double) RelationGetNumberOfBlocks(derived_rel);
	double		data_blocks,
				fixed_blocks,
				nblocks,
				cov_share;
	double		parts;
	bool		improved = false;
	bool		month_only;

	guarded = sift_horizon_read_guard(derived_rel);
	meta = sift_preagg_cost_synopsis_read_meta(derived_rel, &syn, &has_syn);
	(void) sift_agg_preagg_cached_header(derived_rel, &meta, has_syn ? &syn : NULL, &header, &cubes);
	month_only = derived_is_month_only(derived_rel, &meta);
	sift_horizon_read_unguard(derived_rel, guarded);
	if (!cubes.valid || cubes.sample_part_bytes <= 0)
		return false;
	cov_share = month_only ? month_share : range_share;
	fixed_blocks = Min((double) meta.meta_slab_end, total_blocks);
	data_blocks = total_blocks - fixed_blocks;
	nblocks = fixed_blocks + data_blocks * cov_share * two_stream_page_share(star_sel);
	parts = Max((double) header.total_derived_bytes / (double) cubes.sample_part_bytes, 1.0);
	for (int k = 0; k < cubes.ncubes; k++)
	{
		const SiftPreaggCubeRead r = {
			.cells = cubes.cube_cells[k] * parts * cov_share,
			.blocks = cubes.soa_blocks[k],
			.lead_keys = cubes.lead_keys[k],
			.lead_sel = star_sel
		};
		const double w = sift_preagg_cube_read_cells(&r) * (0.85 * SIFT_PREAGG_CELL_DECODE_SCALE);
		const double total = sift_preagg_stored_read_work(nblocks, w);

		if (*arm_best < 0.0 || total < *arm_best)
		{
			*arm_best = total;
			*arm_work = w;
			*arm_pages = nblocks;
			*arm_month_only = month_only;
			improved = true;
		}
	}
	return improved;
}

static bool
cohort_eval_arm(Relation heap, Relation base, const SiftAggSpec *sp, double star_sel, double month_share, double range_share,
				double *arm_work, double *arm_pages, Oid *arm_oid, bool *arm_month_only)
{
	const int	group_leaf = sp->ext != NULL ? sp->ext->elem.group_leaf : -1;
	List	   *oids;
	double		arm_best = -1.0;

	*arm_work = 0.0;
	*arm_pages = 0.0;
	*arm_oid = InvalidOid;
	*arm_month_only = false;
	if (group_leaf < 0)
		return false;
	oids = sift_preagg_stored_candidates(heap,
										 OidIsValid(sp->derived_list_preagg) ? sp->derived_list_preagg : sp->derived_preagg,
										 sp->derived_list_veto);
	if (oids == NIL)
		return false;
	foreach_oid(derived, oids)
	{
		Relation	drel = relation_open(derived, AccessShareLock);

		if (sift_preagg_stored_can_open(heap, base, drel, sp->fact_quals, group_leaf, NULL, NULL) &&
			arm_best_stored_candidate(drel, star_sel, month_share, range_share, &arm_best, arm_work, arm_pages, arm_month_only))
			*arm_oid = derived;
		relation_close(drel, AccessShareLock);
	}
	list_free(oids);
	return arm_best >= 0.0;
}

/*
 * Plan-time stored-vs-stream decision for a cohort of TWO_ARM_STORED arms.
 * Replaces the former execution-time shared_rollup_worth_stored() re-pricing so
 * planning and execution share a single decision point via custom_private stored_arms.
 */
bool
sift_f2_preagg_cohort_worth_stored(const SiftAggSpec *const *specs, int nspecs, double star_sel, double dead_probe_cost)
{
	Relation	base,
				heap,
				index;
	Oid			seen[64];
	int			nseen = 0;
	double		base_rows,
				stream_cost,
				stored_cost,
				full_days = 0.0,
				window_days = 0.0,
				span_days = 0.0,
				month_share = 1.0,
				range_share = 1.0,
				pages = 0.0,
				decode_work = 0.0,
				streamed = 0.0;
	int			n_unserved = 0,
				n_month_only = 0;

	if (nspecs < 1 || sift_agg_force)
		return true;
	base = relation_open(specs[0]->relid, AccessShareLock);
	heap = specs[0]->is_table ? base : relation_open(base->rd_index->indrelid, AccessShareLock);
	index = specs[0]->is_table ? NULL : base;
	base_rows = Max((double) heap->rd_rel->reltuples, 1.0);
	if (sift_agg_spec_range_days(heap, index, specs[0], &full_days, &window_days, &span_days) &&
		span_days > 0.0)
	{
		month_share = Min(full_days / span_days, 1.0);
		range_share = Min(window_days / span_days, 1.0);
	}

	for (int i = 0; i < nspecs; i++)
	{
		double		arm_work,
					arm_pages;
		Oid			arm_oid;
		bool		arm_month_only = false;

		if (cohort_eval_arm(heap, index != NULL ? index : heap, specs[i], star_sel, month_share, range_share, &arm_work, &arm_pages, &arm_oid, &arm_month_only))
		{
			if (seen_oid_add(seen, &nseen, lengthof(seen), arm_oid))
				pages += arm_pages;
			decode_work += arm_work;
			if (arm_month_only)
				n_month_only++;
		}
		else
			n_unserved++;
	}

	if (n_unserved > 0)
		streamed = Max(streamed, (double) n_unserved / (double) nspecs);
	if (window_days > 0.0 && full_days < window_days && n_month_only > 0)
		streamed = Max(streamed, 1.0 - full_days / window_days);
	double		stream_blocks = Max((double) RelationGetNumberOfBlocks(index != NULL ? index : heap) * range_share, 1.0);

	if (index != NULL)
	{
		SiftPreaggCostSynopsis syn;
		bool		has_syn = false;
		bool		guarded = sift_horizon_read_guard(index);
		const SiftColMetaPageData bmeta = sift_preagg_cost_synopsis_read_meta(index, &syn, &has_syn);
		const double btotal = (double) RelationGetNumberOfBlocks(index);
		const double bfixed = Min((double) bmeta.meta_slab_end, btotal);

		sift_horizon_read_unguard(index, guarded);
		stream_blocks = Max(bfixed + (btotal - bfixed) * range_share, 1.0);
	}
	stream_cost = stream_blocks *
		two_stream_page_share(star_sel) * TWO_STREAM_BASE_PAGE_COST +
		star_sel * base_rows * range_share * (TWO_STREAM_ROW_COST + dead_probe_cost);
	stored_cost = sift_preagg_stored_read_work(pages, decode_work) * TWO_STORED_WORK_COST +
		streamed * stream_cost;
	SIFT_PREAGG_RSTAT(rollup_priced);
	SIFT_PREAGG_RSTAT_ADD(rollup_priced_pages, (uint64) rint(pages));

	if (heap != base)
		relation_close(heap, AccessShareLock);
	relation_close(base, AccessShareLock);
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
	sh.arm_bailed = palloc0_array(bool, narms);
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
			bool		needs_hybrid = false;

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
						needs_hybrid = true;
						break;
					}
				sh.deferred_stream = needs_hybrid || narms > 1;
			}
			for (int i = 0; i < narms; i++)
				ctxs[i].allow_partial_month = needs_hybrid && arms[i].allow_partial;
		}
		/* a lone arm only joins a cohort for the hybrid; its own runner serves the rest */
		if (ok && narms == 1 && !sh.deferred_stream)
			ok = false;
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
						{
							if (sh.arm_bailed[i])
							{
								arms[i].bailed = true;
								arms[i].handled = false;
								arms[i].needs_stream = false;
							}
							else if (sh.active[i])
							{
								arms[i].handled = true;
								arms[i].needs_stream = sh.cov->any_uncovered;
							}
						}
					}
				}
				else
					arms[sh.lead_idx].handled = true;
				for (int i = 0; i < narms; i++)
					if (sh.arm_bailed[i])
					{
						arms[i].bailed = true;
						arms[i].handled = false;
						arms[i].needs_stream = false;
					}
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
