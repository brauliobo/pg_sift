/*
 * col/f2/agg/map_preagg_cover.c - granule binding, stored/inline dispatch, month+day combine, cover selection, and lifecycle for map_preagg (col/f2/agg/map_preagg_int.h).
 */
/* check-memory: allow-allocs every array here follows the keys of one statement, one granule, or one small lookup dimension */
#include "postgres.h"

#include "utils/memutils.h"

#include "agg/settings.h"
#include "agg/stats.h"
#include "col/f2/agg/map_preagg_contract.h"
#include "col/f2/agg/map_preagg_int.h"
#include "col/f2/agg/map_preagg_month_day.h"
#include "col/f2/f2.h"
#include "core/steps.h"

static void
mark_stored_part_rejected(SiftAggMapPreagg *m, const SiftPreaggStored *stored)
{
	int			idx = 0;

	foreach_ptr(SiftPreaggStored, s, m->stored)
	{
		if (s == stored)
		{
			if (idx < 64)
				m->part_rejected_mask |= UINT64CONST(1) << idx;
			return;
		}
		idx++;
	}
}

static bool
has_viable_stored(const SiftAggMapPreagg *m, uint64 rej_mask)
{
	int			idx = 0;

	foreach_ptr(SiftPreaggStored, s, m->stored)
	{
		if (!s->rejected && (idx >= 64 || !((rej_mask >> idx) & 1)))
			return true;
		idx++;
	}
	return false;
}

static bool
bind_payload_cb(SiftAggMapPreagg *m, const SiftF2GranOffer *o, SiftPreaggStored *stored, int stored_idx,
				const SiftDerivedRecord *rec, bool *incompat)
{
	const SiftPreaggCubeDesc *cd;
	bool		pruned = false;

	if (!sift_agg_map_bind_payload(m, o, stored, stored_idx, rec, incompat))
		return false;
	cd = &m->pb.pp->cube[m->pb.cube];
	if (!sift_agg_preagg_preds_pass_dims(o, m->bcx, m->u->ps.pred, m->u->ps.npred, m->psets,
										 m->pb.eb.pred_dim, cd, &m->pb.pbind))
	{
		if (sift_agg_preagg_preds_unusable_in_part(o, m->bcx, m->u->ps.pred, m->u->ps.npred,
												   m->psets, m->pb.eb.pred_dim, cd, &m->pb.pbind))
			mark_stored_part_rejected(m, stored);
		return false;
	}
	if (!sift_agg_preagg_elem_cal_ok(o, m->bcx, m->month_leaf, &m->pb.pbind, &m->pb.eb, NULL, NULL))
		return false;
	if (!sift_agg_map_dim_gran_ok(m, o, &pruned))
	{
		for (int i = 0; i < m->dim_ctx.nreq; i++)
			if (m->pb.db.req[i].dim < 0 &&
				!sift_agg_preagg_zone_const_part_ok(o, m->dim_ctx.req[i].raw_leaf, m->pb.db.req[i].phys_leaf))
			{
				mark_stored_part_rejected(m, stored);
				break;
			}
		return false;
	}
	if (!pruned && m->range_dim >= 0 && o->gd != NULL &&
		(m->pb.eb.range_month_dim < 0 || !sift_agg_preagg_date_day_dim(cd->dim_kind[m->pb.eb.range_month_dim])))
	{
		uint32		nmatch = 0;

		if (!sift_agg_preagg_range_match_month(o, m->bcx, m->u->pipe->dim[m->range_dim], m->range_leaf, cd,
											   m->pb.eb.range_month_dim, &m->pb.pbind, m->has_count_rows,
											   m->has_count_rows ? m->dist_rpay : m->rpay, m->spec->nkeys,
											   NULL, &m->match_rows, &m->match_cap, &nmatch))
			return false;
	}
	m->preds_checked = true;
	return true;
}

static bool
inline_may_have_elem_cubes(const SiftF2GranOffer *o)
{
	if (o->gd == NULL || !(o->desc->ext_flags & SIFT_PART_EXT_PREAGG) ||
		!(o->gd->flags & SIFT_GDESC_HAS_PREAGG))
		return false;
	if (o->rel->rd_rel->relkind == RELKIND_INDEX && sift_f2_rel(o->rel)->spec.preagg_decl == NULL)
		return false;
	return true;
}

typedef struct MapDateSpan
{
	int32		lo;
	int32		hi;
	bool		want_month;
} MapDateSpan;

static bool
map_find_date_span(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, int *lo_idx_out, int *hi_idx_out,
				   int *date_leaf_out, SiftPreaggMonthDaySplit *split_out)
{
	if (m->range_dim >= 0 || list_length(m->stored) + list_length(m->lazy_stored) < 2)
		return false;
	return sift_agg_preagg_find_date_span(m->u->ps.pred, m->u->ps.npred, o->schema,
										  lo_idx_out, hi_idx_out, date_leaf_out, split_out);
}

static bool
stored_is_month_for_leaf(const SiftAggMapPreagg *m, const SiftPreaggStored *stored, int date_leaf)
{
	return stored != NULL && stored->plan_layout.ncubes > 0 &&
		sift_agg_preagg_cube_is_month_for_leaf(&stored->plan_layout.cube[0], date_leaf);
}

static bool
stored_is_day_for_leaf(const SiftAggMapPreagg *m, const SiftPreaggStored *stored, int date_leaf)
{
	return stored != NULL && stored->plan_layout.ncubes > 0 &&
		sift_agg_preagg_cube_is_day_for_leaf(&stored->plan_layout.cube[0], date_leaf);
}

