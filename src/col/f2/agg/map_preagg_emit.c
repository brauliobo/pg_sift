#include "postgres.h"

#include "port/pg_bitutils.h"

#include "col/f2/agg/map_preagg_int.h"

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

void
sift_agg_map_build_read_spec(const SiftAggMapPreagg *m, const SiftF2GranOffer *o,
							 const SiftPreaggCubeDesc *cd, SiftPreaggReadSpec *spec)
{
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
}
