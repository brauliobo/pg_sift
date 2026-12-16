#include "postgres.h"

#include "port/pg_bitutils.h"

#include "agg/settings.h"
#include "agg/star/int.h"
#include "col/f2/agg/map_preagg_contract.h"
#include "col/f2/agg/map_preagg_int.h"
#include "col/f2/agg/preagg_lattice.h"

void
sift_agg_map_dim_emit_prep(SiftAggMapPreagg *m, uint32 n)
{
	MapDimCtx  *dc = &m->dim_ctx;
	const SiftUnEmit *em = &m->u->em;

	for (int i = 0; i < dc->nattr; i++)
		em->out[dc->attr[i].slot]->len = (uint16) n;
	if (dc->month_shifted)
	{
		if (dc->month_in_jexpr)
			dc->shift_vec.len = (uint16) n;
		else
			em->out[dc->month_date_slot]->len = (uint16) n;
	}
	for (uint32 mask = dc->ldim_pay_used; mask != 0; mask &= mask - 1)
		dc->lvec[pg_rightmost_one_pos32(mask)].len = (uint16) n;
	for (uint32 mask = dc->kdim_pay_used; mask != 0; mask &= mask - 1)
		dc->kvec[pg_rightmost_one_pos32(mask)].len = (uint16) n;
}

void
sift_agg_map_dim_eval_jexpr(SiftAggMapPreagg *m, const SiftBatchSel *bs, uint32 n)
{
	MapDimCtx  *dc = &m->dim_ctx;
	const SiftUnEmit *em = &m->u->em;

	for (int j = 0; j < dc->njexpr; j++)
	{
		MapJExpr   *mj = &dc->jexpr[j];
		const SiftVec *in[SIFT_AGG_MAX_COLS];

		for (int c = 0; c < mj->nin; c++)
			in[c] = mj->src_kind[c] == MJ_SRC_ATTR ? em->out[mj->pay[c]] :
				mj->src_kind[c] == MJ_SRC_LDIM ? &dc->lvec[mj->pay[c]] :
				mj->src_kind[c] == MJ_SRC_KDIM ? &dc->kvec[mj->pay[c]] :
				&m->ev[0];
		sift_agg_pgexpr_derive(mj->pg, in, bs, &mj->out);
		if (!mj->is_jexpr)
			em->out[em->ncols + em->nel + mj->idx] = &mj->out.vec;
	}
	(void) n;
}

void
sift_agg_map_dim_build_keys(SiftAggMapPreagg *m, uint32 n)
{
	const MapDimCtx *dc = &m->dim_ctx;
	const SiftUnEmit *em = &m->u->em;
	const SiftAggPipe *p = em->pipe;

	for (int i = 0; i < m->spec->nkeys; i++)
	{
		const SiftAggCol *k = &m->spec->key[i];

		if (m->rpay[i] >= 0)
		{
			m->rvec[i].len = (uint16) n;
			m->keyvec[i] = &m->rvec[i];
		}
		else if (dc->month_shifted && dc->month_in_jexpr && i == m->month_key_idx)
			m->keyvec[i] = unconstify(SiftVec *, &dc->shift_vec);
		else if (dc->key_jexpr[i] >= 0)
			m->keyvec[i] = unconstify(SiftVec *, &dc->jexpr[dc->key_jexpr[i]].out.vec);
		else if (dc->ldim >= 0 && k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == dc->ldim)
			m->keyvec[i] = unconstify(SiftVec *, &dc->lvec[k->slot]);
		else if (dc->kdim >= 0 && k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == dc->kdim)
			m->keyvec[i] = unconstify(SiftVec *, &dc->kvec[k->slot]);
		else
			m->keyvec[i] = em->out[p->key_slot[i]];
	}
}