static SiftPreaggStored *
map_lazy_open_stored(SiftAggMapPreagg *m, MapLazyStored *cand, int *idx)
{
	SiftPreaggStored *st;

	cand->opened = true;
	st = palloc0(sizeof(*st));
	if (sift_preagg_stored_open(st, m->u->vet.heap, m->u->host, cand->oid,
								m->spec->fact_quals, m->u->x->elem.group_leaf))
	{
		*idx = list_length(m->stored);
		m->stored = lappend(m->stored, st);
		return st;
	}
	pfree(st);
	return NULL;
}

typedef struct MapOnlyGranule
{
	uint64		part_gen;
	uint32		g;
} MapOnlyGranule;

static bool
skip_other_granule(void *arg, const SiftF2GranOffer *offer)
{
	const MapOnlyGranule *only = arg;

	return offer->desc == NULL || offer->desc->part_gen != only->part_gen || offer->g != only->g;
}

static void
map_fold_raw_span(SiftAggMapPreagg *m, const SiftF2GranOffer *o, int lo_idx, int hi_idx, int32 lo, int32 hi)
{
	SiftColValue tmp_lo = {0};
	SiftColValue tmp_hi = {0};
	SiftColPred *sub_preds = palloc(sizeof(SiftColPred) * m->u->ps.npred);
	SiftF2PullSpec sub_ps = m->u->ps;
	MapOnlyGranule only = {.part_gen = o->desc->part_gen,.g = o->g};
	SiftF2Pull *sub_pull;
	const SiftF2ExtBatch *b;

	memcpy(sub_preds, m->u->ps.pred, sizeof(SiftColPred) * m->u->ps.npred);
	tmp_lo.v.i = lo;
	tmp_hi.v.i = hi;
	sub_preds[lo_idx].op = SIFT_COLOP_GE;
	sub_preds[lo_idx].vals = &tmp_lo;
	sub_preds[hi_idx].op = SIFT_COLOP_LE;
	sub_preds[hi_idx].vals = &tmp_hi;
	sub_ps.pred = sub_preds;
	sub_ps.zones = NULL;
	sub_ps.nzones = 0;
	sub_ps.gran_sink = skip_other_granule;
	sub_ps.gran_arg = &only;
	sub_ps.gran_flush = NULL;
	sub_ps.gran_bail = NULL;
	sub_ps.skip_gens = NULL;
	sub_ps.nskip_gens = 0;
	sub_ps.skip_slabs = true;

	sub_pull = sift_f2_pull_begin(m->u->host, o->snap, &sub_ps);
	while ((b = sift_f2_pull_next(sub_pull)) != NULL)
	{
		CHECK_FOR_INTERRUPTS();
		sift_f2_unnest_batch(m->u, b);
	}
	sift_f2_pull_end(sub_pull);
	pfree(sub_preds);
}

static void
map_fold_raw_range(SiftAggMapPreagg *m, const SiftF2GranOffer *o)
{
	SiftF2PullSpec sub_ps = m->u->ps;
	MapOnlyGranule only = {.part_gen = o->desc->part_gen, .g = o->g};
	SiftF2Pull *sub_pull;
	const SiftF2ExtBatch *b;

	sub_ps.zones = NULL;
	sub_ps.nzones = 0;
	sub_ps.gran_sink = skip_other_granule;
	sub_ps.gran_arg = &only;
	sub_ps.gran_flush = NULL;
	sub_ps.gran_bail = NULL;
	sub_ps.skip_gens = NULL;
	sub_ps.nskip_gens = 0;
	sub_ps.skip_slabs = true;

	sub_pull = sift_f2_pull_begin(m->u->host, o->snap, &sub_ps);
	while ((b = sift_f2_pull_next(sub_pull)) != NULL)
	{
		CHECK_FOR_INTERRUPTS();
		sift_f2_unnest_batch(m->u, b);
	}
	sift_f2_pull_end(sub_pull);
}

static bool
map_load_range_zone(SiftAggMapPreagg *m, const SiftF2GranOffer *o, SiftZone *z_out)
{
	const int	phys = m->range_leaf >= 0 ? sift_f2_offer_leaf(o, m->range_leaf) : -1;
	const SiftZone *z = NULL;
	SiftZone	part_z = {0};
	bool		empty = false;

	if (phys < 0 || o->gd == NULL)
		return false;
	if (!m->part_exc_loaded)
	{
		uint64		len;
		MemoryContext exc_old = MemoryContextSwitchTo(m->pcx);

		m->part_preds.exc = sift_part_read_section(o->rel, o->part, SEC_VARIANT_EXC, &len);
		m->part_preds.nexc = m->part_preds.exc != NULL ? (int) (len / sizeof(*m->part_preds.exc)) : 0;
		m->part_exc_loaded = true;
		MemoryContextSwitchTo(exc_old);
	}
	if (!sift_agg_preagg_load_range_zone(o, m->pcx, phys, &m->part_preds, &part_z, &z, &empty) ||
		empty || z == NULL || !sift_zone_has_int_range(z))
		return false;
	*z_out = *z;
	return true;
}

