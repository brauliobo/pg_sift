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
#include "col/f2/preagg/v2_soa.h"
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

static int
find_pair_rollup_cube(const TwoPartBind *pb, const SiftPreaggCubeDesc *cd, int sub_dim,
					  int *dim_map, int *parent_dim, int *rnn_meas_out)
{
	const uint8 kind_mask = SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT;

	for (int k = 0; k < pb->pp->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *rcd = &pb->pp->cube[k];
		uint32		used = 0;
		bool		ok = true;

		if (rcd->ndims != cd->ndims - 1 ||
			(rcd->flags & kind_mask) != (cd->flags & kind_mask) ||
			rcd->bin_meas != cd->bin_meas ||
			memcmp(rcd->bin_cut, cd->bin_cut, sizeof(cd->bin_cut)) != 0)
			continue;
		for (int d = 0; d < cd->ndims && ok; d++)
		{
			int			hit = -1;

			if (d == sub_dim)
			{
				dim_map[d] = -1;
				continue;
			}
			for (int rd = 0; rd < rcd->ndims; rd++)
				if (!((used >> rd) & 1) &&
					rcd->dim_leaf[rd] == cd->dim_leaf[d] &&
					rcd->dim_kind[rd] == cd->dim_kind[d])
				{
					hit = rd;
					break;
				}
			if (hit < 0)
				ok = false;
			else
			{
				dim_map[d] = hit;
				parent_dim[hit] = d;
				used |= UINT32_C(1) << hit;
			}
		}
		if (!ok)
			continue;
		if (pb->nn_meas >= 0)
		{
			const int	rm = sift_agg_preagg_find_meas(rcd, cd->meas_leaf[pb->nn_meas]);

			if (rm < 0)
				continue;
			*rnn_meas_out = rm;
		}
		else
			*rnn_meas_out = -1;
		return k;
	}
	return -1;
}

static uint64
rollup_key_hash(int ndims, uint16 nullmask, const int64 *keys)
{
	uint64		h = sift_fmix64((uint64) nullmask ^ UINT64CONST(0x9e3779b97f4a7c15));

	for (int d = 0; d < ndims; d++)
		if (!((nullmask >> d) & 1))
			h = sift_fmix64(h ^ (uint64) keys[d]) + (uint64) d;
	return h;
}

static int32
rollup_lookup_cell(const SiftPreaggCubeDesc *rcd, const SiftPreaggGran *rgran,
				   const int32 *slots, uint32 mask, uint16 nm, const int64 *keys)
{
	uint32		at = (uint32) rollup_key_hash(rcd->ndims, nm, keys) & mask;

	for (; slots[at] >= 0; at = (at + 1) & mask)
	{
		const SiftPreaggGroupHdr *rgrp = sift_pag_group(rcd, rgran->cells, (uint32) slots[at]);
		bool		same = rgrp->dim_null_mask == nm;

		for (int d = 0; same && d < rcd->ndims; d++)
			if (!((nm >> d) & 1) && rgrp->keys[d] != keys[d])
				same = false;
		if (same)
			return slots[at];
	}
	return -1;
}

static void
project_to_rollup_key(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
					  int sub_dim, const int *dim_map, uint16 *nm_out, int64 *keys_out)
{
	uint16		nm = 0;

	for (int d = 0; d < cd->ndims; d++)
	{
		const int	rd = dim_map[d];

		if (d == sub_dim)
			continue;
		if ((grp->dim_null_mask >> d) & 1)
			nm |= (uint16) (1u << rd);
		else
			keys_out[rd] = grp->keys[d];
	}
	*nm_out = nm;
}

