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

/* The units of the stream model of a shared rollup: one is about 0.4 ms of CPU */
#define TWO_STREAM_BASE_PAGE_COST 0.4
#define TWO_STREAM_ROW_COST 0.011
#define TWO_STORED_WORK_COST SIFT_PREAGG_STORED_WORK_COST

extern bool sift_f2_preagg_cohort_worth_stored(const SiftAggSpec *const *specs, int nspecs, double star_sel, double dead_probe_cost);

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

static double
whole_month_days_cb(double lo_day, double hi_day, void *ctx)
{
	(void) ctx;
	return whole_month_days(lo_day, hi_day);
}

bool
sift_agg_spec_range_days(PlannerInfo *root, RelOptInfo *rel, Relation heap, Relation index, const SiftAggSpec *spec,
						 double *full_days, double *window_days, double *span_days)
{
	AttrNumber	range_att = InvalidAttrNumber;

	if (qual_range_days_via_bounds(heap, index, spec->fact_quals, 1, full_days, window_days, span_days) ||
		qual_range_days_via_bounds(heap, index, spec->indexqual, INDEX_VAR, full_days, window_days, span_days) ||
		(spec->ext != NULL &&
		 qual_range_days_via_bounds(heap, index, spec->ext->where, INDEX_VAR, full_days, window_days, span_days)))
		return true;
	if (root != NULL && rel != NULL &&
		sift_agg_range_join_periods(root, rel, spec, &range_att, whole_month_days_cb, NULL, window_days, full_days))
	{
		*span_days = hist_span_days(RelationGetRelid(heap), range_att);
		return true;
	}
	return false;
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
sift_preagg_live_data_blocks(double total_derived_bytes, double sample_part_bytes,
							 double total_blocks, double fixed_blocks)
{
	const double avail = Max(total_blocks - fixed_blocks, 0.0);
	const double parts = Max(total_derived_bytes / sample_part_bytes, 1.0);
	const double part_blocks = ceil(sample_part_bytes / (double) BLCKSZ);

	return Min(parts * part_blocks, avail);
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
	if (cov_share <= 0.0)
		return false;
	fixed_blocks = Min((double) meta.meta_slab_end, total_blocks);
	data_blocks = sift_preagg_live_data_blocks((double) header.total_derived_bytes,
											   (double) cubes.sample_part_bytes,
											   total_blocks, fixed_blocks);
	parts = Max((double) header.total_derived_bytes / (double) cubes.sample_part_bytes, 1.0);
	for (int k = 0; k < cubes.ncubes; k++)
	{
		const SiftPreaggCubeRead r = {
			.cells = cubes.cube_cells[k] * parts * cov_share,
			.blocks = cubes.soa_blocks[k],
			.lead_keys = cubes.lead_keys[k],
			.lead_sel = star_sel
		};
		const double read_cells = sift_preagg_cube_read_cells(&r);
		const double block_share = r.cells > 0.0 ? read_cells / r.cells : 1.0;
		const double nblocks = fixed_blocks + data_blocks * cov_share * block_share;
		const double w = read_cells * (0.85 * SIFT_PREAGG_CELL_DECODE_SCALE);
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
	if (sift_agg_spec_range_days(NULL, NULL, heap, index, specs[0], &full_days, &window_days, &span_days) &&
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
			if (arm_pages > pages)
				pages = arm_pages;
			decode_work += arm_work;
			if (arm_month_only)
				n_month_only++;
		}
		else
			n_unserved++;
	}

	if (n_unserved > 0)
		streamed = 1.0;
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
		(0.08 + 0.92 * star_sel) * TWO_STREAM_BASE_PAGE_COST +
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