static bool
map_find_month_day_stored(SiftAggMapPreagg *m, int date_leaf,
						  SiftPreaggStored **month_out, int *month_idx_out,
						  SiftPreaggStored **day_out, int *day_idx_out)
{
	SiftPreaggStored *month_stored = NULL;
	SiftPreaggStored *day_stored = NULL;
	int			month_idx = -1;
	int			day_idx = -1;
	int			idx = 0;

	foreach_ptr(SiftPreaggStored, stored, m->stored)
	{
		int			cur = idx++;

		if (stored->rejected)
			continue;
		if (month_stored == NULL && stored_is_month_for_leaf(m, stored, date_leaf))
		{
			month_stored = stored;
			month_idx = cur;
		}
		else if (day_stored == NULL && stored_is_day_for_leaf(m, stored, date_leaf))
		{
			day_stored = stored;
			day_idx = cur;
		}
	}
	if ((month_stored == NULL || day_stored == NULL) && m->lazy_stored != NIL)
	{
		foreach_ptr(MapLazyStored, cand, m->lazy_stored)
		{
			const SiftPreaggCubeDesc *cd;
			bool		has_month = false;
			bool		has_day = false;

			if (cand->opened || cand->plan_layout.ncubes <= 0)
				continue;
			cd = &cand->plan_layout.cube[0];
			for (int d = 0; d < cd->ndims; d++)
			{
				if (cd->dim_leaf[d] != date_leaf)
					continue;
				if (sift_agg_preagg_date_day_dim(cd->dim_kind[d]))
					has_day = true;
				else if (sift_agg_preagg_month_dim(cd->dim_kind[d]))
					has_month = true;
			}
			if (month_stored == NULL && has_month && !has_day)
				month_stored = map_lazy_open_stored(m, cand, &month_idx);
			else if (day_stored == NULL && has_day && !has_month)
				day_stored = map_lazy_open_stored(m, cand, &day_idx);
			if (month_stored != NULL && day_stored != NULL)
				break;
		}
	}
	if (month_stored == NULL || day_stored == NULL)
		return false;
	*month_out = month_stored;
	*month_idx_out = month_idx;
	*day_out = day_stored;
	*day_idx_out = day_idx;
	return true;
}

static bool
map_try_combine_range_month_day(SiftAggMapPreagg *m, const SiftF2GranOffer *o,
								const MapRangeMonthDaySplit *rsplit, const SiftZone *rz,
								const char **miss_reason, bool *miss_fixable)
{
	SiftPreaggStored *month_stored = NULL;
	SiftPreaggStored *day_stored = NULL;
	int			month_idx = -1;
	int			day_idx = -1;
	const SiftDerivedRecord *month_rec;
	const SiftDerivedRecord *day_rec;
	MapRangeSubSpan int_spans[MAP_RANGE_MD_PERIODS];
	MapRangeSubSpan bnd_spans[MAP_RANGE_MD_BOUNDARY];
	int			nint = 0;
	int			nbnd = 0;
	const SiftStarDim *orig_rdim = m->u->pipe->dim[m->range_dim];
	SiftStarDim sub_month;
	SiftStarDim sub_day;
	uint32		m_ord[MAP_RANGE_MD_PERIODS];
	int64		m_lo[MAP_RANGE_MD_PERIODS];
	int64		m_hi[MAP_RANGE_MD_PERIODS];
	int64		m_max[MAP_RANGE_MD_PERIODS * 2];
	uint32		d_ord[MAP_RANGE_MD_BOUNDARY];
	int64		d_lo[MAP_RANGE_MD_BOUNDARY];
	int64		d_hi[MAP_RANGE_MD_BOUNDARY];
	int64		d_max[MAP_RANGE_MD_TREE];
	bool		orig_use_vq_cells = m->use_vq_cells;
	bool		orig_use_month_cells = m->use_month_cells;
	bool		orig_has_const_month = m->has_const_month;
	int64		orig_const_month = m->const_month;
	MapCombineSpan saved[2];
	bool		raw_day = false;
	bool		ok;

	if (!map_find_month_day_stored(m, m->range_leaf, &month_stored, &month_idx, &day_stored, &day_idx))
		return false;
	month_rec = sift_preagg_stored_elem_record(month_stored, o);
	day_rec = sift_preagg_stored_elem_record(day_stored, o);
	if (month_rec == NULL || day_rec == NULL)
		return false;
	{
		MapStoredPartCache *month_ce = sift_agg_map_part_cache_at(m, month_stored, month_idx);

		if (sift_agg_map_budget_rec_rejects(m, month_ce, o, month_rec) ||
			sift_agg_map_preopen_budget_rejects(m, o, month_stored, month_ce, month_rec))
		{
			*miss_reason = "cube_cost_exceeds_raw";
			*miss_fixable = false;
			return false;
		}
	}
	for (int i = 0; i < rsplit->ninterior; i++)
		if (rz == NULL || (rz->max >= rsplit->interior[i].lo && rz->min <= rsplit->interior[i].hi))
			int_spans[nint++] = rsplit->interior[i];
	for (int i = 0; i < rsplit->nboundary; i++)
		if (rz == NULL || (rz->max >= rsplit->boundary[i].lo && rz->min <= rsplit->boundary[i].hi))
			bnd_spans[nbnd++] = rsplit->boundary[i];
	if (nint == 0 || nbnd == 0)
		return false;

	SiftF2GranOffer sub_o = *o;
	SiftColPred *preds = (SiftColPred *) m->u->ps.pred;
	const int	npred = m->u->ps.npred;
	SiftColPred *orig_preds = NULL;
	SiftColValue tmp_lo = {0};
	SiftColValue tmp_hi = {0};
	bool		rewrote_preds;

	sift_agg_map_build_sub_rdim(orig_rdim, int_spans, nint, &sub_month, m_ord, m_lo, m_hi, m_max);
	sift_agg_map_build_sub_rdim(orig_rdim, bnd_spans, nbnd, &sub_day, d_ord, d_lo, d_hi, d_max);

	MemoryContextReset(m->gcx);
	rewrote_preds = sift_agg_map_narrow_range_preds(m->gcx, o, preds, npred, m->range_leaf,
													sub_month.hull_min, sub_month.hull_max,
													&tmp_lo, &tmp_hi, &sub_o, &orig_preds);
	m->u->pipe->dim[m->range_dim] = &sub_month;
	m->preds_checked = false;
	ok = bind_payload_cb(m, &sub_o, month_stored, month_idx, month_rec, NULL) &&
		sift_agg_map_prepare_bound(m, &sub_o, &saved[0], miss_reason, miss_fixable);
	if (rewrote_preds)
		memcpy(preds, orig_preds, sizeof(SiftColPred) * npred);
	if (!ok)
	{
		m->u->pipe->dim[m->range_dim] = orig_rdim;
		m->preds_checked = false;
		m->use_vq_cells = orig_use_vq_cells;
		m->use_month_cells = orig_use_month_cells;
		m->has_const_month = orig_has_const_month;
		m->const_month = orig_const_month;
		return false;
	}
	m->u->pipe->dim[m->range_dim] = &sub_day;
	m->preds_checked = false;
	if (!bind_payload_cb(m, o, day_stored, day_idx, day_rec, NULL) ||
		!sift_agg_map_prepare_bound(m, o, &saved[1], miss_reason, miss_fixable))
		raw_day = true;
	m->u->pipe->dim[m->range_dim] = orig_rdim;
	m->preds_checked = false;

	sift_agg_map_apply_bound(m, o, &saved[0]);
	if (saved[0].pb.stored != NULL)
		sift_preagg_stored_scan(saved[0].pb.stored);
	if (raw_day)
	{
		m->u->pipe->dim[m->range_dim] = &sub_day;
		map_fold_raw_range(m, o);
		m->u->pipe->dim[m->range_dim] = orig_rdim;
	}
	else
	{
		sift_agg_map_apply_bound(m, o, &saved[1]);
		if (saved[1].pb.stored != NULL)
			sift_preagg_stored_scan(saved[1].pb.stored);
	}
	sift_preagg_note_elem_hit(saved[0].pb.stored, o, saved[0].pb.cube, m->u->stats);
	return true;
}

