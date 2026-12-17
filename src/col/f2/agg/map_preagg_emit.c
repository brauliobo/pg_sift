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

bool
sift_agg_map_plan_calendar_ok(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd)
{
	const SiftStarDim *rdim;
	int			rmd;
	uint32		nmatch = 0;

	if (m->range_dim < 0 || o->gd == NULL)
		return true;
	rdim = m->u->pipe->dim[m->range_dim];
	if (rdim == NULL || sift_agg_preagg_range_month_aligned(rdim))
		return true;
	rmd = sift_agg_preagg_find_cal_dim(o, cd, m->range_leaf, sift_f2_offer_leaf(o, m->range_leaf),
									   SIFT_DATEBIN_MONTH, 0, true);
	if (rmd >= 0 && sift_agg_preagg_date_day_dim(cd->dim_kind[rmd]))
		return true;
	if (!m->part_exc_loaded)
	{
		uint64		len;
		MemoryContext exc_old = MemoryContextSwitchTo(m->pcx);

		m->part_preds.exc = sift_part_read_section(o->rel, o->part, SEC_VARIANT_EXC, &len);
		m->part_preds.nexc = m->part_preds.exc != NULL ? (int) (len / sizeof(*m->part_preds.exc)) : 0;
		m->part_exc_loaded = true;
		MemoryContextSwitchTo(exc_old);
	}
	return sift_agg_preagg_range_match_month(o, m->pcx, rdim, m->range_leaf, cd, rmd,
											 &m->part_preds, m->has_count_rows,
											 m->has_count_rows ? m->dist_rpay : m->rpay, m->spec->nkeys,
											 NULL, &m->match_rows, &m->match_cap, &nmatch);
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
			if ((stored->plan_layout.cube[c].flags & SIFT_PCUBE_KIND) == want_kind &&
				sift_agg_map_plan_calendar_ok(m, o, &stored->plan_layout.cube[c]))
				return true;
		return false;
	}
	implied = RelationGetIndexPredicate(stored->index) != NIL ?
		sift_preagg_stored_implied_preds(stored, o->rel, o->schema, preds, npred) : NULL;
	for (int c = 0; c < stored->plan_layout.ncubes && !any_ok; c++)
	{
		const SiftPreaggCubeDesc *cd = &stored->plan_layout.cube[c];
		bool		cube_ok = true;

		if ((cd->flags & SIFT_PCUBE_KIND) != want_kind || !sift_agg_map_plan_calendar_ok(m, o, cd))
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

#define MAP_LDIM_ZONES_MAX_BYTES	(64u * 1024u)

static bool
offer_int_zone_at(SiftAggMapPreagg *m, const SiftF2GranOffer *o, int phys, uint32 g, SiftZone *out)
{
	const SiftSecDirEntry *zs;
	int			slot = -1;

	if (o == NULL || o->part == NULL || o->gd == NULL || phys < 0 || g >= o->part->hdr.ngranules)
		return false;
	for (int i = 0; i < (int) lengthof(m->zone_cache); i++)
		if (m->zone_cache_loaded[i] && m->zone_cache_leaf[i] == phys)
			return m->zone_cache[i] != NULL && (*out = m->zone_cache[i][g], sift_zone_has_int_range(out));
		else if (!m->zone_cache_loaded[i] && slot < 0)
			slot = i;
	if ((zs = sift_part_section(o->part, SEC_ZONES)) == NULL)
		return false;
	if ((zs->flags & SIFT_SEC_FLAG_INLINE) != 0)
	{
		const uint64 off = ((uint64) phys * o->part->hdr.ngranules + g) * sizeof(SiftZone);

		if (off + sizeof(SiftZone) > zs->len)
			return false;
		sift_part_read_section_bytes(o->rel, o->part, zs, off, sizeof(SiftZone), out);
		return sift_zone_has_int_range(out);
	}
	if ((uint64) o->part->hdr.ngranules * sizeof(SiftZone) > MAP_LDIM_ZONES_MAX_BYTES)
		return false;
	slot = slot < 0 ? (int) lengthof(m->zone_cache) - 1 : slot;
	m->zone_cache[slot] = sift_agg_preagg_read_zones(o, m->pcx, phys);
	m->zone_cache_leaf[slot] = phys;
	m->zone_cache_loaded[slot] = true;
	return m->zone_cache[slot] != NULL && (*out = m->zone_cache[slot][g], sift_zone_has_int_range(out));
}

static inline bool
offer_int_zone(SiftAggMapPreagg *m, const SiftF2GranOffer *o, int phys, SiftZone *out)
{
	return offer_int_zone_at(m, o, phys, o != NULL ? o->g : 0, out);
}

static bool
offer_dim_zones_overlap(SiftAggMapPreagg *m, const SiftF2GranOffer *o, int phys)
{
	SiftZone	z0,
				zn;

	if (o == NULL || o->part == NULL || o->part->hdr.ngranules < 2)
		return false;
	return offer_int_zone_at(m, o, phys, 0, &z0) &&
		offer_int_zone_at(m, o, phys, o->part->hdr.ngranules - 1, &zn) &&
		z0.min <= zn.max && zn.min <= z0.max;
}

static double
map_time_frac(const SiftAggMapPreagg *m_in, const MapBind *pb, const SiftF2GranOffer *o,
			  bool use_gran_zone, bool *covers_gran_out)
{
	SiftAggMapPreagg *m = unconstify(SiftAggMapPreagg *, m_in);
	const SiftPreaggVqual *vq = pb != NULL ? pb->eb.vq : NULL;
	int64		slo[SIFT_PREAGG_VQUAL_MAX_SPANS],
				shi[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int			nspans = 0;
	double		win_days = 0.0;
	int64		all_lo = PG_INT64_MAX,
				all_hi = PG_INT64_MIN;
	SiftZone	z = {0};
	bool		has_z = false;

	if (covers_gran_out != NULL)
		*covers_gran_out = false;
	if (vq != NULL && !vq->always_true && vq->nspans > 0)
		for (int s = 0; s < vq->nspans && nspans < SIFT_PREAGG_VQUAL_MAX_SPANS; s++)
			slo[nspans] = vq->lo[s], shi[nspans++] = vq->hi[s];
	else if (m->range_dim >= 0)
	{
		const SiftStarDim *rdim = m->u->pipe->dim[m->range_dim];

		if (rdim == NULL || rdim->nrng == 0)
			return 1.0;
		for (uint32 r = 0; r < rdim->nrng && nspans < SIFT_PREAGG_VQUAL_MAX_SPANS; r++)
		{
			if (!sift_star_dim_range(rdim, r, &slo[nspans], &shi[nspans]))
				return 1.0;
			nspans++;
		}
	}
	else
		return 1.0;
	for (int s = 0; s < nspans; s++)
	{
		if (shi[s] >= slo[s])
			win_days += (double) (shi[s] - slo[s]) + 1.0;
		if (slo[s] < all_lo)
			all_lo = slo[s];
		if (shi[s] > all_hi)
			all_hi = shi[s];
	}
	if (win_days <= 0.0)
		return 0.01;
	if (o->gd != NULL && pb != NULL && pb->eb.vq_zones != NULL && sift_zone_has_int_range(&pb->eb.vq_zones[o->g]))
		z = pb->eb.vq_zones[o->g], has_z = true;
	else if (use_gran_zone && o->gd != NULL && m->range_leaf >= 0)
		has_z = offer_int_zone(m, o, sift_f2_offer_leaf(o, m->range_leaf), &z);
	if (has_z)
	{
		const double gdays = (double) (z.max - z.min) + 1.0;
		double		ov = 0.0;

		for (int s = 0; s < nspans; s++)
		{
			const int64 clo = Max(slo[s], z.min),
						chi = Min(shi[s], z.max);

			if (chi >= clo)
				ov += (double) (chi - clo) + 1.0;
			if (covers_gran_out != NULL && z.nnull == 0 && slo[s] <= z.min && shi[s] >= z.max)
				*covers_gran_out = true;
		}
		return gdays > 0.0 ? Min(ov / gdays, 1.0) : 1.0;
	}
	if (all_hi >= all_lo)
		return Min(win_days / ((double) (all_hi - all_lo) + 1.0), 1.0);
	return 1.0;
}

static double
map_match_frac(const SiftAggMapPreagg *m, const MapBind *pb, const SiftF2GranOffer *o)
{
	double		frac = map_time_frac(m, pb, o, false, NULL);

	if (m->dim_ctx.has_mem_filter && m->dim_ctx.mem_has_bounds)
	{
		const double span = (double) (m->dim_ctx.mem_max - m->dim_ctx.mem_min) + 1.0;
		double		key_frac = span > 0.0 ? Min((double) m->dim_ctx.mem_nkeys / span, 1.0) : 1.0;
		const int	lphys = (o != NULL && m->dim_ctx.mem_leaf >= 0) ? sift_f2_offer_leaf(o, m->dim_ctx.mem_leaf) : -1;
		SiftZone	z;

		if (lphys >= 0 && offer_int_zone(unconstify(SiftAggMapPreagg *, m), o, lphys, &z) && z.max >= z.min)
			key_frac = Max(key_frac, 1.0 / ((double) (z.max - z.min) + 1.0));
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
	const int	fixed_dims[] = {pb->key_dim, pb->nn_dim, pb->eb.vq_month_dim, pb->eb.range_month_dim,
		pb->eb.month_key_dim, pb->pbind.nf_dim, pb->scope.mode != SIFT_PSCOPE_NONE ? pb->scope.scope_dim : -1};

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
			{
				const SiftColPred *p = &m->u->ps.pred[k];
				SiftZone	z;
				int64		lo, hi;

				sift_agg_preagg_apply_pred_bound(cd, pb->dict, d, p, spec);
				if (d == 0 && p->op == SIFT_COLOP_IN && cd->dim_kind[d] == SIFT_PDIM_INT64 &&
					offer_int_zone(m, o, cd->dim_leaf[d], &z) && sift_agg_map_in_zone_bounds(p, &z, &lo, &hi))
					tighten_i64_bound(spec, d, lo, hi);
			}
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
	if (!sift_agg_force && m->dim_ctx.has_mem_filter)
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
		ce->rej_cube = -1;
		ce->cx = sift_mem_allocset_create(m->pcx, "sift agg map stored part");
		MemoryContextSwitchTo(old);
	}
	else if (ce->stored != stored)
	{
		MemoryContext cx = ce->cx;

		MemoryContextReset(cx);
		memset(ce, 0, sizeof(*ce));
		ce->cx = cx;
		ce->stored = stored;
		ce->rej_cube = -1;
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
	if (!m->dim_ctx.has_mem_filter || sift_agg_force || stored == NULL || stored->plan_layout.ncubes <= 0 ||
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

			if (!ce->has_budget_rej || !ce->rej_all_blocks || ce->stored == stored)
				continue;
			sub = ce->pb.pp != NULL ? &ce->pb.pp->cube[ce->pb.cube] :
				(ce->stored != NULL && ce->rej_cube >= 0 && ce->rej_cube < ce->stored->plan_layout.ncubes ?
				 &ce->stored->plan_layout.cube[ce->rej_cube] : NULL);
			if (sub == NULL || !cube_dims_superset(sup, sub))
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
sift_agg_map_preopen_budget_rejects(SiftAggMapPreagg *m, const SiftF2GranOffer *o,
									SiftPreaggStored *stored, MapStoredPartCache *ce,
									const SiftDerivedRecord *rec)
{
	const uint8 want_kind = sift_agg_preagg_fn_map(m->spec->ext->elem.fn) ? SIFT_PCUBE_ELEMENTS : SIFT_PCUBE_KIND;
	const uint64 gen = rec != NULL ? rec->link.derived_gen : 0;
	uint32		slot;
	uint64		base_rows;
	bool		has_dist = false,
				any_viable = false,
				best_all_blocks = true,
				clean_all_over = true,
				time_covers_gran = false;
	const bool	is_dirty = o->dead != NULL || o->pend_hit ||
		(o->patch != NULL && stored != NULL && (o->patch->attnum_bloom & stored->att_bloom) != 0) ||
		(rec != NULL && (rec->link.src_ndead > 0 || (rec->link.flags & SIFT_DERIVED_BATCH_CD) != 0));
	const bool	need_live = stored != NULL && stored->live &&
		stored->granularity == SIFT_PREAGG_GRANULE && is_dirty;
	int			best_cube = -1;
	uint16		best_bmask = 0;
	double		budget,
				live_probe,
				time_frac,
				best_time_frac = 0.0,
				best_work = 0.0;

	if (sift_agg_force || !m->dim_ctx.has_mem_filter || stored == NULL || ce == NULL || rec == NULL ||
		gen == 0 || stored->plan_layout.ncubes <= 0 || !sift_preagg_record_covers_offer(stored, rec, o))
		return false;
	if (o->vis == SIFT_GVIS_PER_ROW)
		return false;
	if (ce->derived_gen == gen && ce->part_gen_cached != gen)
		return false;
	if (ce->part_gen_cached != gen)
	{
		MemoryContext old;

		MemoryContextReset(ce->cx);
		old = MemoryContextSwitchTo(ce->cx);
		ce->part = sift_part_open_desc(stored->index, &rec->part, sift_derived_part_id(stored->index));
		ce->counts = sift_preagg_cell_counts_read(stored->index, ce->part);
		ce->part_gen_cached = gen;
		ce->derived_gen = 0;
		ce->pb.pp = NULL;
		MemoryContextSwitchTo(old);
	}
	if (ce->counts == NULL || ce->counts->hdr.ncubes != stored->plan_layout.ncubes)
		return false;
	slot = sift_preagg_stored_slot(rec, o->g);
	if (slot >= ce->counts->hdr.ngranules)
		return false;
	for (int j = 0; j < m->spec->naggs; j++)
		if (m->spec->agg[j].kind == SAGG_COUNT_DISTINCT)
		{
			has_dist = true;
			break;
		}
	base_rows = o->gd != NULL ? o->gd->nrows : o->desc->nrows;
	time_frac = map_time_frac(m, NULL, o, true, &time_covers_gran);
	const double match_frac = map_match_frac(m, NULL, o);
	budget = sift_preagg_elem_raw_budget(base_rows, match_frac, has_dist, false);
	live_probe = need_live ? sift_preagg_elem_live_probe_work(base_rows, o->dead != NULL || o->pend_hit) : 0.0;
	if (budget <= 0.0)
		return false;
	for (int k = 0; k < stored->plan_layout.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &stored->plan_layout.cube[k];
		SiftPreaggGranCount gc;
		uint16		bmask = 0,
					zall = 0,
					eff_prunable;
		int			rd = -1,
					ld = -1;
		double		est_cells,
					work,
					hull_frac = 0.0,
					cube_tf = 0.0;
		bool		over,
					all_blocks;
		SiftMapPreaggWorkEst est;

		if ((cd->flags & SIFT_PCUBE_KIND) != want_kind)
			continue;
		if (!sift_preagg_cell_counts_get(ce->counts, k, slot, &gc) || gc.ncells == 0)
			continue;
		if (!o->rows_pass)
		{
			for (int p = 0; p < m->u->ps.npred; p++)
			{
				const int	phys = sift_f2_offer_leaf(o, m->u->ps.pred[p].col);
				const int	d = phys >= 0 ? sift_agg_preagg_find_dim(cd, phys) : -1;

				if (d >= 0)
					bmask |= (uint16) (1u << d);
			}
		}
		if (m->range_dim >= 0 && m->range_leaf >= 0)
		{
			const int	rphys = sift_f2_offer_leaf(o, m->range_leaf);

			rd = rphys >= 0 ? sift_agg_preagg_find_dim(cd, rphys) : -1;
			if (rd >= 0)
			{
				bmask |= (uint16) (1u << rd);
				if (time_covers_gran)
					zall |= (uint16) (1u << rd);
			}
		}
		if (m->dim_ctx.mem_leaf >= 0)
		{
			const int	lphys = sift_f2_offer_leaf(o, m->dim_ctx.mem_leaf);

			ld = lphys >= 0 ? sift_agg_preagg_find_dim(cd, lphys) : -1;
			if (ld >= 0 && cd->dim_kind[ld] == SIFT_PDIM_INT64)
			{
				SiftZone	z;

				bmask |= (uint16) (1u << ld);
				if (m->dim_ctx.mem_has_bounds && offer_int_zone(m, o, lphys, &z))
				{
					int64		ov_lo = Max(z.min, m->dim_ctx.mem_min), ov_hi = Min(z.max, m->dim_ctx.mem_max);
					const double gspan = (double) (z.max - z.min) + 1.0;

					if (ld == 0 && m->dim_ctx.mem_in_pred >= 0)
						(void) sift_agg_map_in_zone_bounds(&m->u->ps.pred[m->dim_ctx.mem_in_pred], &z, &ov_lo, &ov_hi);
					if (z.nnull == 0 && ((ld == 0 && ov_lo <= z.min && ov_hi >= z.max) ||
										 (ld > 0 && z.min >= m->dim_ctx.mem_min && z.max <= m->dim_ctx.mem_max)))
						zall |= (uint16) (1u << ld);
					else if (ov_hi >= ov_lo && gspan > 0.0)
						hull_frac = Min(((double) (ov_hi - ov_lo) + 1.0) / gspan, 1.0);
				}
			}
		}
		eff_prunable = (uint16) ((bmask & ~zall) & gc.prunable_dim_mask);
		if ((eff_prunable & ~(uint16) 1u) != 0 && (gc.prunable_dim_mask & 1u) != 0 &&
			cd->dim_kind[0] == SIFT_PDIM_INT64 &&
			((eff_prunable & 1u) == 0 || (ld == 0 && hull_frac > 0.0)))
		{
			SiftZone	z0;
			const uint32 est_blocks = gc.min_block_cells > 0 ? Max(gc.ncells / gc.min_block_cells, 1u) : 1u;

			if (offer_int_zone(m, o, cd->dim_leaf[0], &z0) &&
				(uint64) (z0.max - z0.min) >= (uint64) Max(est_blocks / 2u, 1u))
			{
				const bool	d0_ov = offer_dim_zones_overlap(m, o, cd->dim_leaf[0]);

				for (int d = 1; d < cd->ndims; d++)
					if (((eff_prunable >> d) & 1u) != 0 &&
						(d0_ov || offer_dim_zones_overlap(m, o, cd->dim_leaf[d])))
						eff_prunable &= (uint16) ~(1u << d);
			}
		}
		if (eff_prunable == 0)
		{
			est_cells = (double) gc.ncells;
			all_blocks = true;
		}
		else if (eff_prunable == 1u &&
				 ((rd == 0 && time_frac > 0.0 && time_frac < 1.0) || (ld == 0 && hull_frac > 0.0)))
		{
			const double frac = rd == 0 ? time_frac : hull_frac;

			est_cells = Max((double) gc.min_block_cells, (double) gc.ncells * frac);
			all_blocks = ld == 0 && hull_frac >= 0.9;
			cube_tf = rd == 0 ? time_frac : 0.0;
		}
		else if ((eff_prunable & 1u) == 0 && rd > 0 && time_frac > 0.0 && time_frac < 1.0)
		{
			est_cells = Max((double) gc.min_block_cells, (double) gc.ncells * time_frac);
			all_blocks = false;
			cube_tf = time_frac;
		}
		else
		{
			est_cells = (double) gc.min_block_cells;
			all_blocks = false;
		}
		est = sift_preagg_elem_work_est(cd, base_rows, match_frac, est_cells, has_dist, false);
		work = est.cell_work;
		over = est.exceeds_raw;
		if (!over && need_live && gc.ncells >= 64)
		{
			const double live_work = (double) gc.ncells * sift_preagg_elem_cube_per_cell(cd, has_dist) + live_probe;

			over = live_work >= budget;
		}
		if (!over)
			return false;
		clean_all_over &= est.exceeds_raw;
		any_viable = true;
		if (best_cube < 0 || work > best_work)
		{
			best_cube = k;
			best_work = work;
			best_bmask = bmask;
			best_time_frac = cube_tf;
		}
		best_all_blocks &= all_blocks;
	}
	if (!any_viable)
		return false;
	if (clean_all_over)
	{
		ce->has_budget_rej = true;
		ce->rej_cube = best_cube;
		ce->rej_part_nbytes = rec->part.nbytes;
		ce->rej_work = best_work;
		ce->rej_time_frac = best_time_frac;
		ce->rej_bound_mask = best_bmask;
		ce->rej_all_blocks = best_all_blocks;
		ce->rej_has_dist = has_dist;
	}
	return true;
}

bool
sift_agg_map_budget_rec_rejects(const SiftAggMapPreagg *m, const MapStoredPartCache *ce,
								const SiftF2GranOffer *o, const SiftDerivedRecord *rec)
{
	uint64		base_rows;
	double		budget;

	if (ce == NULL || !ce->has_budget_rej || ce->rej_part_nbytes == 0 ||
		rec == NULL || rec->part.nbytes == 0 || !m->dim_ctx.has_mem_filter || sift_agg_force ||
		rec->link.derived_gen == ce->derived_gen)
		return false;
	if (!ce->rej_all_blocks &&
		(ce->rej_time_frac <= 0.0 || map_time_frac(m, NULL, o, true, NULL) < ce->rej_time_frac * 0.75))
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

bool
sift_agg_map_live_budget_rejects(SiftAggMapPreagg *m, const SiftF2GranOffer *o,
								 const SiftPreaggCubeDesc *cd)
{
	const MapBind *pb = &m->pb;
	Relation	rel = pb->stored != NULL ? pb->stored->index : o->rel;
	const uint32 slot = sift_preagg_stored_slot(pb->record, o->g);
	const uint64 base_rows = o->gd != NULL ? o->gd->nrows : o->desc->nrows;
	const double live_probe = sift_preagg_elem_live_probe_work(base_rows, o->dead != NULL || o->pend_hit);
	SiftPreaggReadSpec rspec, lspec;
	uint64		wlen = 0;
	double		work = 0.0;
	bool		all_blocks = false;

	sift_agg_map_build_read_spec(m, o, cd, &rspec);
	if (rspec.max_stored_work <= 0.0)
		return false;
	if (sift_agg_map_budget_dir_rejects(m->cur_cache, rel, pb->pp, pb->cube, slot, &rspec))
		return true;
	/*
	 * need_live reads the full unpruned granule view and runs live
	 * subtraction, so price all stored cells plus live-probe overhead.
	 */
	lspec = rspec;
	lspec.bound_mask = 0;
	lspec.max_stored_work = Max(rspec.max_stored_work - live_probe, 0.001);
	lspec.slice_wlen = &wlen;
	lspec.budget_work = &work;
	lspec.budget_all_blocks = &all_blocks;
	if (!sift_preagg_gran_exceeds_budget(rel, pb->pp, pb->cube, slot, &lspec))
		return false;
	if (work >= rspec.max_stored_work && rspec.bound_mask == 0)
		sift_agg_map_budget_note_reject(m->cur_cache, pb->record != NULL ? pb->record->part.nbytes : 0,
										wlen, work, 0, true, pb->has_dist);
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
	for (int i = 0; i < (int) lengthof(m->zone_cache); i++)
		m->zone_cache[i] = NULL, m->zone_cache_leaf[i] = -1, m->zone_cache_loaded[i] = false;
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
	if (m->stored != NIL || m->lazy_stored != NIL || OidIsValid(m->spec->derived_preagg))
	{
		m->u->stats->coverage.residual++;
		if (m->u->stats->coverage.reason[0] == '\0')
			strlcpy(m->u->stats->coverage.reason, why, sizeof(m->u->stats->coverage.reason));
	}
}