void
sift_agg_map_dim_batch_reset(SiftAggMapPreagg *m)
{
	const MapDimCtx *dc = &m->dim_ctx;
	const SiftUnEmit *em = &m->u->em;

	for (int i = 0; i < dc->nattr; i++)
		memset(em->out_valid[dc->attr[i].slot], 0, SIFT_VEC_WORDS * sizeof(uint64));
	if (dc->month_shifted)
	{
		if (dc->month_in_jexpr)
			memset(dc->shift_valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
		else
			memset(em->out_valid[dc->month_date_slot], 0, SIFT_VEC_WORDS * sizeof(uint64));
	}
	for (uint32 mask = dc->ldim_pay_used; mask != 0; mask &= mask - 1)
		memset(dc->lvalid[pg_rightmost_one_pos32(mask)], 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (uint32 mask = dc->kdim_pay_used; mask != 0; mask &= mask - 1)
		memset(dc->kvalid[pg_rightmost_one_pos32(mask)], 0, SIFT_VEC_WORDS * sizeof(uint64));
}

/* Zero-I/O check whether any cube in stored->plan_layout can answer o's predicates before loading ledger/payload. */
bool
sift_agg_map_stored_plan_preds_ok(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggStored *stored)
{
	const uint8 want_kind = sift_agg_preagg_fn_map(m->spec->ext->elem.fn) ? SIFT_PCUBE_ELEMENTS : SIFT_PCUBE_KIND;
	const int	npred = m->u->ps.npred;
	const SiftColPred *preds = m->u->ps.pred;
	Bitmapset  *implied;
	bool		any_ok = false;

	if (stored->plan_layout.ncubes <= 0)
		return false;
	if (npred == 0 || o->rows_pass)
	{
		for (int c = 0; c < stored->plan_layout.ncubes; c++)
			if ((stored->plan_layout.cube[c].flags & SIFT_PCUBE_KIND) == want_kind)
				return true;
		return false;
	}
	implied = RelationGetIndexPredicate(stored->index) != NIL ?
		sift_preagg_stored_implied_preds(stored, o->rel, o->schema, preds, npred) : NULL;
	for (int c = 0; c < stored->plan_layout.ncubes && !any_ok; c++)
	{
		const SiftPreaggCubeDesc *cd = &stored->plan_layout.cube[c];
		bool		cube_ok = true;

		if ((cd->flags & SIFT_PCUBE_KIND) != want_kind)
			continue;
		for (int k = 0; k < npred; k++)
		{
			const SiftColPred *p = &preds[k];
			const int	phys = sift_f2_offer_leaf(o, p->col);
			const SiftColDef *d = &o->schema->cols[p->col];
			bool		ok = bms_is_member(k, implied);

			for (int dim = 0; !ok && dim < cd->ndims; dim++)
				if (cd->dim_leaf[dim] == phys && sift_agg_preagg_pred_on_dim(d, p, cd->dim_kind[dim]))
					ok = true;
			if (!ok && o->gd != NULL)
			{
				if (o->preds == preds && k < o->npreds)
				{
					if (o->decided != NULL && o->decided[k])
						ok = true;
					else if (o->zones != NULL)
					{
						const bool	zexc = o->exceptions != NULL ? o->exceptions[k] : false;

						ok = o->zones[k] != NULL &&
							sift_f2_zone_verdict(d, p, o->zones[k], o->gd->nrows, zexc, &m->psets[k]) == Z_ALL;
					}
					else
						ok = true;
				}
				else
					ok = true;
			}
			if (!ok)
			{
				cube_ok = false;
				break;
			}
		}
		if (cube_ok)
			any_ok = true;
	}
	if (implied != NULL)
		bms_free(implied);
	return any_ok;
}

static void
tighten_i64_bound(SiftPreaggReadSpec *spec, int d, int64 lo, int64 hi)
{
	SiftPreaggDimBound *b = &spec->dim_bound[d];

	spec->bound_mask |= (uint16) (1u << d);
	b->require_nonnull = true;
	if (!b->has_lo || lo > b->lo)
	{
		b->lo = lo;
		b->has_lo = true;
	}
	if (!b->has_hi || hi < b->hi)
	{
		b->hi = hi;
		b->has_hi = true;
	}
}

static bool
date_span_to_dim(SiftPreaggDimKind kind, int64 dlo, int64 dhi, int64 *lo_out, int64 *hi_out)
{
	if (kind == SIFT_PDIM_INT64)
	{
		*lo_out = dlo;
		*hi_out = dhi;
		return true;
	}
	if (sift_preagg_trunc_is_date(kind))
	{
		int64		tlo = 0,
					thi = 0;

		if (kind == SIFT_PDIM_DATE_DAY)
		{
			if (!sift_calendar_date_timestamp(dlo, &tlo) || !sift_calendar_date_timestamp(dhi, &thi))
				return false;
			*lo_out = tlo;
			*hi_out = thi;
			return true;
		}
		if (kind == SIFT_PDIM_DATE_MONTH &&
			dlo >= SIFT_PAG_MONTH_DAY_MIN && dhi <= SIFT_PAG_MONTH_DAY_MAX)
		{
			bool		ok1 = false,
						ok2 = false;
			const int32 mlo = sift_agg_preagg_month_start_date(sift_pag_date_month((int32) dlo), &ok1);
			const int32 mhi = sift_agg_preagg_month_start_date(sift_pag_date_month((int32) dhi), &ok2);

			if (!ok1 || !ok2 || !sift_calendar_date_timestamp(mlo, &tlo) || !sift_calendar_date_timestamp(mhi, &thi))
				return false;
			*lo_out = tlo;
			*hi_out = thi;
			return true;
		}
		return false;
	}
	if (kind == SIFT_PDIM_MONTH && dlo >= SIFT_PAG_MONTH_DAY_MIN && dhi <= SIFT_PAG_MONTH_DAY_MAX)
	{
		*lo_out = sift_pag_date_month((int32) dlo);
		*hi_out = sift_pag_date_month((int32) dhi);
		return true;
	}
	return false;
}

static void
apply_time_spans(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, int d,
				 const int64 *src_lo, const int64 *src_hi, int nspans, SiftPreaggReadSpec *spec)
{
	const SiftPreaggDimKind kind = cd->dim_kind[d];
	int64		all_lo = PG_INT64_MAX,
				all_hi = PG_INT64_MIN;
	uint16		n = 0;

	if (d < 0 || nspans <= 0 || nspans > SIFT_PREAGG_VQUAL_MAX_SPANS)
		return;
	for (int s = 0; s < nspans; s++)
	{
		int64		lo,
					hi;

		if (!date_span_to_dim(kind, src_lo[s], src_hi[s], &lo, &hi))
			return;
		m->span_lo[n] = lo;
		m->span_hi[n] = hi;
		if (lo < all_lo)
			all_lo = lo;
		if (hi > all_hi)
			all_hi = hi;
		n++;
	}
	tighten_i64_bound(spec, d, all_lo, all_hi);
	if (n > 1 && spec->dim_bound[d].nspans == 0)
	{
		spec->dim_bound[d].nspans = n;
		spec->dim_bound[d].span_lo = m->span_lo;
		spec->dim_bound[d].span_hi = m->span_hi;
	}
}

static double
map_time_frac(const SiftAggMapPreagg *m, const MapBind *pb, const SiftF2GranOffer *o)
{
	const SiftPreaggVqual *vq = pb->eb.vq;
	double		win_days = 0.0;
	int64		all_lo = PG_INT64_MAX,
				all_hi = PG_INT64_MIN;

	if (vq != NULL && !vq->always_true && vq->nspans > 0)
	{
		for (int s = 0; s < vq->nspans; s++)
		{
			if (vq->hi[s] >= vq->lo[s])
				win_days += (double) (vq->hi[s] - vq->lo[s]) + 1.0;
			if (vq->lo[s] < all_lo)
				all_lo = vq->lo[s];
			if (vq->hi[s] > all_hi)
				all_hi = vq->hi[s];
		}
	}
	else if (m->range_dim >= 0)
	{
		const SiftStarDim *rdim = m->u->pipe->dim[m->range_dim];

		if (rdim == NULL || rdim->nrng == 0)
			return 1.0;
		for (uint32 r = 0; r < rdim->nrng; r++)
		{
			int64		lo,
						hi;

			if (!sift_star_dim_range(rdim, r, &lo, &hi))
				return 1.0;
			if (hi >= lo)
				win_days += (double) (hi - lo) + 1.0;
			if (lo < all_lo)
				all_lo = lo;
			if (hi > all_hi)
				all_hi = hi;
		}
	}
	else
		return 1.0;
	if (win_days <= 0.0)
		return 0.01;
	if (o->gd != NULL && pb->eb.vq_zones != NULL && sift_zone_has_int_range(&pb->eb.vq_zones[o->g]))
	{
		const SiftZone *z = &pb->eb.vq_zones[o->g];
		const double gdays = (double) (z->max - z->min) + 1.0;

		return gdays > 0.0 ? Min(win_days / gdays, 1.0) : 1.0;
	}
	if (all_hi >= all_lo)
		return Min(win_days / ((double) (all_hi - all_lo) + 1.0), 1.0);
	return 1.0;
}

static double
map_match_frac(const SiftAggMapPreagg *m, const MapBind *pb, const SiftF2GranOffer *o)
{
	double		frac = map_time_frac(m, pb, o);

	if (m->dim_ctx.ldim >= 0 && m->dim_ctx.ldim_has_bounds)
	{
		const double span = (double) (m->dim_ctx.ldim_max - m->dim_ctx.ldim_min) + 1.0;
		const double key_frac = span > 0.0 ? Min((double) m->dim_ctx.ldim_nkeys / span, 1.0) : 1.0;

		frac *= key_frac;
	}
	return frac < 0.01 ? 0.01 : (frac > 1.0 ? 1.0 : frac);
}

void
sift_agg_map_build_read_spec(const SiftAggMapPreagg *m_in, const SiftF2GranOffer *o,
							 const SiftPreaggCubeDesc *cd, SiftPreaggReadSpec *spec)
{
	SiftAggMapPreagg *m = unconstify(SiftAggMapPreagg *, m_in);
	const MapBind *pb = &m->pb;
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;

	const int	fixed_dims[] = {
		pb->key_dim, pb->nn_dim, pb->eb.vq_month_dim, pb->eb.range_month_dim,
		pb->eb.month_key_dim, pb->pbind.nf_dim,
		pb->scope.mode != SIFT_PSCOPE_NONE ? pb->scope.scope_dim : -1
	};

	memset(spec, 0, sizeof(*spec));
	for (int c = 0; c < m->u->nel; c++)
		if (((m->dims >> c) & 1) && pb->cdim[c] >= 0)
			spec->dim_mask |= (uint16) (1u << pb->cdim[c]);
	for (size_t i = 0; i < lengthof(fixed_dims); i++)
		if (fixed_dims[i] >= 0)
			spec->dim_mask |= (uint16) (1u << fixed_dims[i]);
	for (int i = 0; i < m->dim_ctx.nreq; i++)
		if (pb->db.req[i].dim >= 0)
			spec->dim_mask |= (uint16) (1u << pb->db.req[i].dim);
	for (int k = 0; k < m->u->ps.npred; k++)
	{
		const int	d = pb->eb.pred_dim[k];

		if (d >= 0)
		{
			spec->dim_mask |= (uint16) (1u << d);
			if (!o->rows_pass)
				sift_agg_preagg_apply_pred_bound(cd, pb->dict, d, &m->u->ps.pred[k], spec);
		}
	}
	if (pb->eb.vq != NULL)
		for (int k = 0; k < pb->eb.vq->nexcl; k++)
			if (pb->eb.excl_dim[k] >= 0)
				spec->dim_mask |= (uint16) (1u << pb->eb.excl_dim[k]);
	if (pb->eb.vq != NULL && !pb->eb.vq->always_true && pb->eb.vq->nspans > 0 && pb->eb.vq_month_dim >= 0)
		apply_time_spans(m, cd, pb->eb.vq_month_dim, pb->eb.vq->lo, pb->eb.vq->hi, pb->eb.vq->nspans, spec);
	else if (m->range_dim >= 0 && pb->eb.range_month_dim >= 0)
	{
		const SiftStarDim *rdim = m->u->pipe->dim[m->range_dim];

		if (rdim != NULL && rdim->nrng > 0 && rdim->nrng <= SIFT_PREAGG_VQUAL_MAX_SPANS)
		{
			int64		rlo[SIFT_PREAGG_VQUAL_MAX_SPANS];
			int64		rhi[SIFT_PREAGG_VQUAL_MAX_SPANS];
			bool		ok = true;

			for (uint32 r = 0; r < rdim->nrng; r++)
				if (!sift_star_dim_range(rdim, r, &rlo[r], &rhi[r]))
				{
					ok = false;
					break;
				}
			if (ok)
				apply_time_spans(m, cd, pb->eb.range_month_dim, rlo, rhi, (int) rdim->nrng, spec);
		}
	}
	if (m->dim_ctx.ldim >= 0 && m->dim_ctx.ldim_req >= 0)
	{
		const int	ld = pb->db.req[m->dim_ctx.ldim_req].dim;

		if (ld >= 0 && cd->dim_kind[ld] == SIFT_PDIM_INT64)
		{
			if (m->dim_ctx.ldim_has_bounds)
				tighten_i64_bound(spec, ld, m->dim_ctx.ldim_min, m->dim_ctx.ldim_max);
			else
				tighten_i64_bound(spec, ld, 1, 0);
		}
	}
	for (int j = 0; j < m->spec->naggs; j++)
	{
		const int	meas = pb->meas[j];

		if (meas >= 0 && meas < SIFT_PREAGG_MAX_MEAS)
			spec->meas_mask |= (uint16) (1u << meas);
		else if (meas < MAP_ROWS_ONLY && meas > MAP_DIST_ONLY)
			spec->dim_mask |= (uint16) (1u << (MAP_DIM_COUNT(0) - meas));
		if (pb->dist_mode[j] == DIST_SRC_DIM && pb->dist[j] >= 0)
			spec->dim_mask |= (uint16) (1u << pb->dist[j]);
		else if (pb->dist_mode[j] == DIST_SRC_LIST && pb->dist[j] >= 0)
		{
			for (int b = 0; b < nb; b++)
				if (!pb->bin_direct || cd->bin_meas == 0 || ((pb->bin_mask[j] >> b) & 1))
					spec->dist_mask |= UINT64_C(1) << (cd->bin_meas != 0 ? pb->dist[j] * (SIFT_PAG_NBINS + 1) + b : pb->dist[j]);
		}
	}
	if (pb->nn_meas >= 0 && pb->nn_meas < SIFT_PREAGG_MAX_MEAS)
		spec->meas_mask |= (uint16) (1u << pb->nn_meas);
	if ((pb->bcol >= 0 || pb->bin_direct) && cd->bin_meas != 0)
		spec->need_bins = true;
	if (pb->is_per_fact || (cd->flags & SIFT_PCUBE_PER_FACT))
		spec->need_fact = true;
	if (m->has_count_rows && m->dim_ctx.kdim >= 0)
		spec->dim_mask = (uint16) ((1u << cd->ndims) - 1u);
	if (!sift_agg_force && m->dim_ctx.ldim >= 0)
	{
		const uint64 base_rows = o->gd != NULL ? o->gd->nrows : o->desc->nrows;

		spec->max_stored_work = sift_preagg_elem_raw_budget(base_rows, map_match_frac(m, pb, o), pb->has_dist, false);
		spec->cell_work = sift_preagg_elem_cube_per_cell(cd, pb->has_dist);
	}
}

MapStoredPartCache *
sift_agg_map_part_cache_at(SiftAggMapPreagg *m, SiftPreaggStored *stored, int idx)
{
	MapStoredPartCache *ce;

	if (m->part_cache == NULL || idx < 0 || idx >= m->part_cache_n)
		return NULL;
	ce = &m->part_cache[idx];
	if (ce->cx == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(m->pcx);

		ce->stored = stored;
		ce->cx = sift_mem_allocset_create(m->pcx, "sift agg map stored part");
		MemoryContextSwitchTo(old);
	}
	return ce;
}

static bool
cube_dims_superset(const SiftPreaggCubeDesc *sup, const SiftPreaggCubeDesc *sub)
{
	if ((sup->flags & SIFT_PCUBE_KIND) != (sub->flags & SIFT_PCUBE_KIND) ||
		((sub->flags & SIFT_PCUBE_PER_FACT) && !(sup->flags & SIFT_PCUBE_PER_FACT)) ||
		sup->ndims < sub->ndims || sup->ndims == 0 || sub->ndims == 0 ||
		sup->dim_leaf[0] != sub->dim_leaf[0] || sup->dim_kind[0] != sub->dim_kind[0])
		return false;
	for (int i = 0; i < sub->ndims; i++)
	{
		const int	j = sift_agg_preagg_find_dim(sup, sub->dim_leaf[i]);

		if (j < 0 || sup->dim_kind[j] != sub->dim_kind[i])
			return false;
	}
	return true;
}

bool
sift_agg_map_budget_dominated(const SiftAggMapPreagg *m, const SiftPreaggStored *stored)
{
	if (m->dim_ctx.ldim < 0 || sift_agg_force || stored == NULL || stored->plan_layout.ncubes <= 0 ||
		RelationGetIndexPredicate(stored->index) != NIL)
		return false;
	for (int c = 0; c < stored->plan_layout.ncubes; c++)
	{
		const SiftPreaggCubeDesc *sup = &stored->plan_layout.cube[c];
		bool		dom = false;

		for (int i = 0; i < m->part_cache_n && !dom; i++)
		{
			const MapStoredPartCache *ce = &m->part_cache[i];
			const SiftPreaggCubeDesc *sub;

			if (!ce->has_budget_rej || !ce->rej_all_blocks || ce->pb.pp == NULL || ce->stored == stored)
				continue;
			sub = &ce->pb.pp->cube[ce->pb.cube];
			if (!cube_dims_superset(sup, sub))
				continue;
			/* Ensure no extra query predicate exists on a dim of sup that sub lacked. */
			dom = true;
			for (int k = 0; k < m->u->ps.npred && dom; k++)
			{
				const int	col = m->u->ps.pred[k].col;

				if (sift_agg_preagg_find_dim(sub, col) < 0 && sift_agg_preagg_find_dim(sup, col) >= 0)
					dom = false;
			}
		}
		if (!dom)
			return false;
	}
	return true;
}

bool
sift_agg_map_budget_rec_rejects(const SiftAggMapPreagg *m, const MapStoredPartCache *ce,
								const SiftF2GranOffer *o, const SiftDerivedRecord *rec)
{
	uint64		base_rows;
	double		budget;

	if (ce == NULL || !ce->has_budget_rej || !ce->rej_all_blocks || ce->rej_part_nbytes == 0 ||
		rec == NULL || rec->part.nbytes == 0 || m->dim_ctx.ldim < 0 || sift_agg_force ||
		rec->link.derived_gen == ce->derived_gen)
		return false;
	base_rows = o->gd != NULL ? o->gd->nrows : o->desc->nrows;
	budget = sift_preagg_elem_raw_budget(base_rows, map_match_frac(m, &ce->pb, o), ce->rej_has_dist, false);
	return rec->part.nbytes >= ce->rej_part_nbytes / 2 &&
		(double) rec->part.nbytes * (ce->rej_work / (double) ce->rej_part_nbytes) >= budget * 2.0;
}

bool
sift_agg_map_budget_dir_rejects(const MapStoredPartCache *ce, Relation rel,
								const SiftPreaggPart *pp, int cube, uint32 slot,
								const SiftPreaggReadSpec *rspec)
{
	uint64		wlen;

	if (ce == NULL || !ce->has_budget_rej || rspec->max_stored_work <= 0.0 ||
		ce->rej_wlen == 0 || !ce->rej_all_blocks || (rspec->bound_mask & ~ce->rej_bound_mask) != 0)
		return false;
	wlen = sift_preagg_gran_wire_len(rel, pp, cube, slot);
	return wlen >= ce->rej_wlen / 2 &&
		(double) wlen * (ce->rej_work / (double) ce->rej_wlen) >= rspec->max_stored_work * 2.0;
}

void
sift_agg_map_budget_note_reject(MapStoredPartCache *ce, uint64 part_nbytes, uint64 wlen, double work,
								uint16 bound_mask, bool all_blocks, bool has_dist)
{
	if (ce == NULL || wlen == 0 || work <= 0.0)
		return;
	ce->has_budget_rej = true;
	ce->rej_part_nbytes = part_nbytes;
	ce->rej_wlen = wlen;
	ce->rej_work = work;
	ce->rej_bound_mask = bound_mask;
	ce->rej_all_blocks = all_blocks;
	ce->rej_has_dist = has_dist;
}

bool
sift_agg_map_read_soa_gran(SiftAggMapPreagg *m, const SiftF2GranOffer *o,
						   const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran)
{
	const MapBind *pb = &m->pb;
	Relation	rel = pb->stored != NULL ? pb->stored->index : o->rel;
	const uint32 slot = sift_preagg_stored_slot(pb->record, o->g);
	SiftPreaggReadSpec rspec;
	bool		budget_exceeded = false,
				all_blocks = false;
	uint64		wlen = 0;
	double		work = 0.0;

	sift_agg_map_build_read_spec(m, o, cd, &rspec);
	if (sift_agg_map_budget_dir_rejects(m->cur_cache, rel, pb->pp, pb->cube, slot, &rspec))
		return false;
	rspec.budget_exceeded = &budget_exceeded;
	rspec.slice_wlen = &wlen;
	rspec.budget_work = &work;
	rspec.budget_all_blocks = &all_blocks;
	sift_preagg_gran_read_projected(rel, pb->pp, pb->cube, slot, &rspec, gran);
	if (budget_exceeded)
	{
		sift_agg_map_budget_note_reject(m->cur_cache, pb->record != NULL ? pb->record->part.nbytes : 0,
										wlen, work, rspec.bound_mask, all_blocks, pb->has_dist);
		return false;
	}
	return true;
}

void
sift_agg_map_sort_stored(SiftAggMapPreagg *m, Relation heap, Relation base)
{
	int			req_leaves[SIFT_AGG_MAX_KEYS * 2 + 2];
	bool		req_is_str[SIFT_AGG_MAX_KEYS * 2 + 2];
	bool		req_month_inv[SIFT_AGG_MAX_KEYS * 2 + 2];
	int			nreq = 0;
	const SiftStarDim *rdim = m->range_dim >= 0 ? m->u->pipe->dim[m->range_dim] : NULL;
	SiftPreaggCovReq req;

	for (int i = 0; i < m->dim_ctx.nreq; i++)
	{
		req_leaves[nreq] = m->dim_ctx.req[i].raw_leaf;
		req_is_str[nreq] = m->dim_ctx.req[i].is_str;
		req_month_inv[nreq] = m->dim_ctx.req[i].month_inv;
		nreq++;
	}
	if (m->spec->scope_weights != NULL && m->u->scope_col >= 0 && m->u->cols[m->u->scope_col].leaf >= 0)
	{
		req_leaves[nreq] = m->u->cols[m->u->scope_col].leaf;
		req_is_str[nreq] = m->u->pipe->type[m->u->scope_col] == SVEC_STRVIEW;
		req_month_inv[nreq] = false;
		nreq++;
	}
	req = (SiftPreaggCovReq) {
		.preds = m->u->ps.pred, .npred = m->u->ps.npred,
		.req_leaves = req_leaves, .req_is_str = req_is_str, .req_month_inv = req_month_inv, .nreq = nreq,
		.range_leaf = m->range_leaf, .range_month_aligned = sift_agg_preagg_range_month_aligned(rdim),
		.month_leaf = m->month_leaf, .cal_stride = m->cal_stride, .cal_date_source = m->cal_date_source
	};
	sift_preagg_stored_sort(m->stored, sift_agg_map_preagg_preferred(m->spec), heap, base, &req);
}

void
sift_agg_map_bind_part(SiftAggMapPreagg *m, const SiftF2GranOffer *o)
{
	const int	nstored = list_length(m->stored) + list_length(m->lazy_stored);

	MemoryContextDeleteChildren(m->pcx);
	MemoryContextReset(m->pcx);
	MemoryContextReset(m->bcx);
	if (nstored > 0)
	{
		MemoryContext old = MemoryContextSwitchTo(m->pcx);

		m->part_cache = palloc0(nstored * sizeof(*m->part_cache));
		m->part_cache_n = nstored;
		MemoryContextSwitchTo(old);
	}
	else
	{
		m->part_cache = NULL;
		m->part_cache_n = 0;
	}
	m->cur_cache = NULL;
	m->match_rows = NULL;
	m->match_cap = 0;
	m->part_bound = true;
	m->part_exc_loaded = false;
	m->bound = false;
	m->part_rejected_mask = 0;
	m->part_no_cube = false;
	m->emb_checked = false;
	m->emb_unusable = false;
	m->part_gen = o->desc->part_gen;
	m->part_preds = (SiftPreaggPredBind) {.nf_dim = -1,.nf_want = 2};
}

void
sift_agg_map_note_miss(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const char *miss_reason, bool miss_fixable)
{
	const char *why = miss_reason != NULL ? miss_reason : (o->patch != NULL ? "col_delta_patch" : "no_matching_cube");

	sift_preagg_note_miss(&m->misses, o->rel, why, miss_reason != NULL ? miss_fixable : (o->patch == NULL));
	if (m->stored != NIL || OidIsValid(m->spec->derived_preagg))
	{
		m->u->stats->coverage.residual++;
		if (m->u->stats->coverage.reason[0] == '\0')
			strlcpy(m->u->stats->coverage.reason, why, sizeof(m->u->stats->coverage.reason));
	}
}