static bool
map_try_combine_month_day(SiftAggMapPreagg *m, const SiftF2GranOffer *o,
						  MapPreaggTryFn try_fn, const char **miss_reason, bool *miss_fixable)
{
	int			lo_idx, hi_idx, date_leaf;
	SiftPreaggMonthDaySplit split;
	SiftPreaggStored *month_stored = NULL;
	SiftPreaggStored *day_stored = NULL;
	int			month_idx = -1;
	int			day_idx = -1;
	const SiftDerivedRecord *month_rec;
	const SiftDerivedRecord *day_rec;
	SiftColPred *preds;
	SiftColPred	orig_lo, orig_hi;
	SiftColValue tmp_lo = {0};
	SiftColValue tmp_hi = {0};
	MapDateSpan	spans[3];
	int			nspans = 0;
	bool		ok = false;

	if (!map_find_date_span(m, o, &lo_idx, &hi_idx, &date_leaf, &split))
		return false;
	if (!sift_agg_map_month_day_split_ok(&split))
		return false;
	if (!map_find_month_day_stored(m, date_leaf, &month_stored, &month_idx, &day_stored, &day_idx))
		return false;
	month_rec = sift_preagg_stored_elem_record(month_stored, o);
	day_rec = sift_preagg_stored_elem_record(day_stored, o);
	if (month_rec == NULL || day_rec == NULL)
		return false;
	{
		MapStoredPartCache *month_ce = sift_agg_map_part_cache_at(m, month_stored, month_idx);

		if (sift_agg_map_budget_rec_rejects(m, month_ce, o, month_rec) ||
			sift_agg_map_preopen_budget_rejects(m, o, month_stored, month_ce, month_rec))
		{
			*miss_reason = "cube_cost_exceeds_raw";
			*miss_fixable = false;
			return false;
		}
	}
	const bool	same_preds = o->npreds == m->u->ps.npred && lo_idx >= 0 && lo_idx < o->npreds &&
		hi_idx >= 0 && hi_idx < o->npreds;
	const bool	has_date_zone = same_preds && o->zones != NULL &&
		o->zones[lo_idx] != NULL && !(o->zones[lo_idx]->flags & SIFT_ZONE_NONE) &&
		(o->exceptions == NULL || !o->exceptions[lo_idx]);
	const int64 gmin = has_date_zone ? o->zones[lo_idx]->min : 0;
	const int64 gmax = has_date_zone ? o->zones[lo_idx]->max : 0;

	if (!has_date_zone || (gmax >= split.interior_lo && gmin <= split.interior_hi))
		spans[nspans++] = (MapDateSpan) {split.interior_lo, split.interior_hi, true};
	for (int i = 0; i < split.nboundary && nspans < (int) lengthof(spans); i++)
		if (!has_date_zone || (gmax >= split.boundary[i].lo && gmin <= split.boundary[i].hi))
			spans[nspans++] = (MapDateSpan) {split.boundary[i].lo, split.boundary[i].hi, false};
	if (nspans < 2 || !spans[0].want_month)
		return false;

	bool		orig_use_vq_cells = m->use_vq_cells;
	bool		orig_use_month_cells = m->use_month_cells;
	bool		orig_has_const_month = m->has_const_month;
	int32		orig_const_month = m->const_month;
	MapCombineSpan saved[3];
	bool		raw_span[3] = {false, false, false};
	int			nprepared = 0;
	int			last_cube = -1;
	SiftF2GranOffer sub_o = *o;

	preds = (SiftColPred *) m->u->ps.pred;
	orig_lo = preds[lo_idx];
	orig_hi = preds[hi_idx];
	preds[lo_idx].op = SIFT_COLOP_GE;
	preds[lo_idx].vals = &tmp_lo;
	preds[hi_idx].op = SIFT_COLOP_LE;
	preds[hi_idx].vals = &tmp_hi;

	/*
	 * Read and validate every span once into m->gcx before folding any of
	 * them into pipe->group so a failure on a later span never leaves an
	 * earlier span folded for the fallback path to count again. When a
	 * boundary edge-day span cannot use the day cube, fold that sub-range
	 * from the raw granule after the month span is applied.
	 */
	MemoryContextReset(m->gcx);
	/* Narrowed date sub-spans invalidate outer rows_pass and date decided flags. */
	sub_o.rows_pass = false;
	if (same_preds && o->decided != NULL)
	{
		bool	   *sub_decided = MemoryContextAlloc(m->gcx, sizeof(bool) * o->npreds);

		memcpy(sub_decided, o->decided, sizeof(bool) * o->npreds);
		sub_decided[lo_idx] = false;
		sub_decided[hi_idx] = false;
		sub_o.decided = sub_decided;
	}
	ok = true;
	for (int s = 0; s < nspans; s++)
	{
		SiftPreaggStored *st = spans[s].want_month ? month_stored : day_stored;
		int			st_idx = spans[s].want_month ? month_idx : day_idx;
		const SiftDerivedRecord *rec = spans[s].want_month ? month_rec : day_rec;

		tmp_lo.v.i = spans[s].lo;
		tmp_hi.v.i = spans[s].hi;
		m->preds_checked = false;
		if (!bind_payload_cb(m, &sub_o, st, st_idx, rec, NULL) ||
			!sift_agg_map_prepare_bound(m, &sub_o, &saved[s], miss_reason, miss_fixable))
		{
			if (spans[s].want_month)
			{
				ok = false;
				break;
			}
			raw_span[s] = true;
			continue;
		}
		nprepared++;
		last_cube = s;
	}

	preds[lo_idx] = orig_lo;
	preds[hi_idx] = orig_hi;
	m->preds_checked = false;
	if (!ok || last_cube < 0)
	{
		for (int s = 0; s < nspans; s++)
			if (!raw_span[s] && nprepared-- > 0)
				sift_agg_map_release_bound(m, &saved[s]);
		m->use_vq_cells = orig_use_vq_cells;
		m->use_month_cells = orig_use_month_cells;
		m->has_const_month = orig_has_const_month;
		m->const_month = orig_const_month;
		return false;
	}
	for (int s = 0; s < nspans; s++)
	{
		if (raw_span[s])
		{
			map_fold_raw_span(m, o, lo_idx, hi_idx, spans[s].lo, spans[s].hi);
			continue;
		}
		sift_agg_map_apply_bound(m, o, &saved[s]);
		if (saved[s].pb.stored != NULL)
			sift_preagg_stored_scan(saved[s].pb.stored);
	}
	sift_preagg_note_elem_hit(saved[0].pb.stored, o, saved[0].pb.cube, m->u->stats);
	return true;
}

