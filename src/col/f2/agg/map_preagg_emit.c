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