static bool
verify_null_sub_with_bins(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
						  const SiftPreaggGran *gran, const uint32 *sel, uint32 nsel,
						  int sub_dim, bool subtract, const struct SiftPreaggReadSpec *star)
{
	const TwoPartBind *pb = &ctx->pb;
	int			dim_map[SIFT_PREAGG_MAX_DIMS];
	int			parent_dim[SIFT_PREAGG_MAX_DIMS];
	int			rnn_meas = -1;
	int			rcube;
	const SiftPreaggCubeDesc *rcd;
	Relation	read_rel;
	uint64		read_gen;
	uint32		read_slot;
	SiftPreaggGran rgran = {0};
	uint32		size,
				mask;
	int32	   *slots;
	uint64	   *sum_fcnt;
	uint64	   *zmask;

	if (star != NULL && ((star->bound_mask >> sub_dim) & 1))
		return (ctx->gran_data_rejected = true, false);
	rcube = find_pair_rollup_cube(pb, cd, sub_dim, dim_map, parent_dim, &rnn_meas);
	if (rcube < 0)
		return (ctx->gran_data_rejected = true, false);
	rcd = &pb->pp->cube[rcube];
	read_rel = two_preagg_read_rel(pb, o);
	read_gen = pb->record != NULL ? pb->record->link.derived_gen : o->desc->part_gen;
	read_slot = sift_preagg_stored_slot(pb->record, o->g);
	if (ctx->shared != NULL && !subtract)
		two_preagg_shared_read_gran(ctx->shared, read_rel, read_gen, pb->pp, rcube, read_slot, NULL, 0, &rgran);
	else
		sift_preagg_gran_read_view(read_rel, pb->pp, rcube, read_slot, &rgran);
	if (rgran.ncells > 0 && subtract)
	{
		SiftKeyDict rdict[SIFT_PREAGG_MAX_DIMS] = {0};
		SiftPreaggReads reads = {.per_fact = true};

		for (int rd = 0; rd < rcd->ndims; rd++)
			rdict[rd] = pb->dict[parent_dim[rd]];
		if (rnn_meas >= 0 && rnn_meas < SIFT_PREAGG_MAX_MEAS)
			reads.meas |= UINT32_C(1) << rnn_meas;
		if (rcd->bin_meas > 0)
			reads.meas |= UINT32_C(1) << (rcd->bin_meas - 1);
		if (!sift_preagg_elem_live_subtract(pb->stored, pb->record, o, rcd, rdict, &reads, &rgran))
			return (ctx->gran_data_rejected = true, false);
	}
	if (rgran.ncells == 0)
		return (ctx->gran_data_rejected = true, false);
	size = pg_nextpower2_32(Max(rgran.ncells, 4) * 2);
	mask = size - 1;
	slots = palloc(size * sizeof(int32));
	memset(slots, -1, size * sizeof(int32));
	for (uint32 rc = 0; rc < rgran.ncells; rc++)
	{
		const SiftPreaggGroupHdr *rgrp = sift_pag_group(rcd, rgran.cells, rc);
		uint32		at;

		if (rgrp->row_count == 0)
			continue;
		at = (uint32) rollup_key_hash(rcd->ndims, rgrp->dim_null_mask, rgrp->keys) & mask;
		while (slots[at] >= 0)
			at = (at + 1) & mask;
		slots[at] = (int32) rc;
	}
	sum_fcnt = palloc0_array(uint64, rgran.ncells);
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *cgrp = sift_pag_group(cd, gran->cells, c);
		uint16		nm;
		int64		k[SIFT_PREAGG_MAX_DIMS] = {0};
		int32		rc;

		if (cgrp->row_count == 0)
			continue;
		project_to_rollup_key(cd, cgrp, sub_dim, dim_map, &nm, k);
		rc = rollup_lookup_cell(rcd, &rgran, slots, mask, nm, k);
		if (rc >= 0)
			sum_fcnt[rc] += two_preagg_cell_fcnt(cd, pb, cgrp);
	}
	zmask = palloc0_array(uint64, gran->ncells);
	for (uint32 si = 0; si < nsel; si++)
	{
		const uint32 c = sel[si];
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		uint16		nm;
		int64		k[SIFT_PREAGG_MAX_DIMS] = {0};
		int32		rc;
		const SiftPreaggGroupHdr *rgrp;
		uint64		fcnt0,
					n1;
		bool		no_multi_k2;
		const SiftPreaggBins *bins0,
				   *bins1;
		uint64		cell_zm = 0;

		if (!((grp->dim_null_mask >> sub_dim) & 1))
			continue;
		project_to_rollup_key(cd, grp, sub_dim, dim_map, &nm, k);
		rc = rollup_lookup_cell(rcd, &rgran, slots, mask, nm, k);
		if (rc < 0)
			return (ctx->gran_data_rejected = true, false);
		rgrp = sift_pag_group(rcd, rgran.cells, (uint32) rc);
		n1 = rnn_meas >= 0
			? sift_pag_fact_meas(rcd, rgrp, rnn_meas)->count_nonnull
			: *sift_pag_fact_count(rcd, rgrp);
		no_multi_k2 = (sum_fcnt[rc] == n1);
		fcnt0 = two_preagg_cell_fcnt(cd, pb, grp);
		bins0 = sift_pag_fact_bins(cd, grp);
		bins1 = sift_pag_fact_bins(rcd, rgrp);
		for (uint64 m = ctx->plan->rewrite_dist_id; m != 0; m &= m - 1)
		{
			const int	j = pg_rightmost_one_pos64(m);
			const uint8 src = ctx->plan->agg[j].src;

			if (src == STWO_AGG_FACT_COUNT)
				cell_zm |= UINT64CONST(1) << j;
			else if (src == STWO_AGG_BIN_COUNT)
			{
				const uint64 a = two_bin_count_sum(bins0, pb->bin_mask[j], fcnt0);
				const uint64 b = two_bin_count_sum(bins1, pb->bin_mask[j], n1);

				if (a == 0 || no_multi_k2 || b == n1)
					cell_zm |= UINT64CONST(1) << j;
				else if (b != 0)
					return (ctx->gran_data_rejected = true, false);
			}
			else
				return (ctx->gran_data_rejected = true, false);
		}
		zmask[c] = cell_zm;
	}
	ctx->null_sub_zero_mask = zmask;
	return true;
}

bool
two_preagg_pair_verify_null_sub(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
								const SiftPreaggGran *gran, const uint32 *sel, uint32 nsel,
								int sub_dim, bool subtract, const struct SiftPreaggReadSpec *star)
{
	const TwoPartBind *pb = &ctx->pb;
	bool		has_bin = false;

	if (ctx->ext == NULL || !ctx->ext->pair_rollup_ok || !pb->is_list || !(cd->flags & SIFT_PCUBE_PER_FACT))
		return (ctx->gran_data_rejected = true, false);
	for (uint64 m = ctx->plan->rewrite_dist_id; m != 0; m &= m - 1)
	{
		const uint8 src = ctx->plan->agg[pg_rightmost_one_pos64(m)].src;

		if (src == STWO_AGG_BIN_COUNT)
			has_bin = true;
		else if (src != STWO_AGG_FACT_COUNT)
			return (ctx->gran_data_rejected = true, false);
	}
	if (has_bin)
		return verify_null_sub_with_bins(ctx, o, cd, gran, sel, nsel, sub_dim, subtract, star);
	{
		uint64	   *zmask = palloc0_array(uint64, gran->ncells);

		for (uint32 si = 0; si < nsel; si++)
		{
			const uint32 c = sel[si];
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

			if ((grp->dim_null_mask >> sub_dim) & 1)
				zmask[c] = ctx->plan->rewrite_dist_id;
		}
		ctx->null_sub_zero_mask = zmask;
	}
	return true;
}