bool
sift_agg_map_bind_granule(SiftAggMapPreagg *m, const SiftF2GranOffer *o,
						  MapPreaggTryFn try_fn, const char **miss_reason, bool *miss_fixable)
{
	const bool	whole_part = o->gd == NULL;
	const bool	inline_ok = !whole_part && inline_may_have_elem_cubes(o);

	m->preds_checked = false;
	if (!m->part_bound || m->part_gen != o->desc->part_gen)
		sift_agg_map_bind_part(m, o);
	if (o->phys == NULL && !whole_part && m->lazy_stored != NIL)
		sift_agg_map_materialize_lazy_stored(m, o);
	if (m->stored == NIL && !inline_ok)
		return (m->pb.usable = false);
	if (o->phys == NULL && m->stored != NIL)
	{
		int			span_lo = -1, span_hi = -1, span_leaf = -1;
		SiftPreaggMonthDaySplit span_split;
		const bool	unaligned_date_span = map_find_date_span(m, o, &span_lo, &span_hi, &span_leaf, &span_split);
		const bool	same_preds = unaligned_date_span && o->npreds == m->u->ps.npred &&
			span_lo >= 0 && span_lo < o->npreds && span_hi >= 0 && span_hi < o->npreds;
		const bool	has_date_zone = same_preds && o->zones != NULL &&
			o->zones[span_lo] != NULL && !(o->zones[span_lo]->flags & SIFT_ZONE_NONE) &&
			(o->exceptions == NULL || !o->exceptions[span_lo]);
		bool		date_preds_zall = same_preds && o->decided != NULL &&
			o->decided[span_lo] && o->decided[span_hi];
		bool		skip_month = unaligned_date_span;
		bool		prefer_month = false;
		bool		try_combine = unaligned_date_span;
		bool		range_md = false;
		bool		has_range_zone = false;
		MapRangeMonthDaySplit rsplit;
		SiftZone	rz = {0};

		if (m->range_dim >= 0 && list_length(m->stored) + list_length(m->lazy_stored) >= 2 &&
			m->range_leaf >= 0 && m->range_leaf < o->schema->ncols &&
			o->schema->cols[m->range_leaf].type == SIFT_COLT_DATE &&
			sift_agg_map_split_range_dim(m->u->pipe->dim[m->range_dim], &rsplit))
		{
			range_md = true;
			span_leaf = m->range_leaf;
			has_range_zone = map_load_range_zone(m, o, &rz);
			sift_agg_map_classify_range_zone(m->u->pipe->dim[m->range_dim], &rsplit,
											 has_range_zone ? &rz : NULL,
											 &skip_month, &prefer_month, &try_combine);
		}

		if (!range_md && !date_preds_zall && has_date_zone && o->zones[span_lo]->nnull == 0)
		{
			const int64 gmin = o->zones[span_lo]->min;
			const int64 gmax = o->zones[span_lo]->max;
			int32		win_lo = span_split.interior_lo;
			int32		win_hi = span_split.interior_hi;

			for (int i = 0; i < span_split.nboundary; i++)
			{
				if (span_split.boundary[i].lo < win_lo)
					win_lo = span_split.boundary[i].lo;
				if (span_split.boundary[i].hi > win_hi)
					win_hi = span_split.boundary[i].hi;
			}
			date_preds_zall = gmin >= win_lo && gmax <= win_hi;
		}

		if (!range_md && date_preds_zall)
		{
			skip_month = false;
			prefer_month = true;
			try_combine = false;
		}
		else if (!range_md && has_date_zone)
		{
			const int64 gmin = o->zones[span_lo]->min;
			const int64 gmax = o->zones[span_lo]->max;
			const bool	ov_interior = gmax >= span_split.interior_lo && gmin <= span_split.interior_hi;
			bool		ov_boundary = false;

			for (int i = 0; i < span_split.nboundary; i++)
			{
				if (gmax >= span_split.boundary[i].lo && gmin <= span_split.boundary[i].hi)
				{
					ov_boundary = true;
					break;
				}
			}
			skip_month = ov_boundary;
			prefer_month = ov_interior && !ov_boundary;
			try_combine = ov_interior && ov_boundary;
		}

		if (try_combine)
		{
			if (range_md
				? map_try_combine_range_month_day(m, o, &rsplit, has_range_zone ? &rz : NULL, miss_reason, miss_fixable)
				: map_try_combine_month_day(m, o, try_fn, miss_reason, miss_fixable))
				return true;
		}
		const uint64 prev_mask = m->stored_rejected_mask | m->part_rejected_mask;
		const bool	fast_tried = m->bound && m->pb.usable && m->pb.stored != NULL &&
			!m->pb.stored->rejected &&
			!(skip_month && stored_is_month_for_leaf(m, m->pb.stored, span_leaf)) &&
			!(prefer_month && !stored_is_month_for_leaf(m, m->pb.stored, span_leaf)) &&
			sift_agg_map_stored_plan_preds_ok(m, o, m->pb.stored);
		SiftPreaggStored *const fast_stored = fast_tried ? m->pb.stored : NULL;
		const int	fast_idx = fast_tried ? m->pb.stored_idx : -1;

		if (fast_tried)
		{
			const SiftDerivedRecord *rec = sift_preagg_stored_elem_record(fast_stored, o);
			MapStoredPartCache *ce = rec != NULL ? sift_agg_map_part_cache_at(m, fast_stored, fast_idx) : NULL;

			if (rec != NULL && (sift_agg_map_budget_rec_rejects(m, ce, o, rec) ||
								sift_agg_map_preopen_budget_rejects(m, o, fast_stored, ce, rec)))
				*miss_reason = "cube_cost_exceeds_raw", *miss_fixable = false;
			else if (rec != NULL && bind_payload_cb(m, o, fast_stored, fast_idx, rec, NULL) &&
					 try_fn(m, o, miss_reason, miss_fixable))
				return true;
		}
		SIFT_LINEAR_WALK(stored_w, list_length(m->stored));
		for (int pass = prefer_month ? 0 : 1; pass < 2; pass++)
		{
			int			idx = 0;

			foreach_ptr(SiftPreaggStored, stored, m->stored)
			{
				const SiftDerivedRecord *rec;
				MapStoredPartCache *ce;
				bool		incompat = false;
				const int	cur_idx = idx++;
				const bool	is_month = (prefer_month || skip_month) && stored_is_month_for_leaf(m, stored, span_leaf);
				const bool	skip = stored->rejected || (cur_idx < 64 && ((prev_mask >> cur_idx) & 1)) ||
					(skip_month && is_month) ||
					(fast_tried && stored == fast_stored);

				if (prefer_month && ((pass == 0) != is_month))
					continue;
				SIFT_WALK_STEP(stored_w);
				if (skip || !sift_agg_map_stored_plan_preds_ok(m, o, stored))
					continue;
				if (sift_agg_map_budget_dominated(m, stored))
				{ *miss_reason = "cube_cost_exceeds_raw"; *miss_fixable = false; continue; }
				rec = sift_preagg_stored_elem_record(stored, o);
				if (rec == NULL)
					continue;
				ce = sift_agg_map_part_cache_at(m, stored, cur_idx);
				if (sift_agg_map_budget_rec_rejects(m, ce, o, rec) ||
					sift_agg_map_preopen_budget_rejects(m, o, stored, ce, rec))
				{ *miss_reason = "cube_cost_exceeds_raw"; *miss_fixable = false; continue; }
				if (bind_payload_cb(m, o, stored, cur_idx, rec, &incompat))
				{
					if (try_fn(m, o, miss_reason, miss_fixable)) return true;
					continue;
				}
				if (incompat)
				{
					stored->rejected = true;
					if (cur_idx < 64) m->stored_rejected_mask |= UINT64CONST(1) << cur_idx;
				}
			}
		}
	}
	if (!inline_ok)
	{
		if (m->pb.stored == NULL) m->pb.usable = false;
		if (!whole_part && o->phys == NULL && m->lazy_stored == NIL)
		{
			if (!has_viable_stored(m, m->stored_rejected_mask)) m->permanent_no_cube = true;
			else if (!has_viable_stored(m, m->stored_rejected_mask | m->part_rejected_mask)) m->part_no_cube = true;
		}
		return false;
	}
	if (!m->emb_checked)
	{
		bool		emb_incompat = false;
		const bool	no_emb = o->desc->level > 0 || !sift_f2_rel_has_embedded_preagg(o->rel);

		if (sift_agg_map_bind_payload(m, o, NULL, -1, NULL, &emb_incompat))
			return try_fn(m, o, miss_reason, miss_fixable);
		if (emb_incompat || (m->pb.pp == NULL && no_emb))
		{
			m->emb_checked = true; m->emb_unusable = true;
			if (o->gd != NULL && o->phys == NULL && m->lazy_stored == NIL)
			{
				if (!has_viable_stored(m, m->stored_rejected_mask)) m->permanent_no_cube = true;
				else if (!has_viable_stored(m, m->stored_rejected_mask | m->part_rejected_mask)) m->part_no_cube = true;
			}
		}
		return false;
	}
	if (m->emb_unusable)
		return false;
	return sift_agg_map_bind_payload(m, o, NULL, -1, NULL, NULL) && try_fn(m, o, miss_reason, miss_fixable);
}

static bool
has_active_lazy(const SiftAggMapPreagg *m, uint64 part_gen)
{
	foreach_ptr(MapLazyStored, cand, m->lazy_stored)
		if (!cand->opened && cand->rej_part_gen != part_gen)
			return true;
	return false;
}

bool
sift_agg_map_preagg_try_granule(void *arg, const SiftF2GranOffer *o)
{
	SiftAggMapPreagg *m = arg;
	const char *miss_reason = NULL;
	bool		miss_fixable = true;
	bool		ok;

	if (m->u->pipe->group == NULL || !sift_agg_group_takes_cells(m->u->pipe->group))
		return false;
	if (m->permanent_no_cube ||
		(m->bound && m->part_gen == o->desc->part_gen && m->part_no_cube && o->gd != NULL))
	{
		sift_preagg_note_miss(&m->misses, o->rel, "no_matching_cube", true);
		return false;
	}
	if (m->stored == NIL && !has_active_lazy(m, o->desc->part_gen) &&
		(!(o->desc->ext_flags & SIFT_PART_EXT_PREAGG) || o->gd == NULL || !(o->gd->flags & SIFT_GDESC_HAS_PREAGG)))
	{
		if (m->spec->derived_list_veto != NIL)
		{
			foreach_node(List, entry, m->spec->derived_list_veto)
			{
				const char *vr = strVal(lsecond(entry));

				if (vr != NULL && strcmp(vr, "cube_cost_exceeds_raw") == 0)
				{
					if (m->u->stats->coverage.reason[0] == '\0')
						strlcpy(m->u->stats->coverage.reason, vr, sizeof(m->u->stats->coverage.reason));
					break;
				}
			}
		}
		sift_preagg_note_miss(&m->misses, o->rel, o->desc->level == 0 ? "l0_part" : "no_preagg", true);
		return false;
	}
	if (!m->bound || m->part_gen != o->desc->part_gen || m->stored != NIL ||
		has_active_lazy(m, o->desc->part_gen) || o->gd == NULL)
		ok = sift_agg_map_bind_granule(m, o, sift_agg_map_try_bound, &miss_reason, &miss_fixable);
	else
	{
		m->preds_checked = false;
		ok = sift_agg_map_try_bound(m, o, &miss_reason, &miss_fixable);
	}
	if (!ok)
		sift_agg_map_note_miss(m, o, miss_reason, miss_fixable);
	return ok;
}

const SiftPlanSnapshot *
sift_agg_map_preagg_cover(SiftAggMapPreagg *m, Snapshot snap, const uint64 **skip, int *nskip)
{
	if (m == NULL || m->stored == NIL || !sift_agg_group_takes_cells(m->u->pipe->group))
		return NULL;
	return sift_preagg_cover_parts(m->u->vet.heap, m->u->host, snap, m->u->ps.router, m->stored, skip, nskip,
								   sift_agg_map_preagg_try_granule, m);
}

SiftAggMapPreagg *
sift_agg_map_preagg_begin(UnRun *u)
{
	const SiftAggSpec *spec = u->spec;
	SiftAggMapPreagg *m;
	const int	nn_col = sift_agg_map_notnull_col(spec);
	SiftAggElemEval *eev = nn_col < 0 ? u->eev : NULL;
	SiftTwoExtPlan list_ext = {0};
	bool		is_list_lookup = false;
	uint64		dims;
	uint32		common_mask = ~UINT32_C(0);

	if (u->where_empty || (u->pipe->sink != NULL && u->pipe->sink != sift_f2_unnest_scope_sink) || u->pipe->rows != NULL ||
		(u->x->where != NIL && !u->where_preds))
		return NULL;
	if (!sift_agg_map_preagg_spec_ok(spec, eev, &dims))
	{
		if (!sift_agg_map_list_lookup_init(u, spec, eev, &dims, &list_ext))
			return NULL;
		is_list_lookup = true;
	}
	for (int s = 0; s < spec->nsets; s++)
		common_mask &= spec->set_mask[s];
	m = palloc0(sizeof(SiftAggMapPreagg));
	*m = (SiftAggMapPreagg) {.u = u,.spec = spec,.dims = dims,.fonly = is_list_lookup ? 0 : sift_agg_elem_filter_only(spec, eev),.eev = eev,.nn_col = nn_col,
		.range_dim = -1,.range_leaf = -1,.month_key_idx = -1,.month_leaf = -1};
	if (is_list_lookup)
	{
		m->list_ext = palloc(sizeof(SiftTwoExtPlan));
		*m->list_ext = list_ext;
		if (m->list_ext->mapped_elem_quals != NIL)
		{
			m->mapped_eev = sift_agg_elem_eval_open(CurrentMemoryContext, m->list_ext->mapped_elem_quals);
			m->mapped_eev_cols = sift_agg_elem_eval_cols(m->mapped_eev);
		}
		sift_mem_init(&m->validation_mem, "sift map lookup validation", CurrentMemoryContext, true, SIFT_BUDGET_WORK_MEM, 1, 1);
		m->list_bind = (SiftDerivedListBindCtx) {
			.u = u, .ext = m->list_ext, .cache_cx = CurrentMemoryContext,
			.validation_mem = &m->validation_mem
		};
	}
	for (int j = 0; j < spec->naggs; j++)
		m->has_count_rows |= spec->agg[j].kind == SAGG_COUNT_ROWS;
	for (int d = 0; d < u->x->ndims; d++)
		if (u->x->dim[d].mode == SAGG_J_RANGE_SMALL)
		{
			m->range_dim = d;
			m->range_leaf = u->cols[u->pipe->fslot[d][0]].leaf;
			break;
		}
	for (int i = 0; i < spec->nkeys; i++)
	{
		m->rpay[i] = (m->range_dim >= 0 && spec->key[i].derive == 0 && spec->key[i].src == SAGG_SRC_DIM && spec->key[i].dim == m->range_dim) ? spec->key[i].slot : -1;
		m->dist_rpay[i] = (spec->nsets == 0 || ((common_mask >> i) & 1)) ? m->rpay[i] : -1;
		if (m->rpay[i] >= 0 && m->has_count_rows && sift_agg_key_generic(spec, &spec->key[i]))
		{
			pfree(m);
			return NULL;
		}
	}
	if (!sift_agg_map_dim_init(m))
	{
		if (m->list_ext != NULL)
			sift_mem_end(&m->validation_mem);
		sift_agg_map_dim_close(m);
		pfree(m);
		return NULL;
	}
	m->keyvec = palloc0(Max(spec->nkeys, 1) * sizeof(SiftVec *));
	m->argvec = palloc0(Max(sift_agg_spec_nvec(spec), 1) * sizeof(SiftVec *));
	if (m->range_dim >= 0)
	{
		const SiftStarDim *dim = u->pipe->dim[m->range_dim];

		for (int i = 0; i < spec->nkeys; i++)
			if (m->rpay[i] >= 0)
			{
				const SiftVecType vt = sift_agg_preagg_star_vec_type(dim, m->rpay[i]);

				m->rvalid[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
				m->rvec[i] = (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sift_gather_width(vt) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
					.valid = m->rvalid[i],.dense = true,.type = vt};
			}
	}
	if (u->ps.npred > 0)
		m->psets = sift_f2_pred_sets_new(CurrentMemoryContext, u->ps.npred);
	for (int c = 0; c < u->nel; c++)
		m->ev[c] = (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)),.dense = true,.type = u->st[0].etype[c]};
	m->dv = (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.all_valid = true,.dense = true};
	m->acc = palloc(SIFT_VEC_LEN * Max(spec->naggs, 1) * sizeof(AggAcc));
	m->dist_aggs = palloc(Max(spec->naggs, 1) * sizeof(int));
	m->dist_seen = palloc(Max(spec->naggs, 1) * sizeof(bool));
	m->pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg map preagg part");
	m->bcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg map preagg binding");
	m->payload_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg map preagg payload");
	m->gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg map preagg granule");
	sift_agg_map_open_stored(m);
	return m;
}

void
sift_agg_map_preagg_end(SiftAggMapPreagg *m)
{
	sift_preagg_report_misses(&m->misses);
	if (m->cur_derived != NULL)
	{
		sift_derived_list_unlock(m->cur_derived);
		sift_derived_list_close(m->cur_derived);
		m->cur_derived = NULL;
	}
	for (int i = 0; i < m->part_cache_n; i++)
		if (m->part_cache[i].derived != NULL)
		{
			sift_derived_list_unlock(m->part_cache[i].derived);
			sift_derived_list_close(m->part_cache[i].derived);
			m->part_cache[i].derived = NULL;
		}
	if (m->list_ext != NULL)
	{
		sift_derived_list_close_validations(m->list_bind.validations);
		sift_derived_list_close_mvcc_cache(m->list_bind.mvcc_cache);
		sift_mem_end(&m->validation_mem);
	}
	foreach_ptr(SiftPreaggStored, stored, m->stored)
		sift_preagg_stored_close(stored);
	sift_agg_map_dim_close(m);
	MemoryContextDelete(m->pcx);
	MemoryContextDelete(m->bcx);
	MemoryContextDelete(m->payload_cx);
	MemoryContextDelete(m->gcx);
}

/* The values of the dimensions of cell grp as row n of the element columns */
