/*
 * col/f2/agg/two_preagg.c - two-level post-cube re-aggregation over Format 2 per-fact element cubes (col/f2/agg/two_preagg.h).
 */
/* check-memory: allow-allocs every array here follows the keys and aggregates of one statement or the distinct values of one granule, not the rows of the table */
#include "postgres.h"

#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/group/int.h"
#include "agg/unnest/cells.h"
#include "col/f2/f2.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/map_preagg.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/pred/pred.h"

typedef struct TwoPartBind
{
	uint64		gen;
	bool		bound;
	bool		usable;
	bool		is_list;
	bool		has_dist;
	const SiftPreaggPart *pp;
	int			cube;
	int			key_dim;
	int			cdim[SIFT_AGG_XELEM_COLS];
	int			meas[SIFT_TWO_CELLS_MAX_AGGS];
	uint8		dist_mode[SIFT_TWO_CELLS_MAX_AGGS];
	int			dist[SIFT_TWO_CELLS_MAX_AGGS];
	bool		dist_str[SIFT_TWO_CELLS_MAX_AGGS];
	uint8		bin_mask[SIFT_TWO_CELLS_MAX_AGGS];
	const SiftZone *dist_zones[SIFT_TWO_CELLS_MAX_AGGS];
	bool		dist_zones_done[SIFT_TWO_CELLS_MAX_AGGS];
	SiftPreaggPredBind pbind;
	SiftPreaggElemBind eb;
	SiftKeyDict dict[SIFT_PREAGG_MAX_DIMS];
	SiftKeyDict ddict[SIFT_PREAGG_MAX_DIST];
} TwoPartBind;

typedef struct TwoPreaggCtx
{
	UnRun	   *u;
	const SiftAggSpec *outer_spec;
	SiftAggGroup *outer_group;
	const SiftTwoCellsPlan *plan;
	const SiftAggSpec *inner_spec;
	uint64		eev_cols;
	int			range_dim;
	int			range_leaf;
	int			month_leaf;
	bool		use_vq_cells;
	bool		use_month_cells;
	bool		has_const_month;
	int32		const_month;
	bool		has_period_row;
	uint32		period_row;
	int			rpay[SIFT_AGG_MAX_KEYS];
	SiftVec		rvec[SIFT_AGG_MAX_KEYS];
	uint64	   *rvalid[SIFT_AGG_MAX_KEYS];
	SiftPredSet *psets;
	uint32	   *match_rows;
	uint32		match_cap;
	SiftVec		ev[SIFT_AGG_XELEM_COLS];
	SiftVec		kv_buf[SIFT_AGG_MAX_KEYS];
	SiftVec	   *keyvec[SIFT_AGG_MAX_KEYS];
	SiftVec		dv;
	SiftVec	  **argvec;
	int64	   *dvals;
	uint32		dvals_cap;
	uint64		keep[SIFT_VEC_WORDS + 1];
	AggAcc	   *acc;
	MemoryContext pcx;
	MemoryContext gcx;
	TwoPartBind pb;
} TwoPreaggCtx;





static int
col_dim(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int c)
{
	return sift_agg_preagg_find_dim(cd, sift_f2_offer_leaf(o, ctx->inner_spec->ext->elem.col_leaf[c]));
}

static bool
compile_bin_mask(const SiftPreaggCubeDesc *cd, const SiftTwoBinPred *bp, uint8 *mask_out)
{
	uint8		acc = bp->is_or ? 0 : 63;

	for (int k = 0; k < bp->nclauses; k++)
	{
		uint8		m = 0;

		if (bp->op[k] == STWO_BOP_IS_NULL)
			m = 32;
		else if (bp->op[k] == STWO_BOP_NOT_NULL)
			m = 31;
		else
		{
			const int	ci = bp->val[k] == cd->bin_cut[0] ? 0 : bp->val[k] == cd->bin_cut[1] ? 1 : -1;

			if (ci < 0)
				return false;
			switch (bp->op[k])
			{
				case STWO_BOP_LT:
					m = ci == 0 ? 0x01 : 0x07;
					break;
				case STWO_BOP_LE:
					m = ci == 0 ? 0x03 : 0x0F;
					break;
				case STWO_BOP_EQ:
					m = ci == 0 ? 0x02 : 0x08;
					break;
				case STWO_BOP_GE:
					m = ci == 0 ? 0x1E : 0x18;
					break;
				case STWO_BOP_GT:
					m = ci == 0 ? 0x1C : 0x10;
					break;
				case STWO_BOP_NE:
					m = ci == 0 ? 0x1D : 0x17;
					break;
				default:
					return false;
			}
		}
		acc = bp->is_or ? (acc | m) : (acc & m);
	}
	if (bp->want_nonnull)
		acc &= 31;
	*mask_out = acc;
	return true;
}

static bool
bind_dims(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, TwoPartBind *pb, int *nf_covered)
{
	const bool	is_map = sift_agg_preagg_fn_map(ctx->inner_spec->ext->elem.fn);
	const uint8 want_kind = is_map ? SIFT_PCUBE_ELEMENTS : SIFT_PCUBE_KIND;
	const uint64 req_dims = ctx->plan->inner_elem_dims;
	const int	nreq = pg_popcount64(req_dims);
	uint32		bound_mask = 0;
	int			nf_dim = -1;

	*nf_covered = 0;
	pb->key_dim = -1;
	if ((cd->flags & SIFT_PCUBE_KIND) != want_kind || cd->ndims < nreq)
		return false;
	if (!is_map && !(cd->flags & SIFT_PCUBE_PER_FACT))
		return false;
	if ((ctx->eev_cols & ~req_dims) != 0)
		return false;
	for (int c = 0; c < ctx->u->nel; c++)
	{
		pb->cdim[c] = -1;
		if (!((req_dims >> c) & 1))
			continue;
		{
			const SiftVecType vt = ctx->ev[c].type;
			const SiftPreaggDimKind want = vt == SVEC_STRVIEW ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64;
			const int	d = col_dim(ctx, o, cd, c);

			if (d < 0 || cd->dim_kind[d] != want || (vt != SVEC_STRVIEW && vt != SVEC_I64))
				return false;
			pb->cdim[c] = d;
			bound_mask |= UINT32_C(1) << d;
		}
	}
	if (is_map)
		pb->key_dim = col_dim(ctx, o, cd, 0);
	for (int d = 0; d < cd->ndims; d++)
		if (!((bound_mask >> d) & 1))
		{
			if (cd->dim_kind[d] == SIFT_PDIM_NULLFLAG && nf_dim < 0)
				nf_dim = d;
			else if ((cd->dim_kind[d] == SIFT_PDIM_INT64 || cd->dim_kind[d] == SIFT_PDIM_MONTH) &&
					 (is_map || (cd->flags & SIFT_PCUBE_PER_FACT)) && sift_agg_preagg_row_dim_leaf(o, cd->dim_leaf[d]))
				continue;
			else
				return false;
		}
	sift_agg_preagg_bind_nullflag_preds(o, cd, ctx->u->ps.pred, ctx->u->ps.npred, nf_dim, &pb->pbind, nf_covered);
	pb->is_list = !is_map;
	return pb->pbind.nf_dim < 0 || pb->pbind.nf_want != 2;
}

static bool
bind_aggs(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, TwoPartBind *pb)
{
	const SiftAggXElem *e = &ctx->inner_spec->ext->elem;

	pb->has_dist = false;
	for (int j = 0; j < ctx->plan->naggs; j++)
	{
		const SiftTwoAggMap *am = &ctx->plan->agg[j];
		const SiftAggCall *oa = &ctx->outer_spec->agg[j];

		pb->meas[j] = -1;
		pb->dist_mode[j] = DIST_SRC_NONE;
		pb->dist[j] = -1;
		pb->dist_str[j] = false;
		pb->bin_mask[j] = 63;
		switch (am->src)
		{
			case STWO_AGG_FACT_COUNT:
			case STWO_AGG_ELEM_CNT_STAR:
				break;
			case STWO_AGG_DIM_COUNT:
				if (pb->cdim[am->ecol] < 0)
					return false;
				break;
			case STWO_AGG_FACT_NONNULL:
			case STWO_AGG_ELEM_CNT_COL:
				if ((pb->meas[j] = sift_agg_preagg_find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[am->ecol]))) < 0)
					return false;
				break;
			case STWO_AGG_FACT_AVG:
				if ((pb->meas[j] = sift_agg_preagg_find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[am->ecol]))) < 0)
					return false;
				if (!pb->is_list && cd->meas_kind[pb->meas[j]] < SIFT_PMEAS_F4)
					return false;
				break;
			case STWO_AGG_ELEM_SUM:
			case STWO_AGG_ELEM_SUM_AVG:
			case STWO_AGG_ELEM_MINMAX:
				if ((pb->meas[j] = sift_agg_preagg_find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[am->ecol]))) < 0)
					return false;
				if ((cd->meas_kind[pb->meas[j]] >= SIFT_PMEAS_F4) != (sift_agg_class(oa->arg.typid) == SAGG_C_F64))
					return false;
				break;
			case STWO_AGG_BIN_COUNT:
				if ((am->map_only_bin && pb->is_list) || cd->bin_meas == 0 ||
					cd->meas_leaf[cd->bin_meas - 1] != sift_f2_offer_leaf(o, e->col_leaf[am->bin.ecol]) ||
					!compile_bin_mask(cd, &am->bin, &pb->bin_mask[j]))
					return false;
				break;
			case STWO_AGG_DIST_ATTR:
				{
					const int	slot = ctx->u->pipe->key_slot[am->inner_key];
					const bool	is_str = sift_agg_class(oa->arg.typid) == SAGG_C_TEXT;
					const UnCol *uc;
					int			leaf;
					bool		col_zone_ok;

					if (slot < 0 || slot >= ctx->u->ncols)
						return false;
					if (am->has_bin && ((am->map_only_bin && pb->is_list) || cd->bin_meas == 0 ||
										cd->meas_leaf[cd->bin_meas - 1] != sift_f2_offer_leaf(o, e->col_leaf[am->bin.ecol]) ||
										!compile_bin_mask(cd, &am->bin, &pb->bin_mask[j])))
						return false;
					uc = &ctx->u->cols[slot];
					leaf = sift_f2_offer_leaf(o, uc->leaf);
					col_zone_ok = !uc->month && !uc->json && !uc->member && uc->mask == 0 && !uc->jtype;
					if (!sift_agg_preagg_bind_dist_attr(o, cd, uc->leaf, leaf, is_str, col_zone_ok,
														!(am->has_bin && pb->is_list), pb->ddict,
														&pb->dist_mode[j], &pb->dist[j]))
						return false;
					pb->dist_str[j] = is_str;
					pb->has_dist = true;
				}
				break;
			default:
				return false;
		}
	}
	return true;
}


static void
bind_part(TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	TwoPartBind *pb = &ctx->pb;
	const struct SiftStarDim *rdim = ctx->range_dim >= 0 ? ctx->u->pipe->dim[ctx->range_dim] : NULL;
	int			best = INT_MAX,
				n_nf_preds = 0;
	uint64		len;
	MemoryContext old;

	MemoryContextReset(ctx->pcx);
	old = MemoryContextSwitchTo(ctx->pcx);
	*pb = (TwoPartBind) {.gen = o->desc->part_gen,.bound = true,.key_dim = -1,.pbind = {.nf_dim = -1,.nf_want = 2}};
	if (!sift_agg_preagg_elem_bind_init(&pb->eb, ctx->inner_spec, o, rdim, ctx->range_leaf, ctx->u->ps.npred))
	{
		MemoryContextSwitchTo(old);
		return;
	}
	for (int k = 0; k < ctx->u->ps.npred; k++)
		if (ctx->u->ps.pred[k].op == SIFT_COLOP_ISNULL || ctx->u->ps.pred[k].op == SIFT_COLOP_NOTNULL)
			n_nf_preds++;
	sift_agg_preagg_pred_bind_alloc(&pb->pbind, ctx->u->ps.npred, true);
	pb->pp = sift_preagg_part_open(o->rel, o->part);
	pb->pbind.exc = sift_part_read_section(o->rel, o->part, SEC_VARIANT_EXC, &len);
	pb->pbind.nexc = pb->pbind.exc != NULL ? (int) (len / sizeof(*pb->pbind.exc)) : 0;
	for (int k = 0; pb->pp != NULL && k < pb->pp->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &pb->pp->cube[k];
		TwoPartBind try = {.eb = pb->eb};
		int			nf_covered = 0,
					base_score;

		sift_agg_preagg_pred_bind_alloc(&try.pbind, ctx->u->ps.npred, false);
		try.eb.pred_dim = palloc(Max(ctx->u->ps.npred, 1) * sizeof(int));
		if (!bind_dims(ctx, o, cd, &try, &nf_covered))
			continue;
		base_score = (n_nf_preds - nf_covered) * 100 + cd->ndims;
		sift_agg_preagg_elem_bind_cube(o, cd, ctx->u->ps.pred, ctx->u->ps.npred, &try.pbind,
									   ctx->range_leaf, ctx->month_leaf, &try.eb, &base_score);
		if (base_score < best && bind_aggs(ctx, o, cd, &try) && sift_agg_preagg_dim_dicts(o, cd, try.dict))
		{
			const int	score = base_score + sift_agg_preagg_dist_score(try.dist_mode, ctx->plan->naggs);

			if (score >= best)
				continue;
			best = score;
			try.gen = pb->gen;
			try.bound = true;
			try.usable = true;
			try.pp = pb->pp;
			try.cube = k;
			try.pbind.pred_zones = pb->pbind.pred_zones;
			try.pbind.pred_zones_done = pb->pbind.pred_zones_done;
			try.pbind.exc = pb->pbind.exc;
			try.pbind.nexc = pb->pbind.nexc;
			*pb = try;
		}
	}
	MemoryContextSwitchTo(old);
}

static bool
dist_gran_ok(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	return sift_agg_preagg_dist3_gran_ok(o, ctx->pcx, cd, gran, ctx->plan->naggs, ctx->pb.dist_mode, ctx->pb.dist,
										 ctx->pb.dist_str, ctx->pb.bin_mask, &ctx->pb.pbind,
										 ctx->pb.dist_zones, ctx->pb.dist_zones_done);
}

static void
batch_reset(TwoPreaggCtx *ctx)
{
	for (int c = 0; c < ctx->u->nel; c++)
		memset(ctx->ev[c].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		if (ctx->kv_buf[i].valid != NULL)
			memset(ctx->kv_buf[i].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	if (ctx->use_month_cells)
		for (int i = 0; i < ctx->outer_spec->nkeys; i++)
			if (ctx->rpay[i] >= 0)
			{
				ctx->rvec[i].all_valid = false;
				memset(ctx->rvalid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
			}
}

static void
cell_dims(TwoPreaggCtx *ctx, const SiftPreaggGroupHdr *grp, uint32 n)
{
	const TwoPartBind *pb = &ctx->pb;

	for (int c = 0; c < ctx->u->nel; c++)
		if (pb->cdim[c] >= 0)
		{
			const int	d = pb->cdim[c];

			if ((grp->dim_null_mask >> d) & 1)
				continue;
			sift_agg_preagg_dict_str_vec(&ctx->ev[c], &pb->dict[d], grp->keys[d], n);
			ctx->ev[c].valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
	{
		if (i == ctx->plan->month_key_idx)
		{
			sift_agg_preagg_month_vec_put(ctx->kv_buf[i].data, ctx->kv_buf[i].valid, true,
										  pb->eb.month_key_dim, ctx->has_const_month, ctx->const_month, grp, n);
			continue;
		}
		{
			const int	c = ctx->plan->key_ecol[i];
			int			d;

			if (c < 0)
				continue;
			d = pb->cdim[c];
			if (ctx->kv_buf[i].type != SVEC_I32 || ((grp->dim_null_mask >> d) & 1))
				continue;
			((int32 *) ctx->kv_buf[i].data)[n] = (int32) grp->keys[d];
			ctx->kv_buf[i].valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
	}
	if (ctx->has_period_row)
		sift_agg_preagg_range_set_period_row(ctx->u->pipe->dim[ctx->range_dim], ctx->period_row,
											 ctx->rpay, ctx->outer_spec->nkeys, ctx->rvec, ctx->rvalid, n);
}

static void
cell_acc(const TwoPreaggCtx *ctx, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int j, AggAcc *out)
{
	const TwoPartBind *pb = &ctx->pb;
	const SiftTwoAggMap *am = &ctx->plan->agg[j];
	const SiftAggCall *oa = &ctx->outer_spec->agg[j];
	const uint64 fcnt = pb->is_list ? *sift_pag_fact_count(cd, grp) : grp->row_count;
	const int	m = pb->meas[j];

	*out = (AggAcc) {0};
	switch (am->src)
	{
		case STWO_AGG_FACT_COUNT:
			out->n = fcnt;
			break;
		case STWO_AGG_DIM_COUNT:
			out->n = ((grp->dim_null_mask >> pb->cdim[am->ecol]) & 1) ? 0 : fcnt;
			break;
		case STWO_AGG_FACT_NONNULL:
			out->n = (pb->is_list ? sift_pag_fact_meas(cd, grp, m) : sift_pag_measure(cd, grp, m))->count_nonnull;
			break;
		case STWO_AGG_FACT_AVG:
			sift_agg_preagg_meas_acc(oa, pb->is_list ? sift_pag_fact_meas(cd, grp, m) : sift_pag_measure(cd, grp, m), out);
			break;
		case STWO_AGG_ELEM_SUM:
		case STWO_AGG_ELEM_MINMAX:
			sift_agg_preagg_meas_acc(oa, sift_pag_measure(cd, grp, m), out);
			break;
		case STWO_AGG_ELEM_SUM_AVG:
			{
				const uint64 fnn = (pb->is_list ? sift_pag_fact_meas(cd, grp, m) : sift_pag_measure(cd, grp, m))->count_nonnull;

				sift_agg_preagg_meas_acc(oa, sift_pag_measure(cd, grp, m), out);
				if (sift_agg_class(oa->arg.typid) == SAGG_C_F64 && !sift_agg_exact_float)
					out->n = (int64) (((uint64) out->n & ~SIFT_AGG_FSUM_COUNT_MASK) | (fnn & SIFT_AGG_FSUM_COUNT_MASK));
				else
					out->n = (int64) fnn;
			}
			break;
		case STWO_AGG_ELEM_CNT_STAR:
			out->n = fcnt;
			out->v0 = (int64) grp->row_count;
			out->v1 = 0;
			break;
		case STWO_AGG_ELEM_CNT_COL:
			out->n = fcnt;
			out->v0 = (int64) sift_pag_measure(cd, grp, m)->count_nonnull;
			out->v1 = 0;
			break;
		case STWO_AGG_BIN_COUNT:
			{
				const SiftPreaggBins *bins = pb->is_list ? sift_pag_fact_bins(cd, grp) : sift_pag_bins(cd, grp);
				const uint8 mask = pb->bin_mask[j];
				uint64		sum = 0,
							tot = 0;

				for (int b = 0; b < SIFT_PAG_NBINS; b++)
				{
					tot += bins->n[b];
					if ((mask >> b) & 1)
						sum += bins->n[b];
				}
				if (mask & 32)
					sum += fcnt - tot;
				out->n = oa->kind == SAGG_SUM ? fcnt : sum;
				out->v0 = oa->kind == SAGG_SUM ? (int64) sum : 0;
			}
			break;
		case STWO_AGG_DIST_ATTR:
		default:
			break;
	}
}

static void
prep_batch_sel(TwoPreaggCtx *ctx, uint32 n, SiftBatchSel *bs)
{
	memset(ctx->keep, 0, sizeof(ctx->keep));
	if (ctx->u->eev != NULL)
		sift_agg_elem_eval(ctx->u->eev, ctx->ev, 0, n, NULL, ctx->keep);
	else
		for (uint32 i = 0; i < n; i++)
			ctx->keep[i >> 6] |= UINT64CONST(1) << (i & 63);
	for (int c = 0; c < ctx->u->nel; c++)
		ctx->ev[c].len = (uint16) n;
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		ctx->keyvec[i]->len = (uint16) n;
	*bs = (SiftBatchSel) {.n_raw = (uint16) n};
	for (uint32 w = 0; w < (n + 63) / 64; w++)
		bs->n_active += (uint16) sift_pc64(bs->mask[w] = ctx->keep[w]);
	bs->all_active = bs->n_active == n;
}

static void
emit_cells(TwoPreaggCtx *ctx, uint32 n)
{
	SiftBatchSel bs;

	prep_batch_sel(ctx, n, &bs);
	if (bs.n_active > 0)
		sift_agg_group_update_cells(ctx->outer_group, &bs, ctx->keyvec, NULL, ctx->acc);
}

static void
emit_dist(TwoPreaggCtx *ctx, int agg, uint32 n)
{
	SiftBatchSel bs;

	prep_batch_sel(ctx, n, &bs);
	ctx->dv.len = (uint16) n;
	ctx->argvec[agg] = &ctx->dv;
	if (bs.n_active > 0)
		sift_agg_group_update_dist_cells(ctx->outer_group, agg, &bs, ctx->keyvec, ctx->argvec, false);
	ctx->argvec[agg] = NULL;
}

static bool
cell_passes(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp)
{
	return sift_agg_preagg_elem_cell_passes(o, ctx->u->ps.pred, ctx->u->ps.npred, cd, ctx->pb.dict, grp,
											&ctx->pb.pbind, &ctx->pb.eb, ctx->psets, ctx->pb.key_dim,
											ctx->pb.is_list, ctx->use_vq_cells);
}

static bool
two_bin_hits(const SiftPreaggCubeDesc *cd, const TwoPartBind *pb, const SiftPreaggGroupHdr *grp, uint8 mask)
{
	const SiftPreaggBins *bins = pb->is_list ? sift_pag_fact_bins(cd, grp) : sift_pag_bins(cd, grp);
	const uint64 fcnt = pb->is_list ? *sift_pag_fact_count(cd, grp) : grp->row_count;
	uint64		sum = 0,
				tot = 0;

	for (int b = 0; b < SIFT_PAG_NBINS; b++)
	{
		tot += bins->n[b];
		if ((mask >> b) & 1)
			sum += bins->n[b];
	}
	if (mask & 32)
		sum += fcnt - tot;
	return sum > 0;
}

static void
fold_cells(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	const int	naggs = ctx->outer_spec->naggs;
	uint32		n = 0;

	batch_reset(ctx);
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		uint32		cmatch = 1;

		if (grp->row_count == 0 || !cell_passes(ctx, o, cd, grp))
			continue;
		if (ctx->use_month_cells &&
			(((grp->dim_null_mask >> ctx->pb.eb.range_month_dim) & 1) ||
			 !sift_agg_preagg_month_cell_matches(ctx->u->pipe->dim[ctx->range_dim],
												 (int32) grp->keys[ctx->pb.eb.range_month_dim],
												 true, ctx->rpay, ctx->outer_spec->nkeys,
												 ctx->match_rows, &cmatch) || cmatch == 0))
			continue;
		for (uint32 p = 0; p < cmatch; p++)
		{
			ctx->has_period_row = ctx->use_month_cells;
			ctx->period_row = ctx->use_month_cells ? ctx->match_rows[p] : 0;
			cell_dims(ctx, grp, n);
			for (int j = 0; j < naggs; j++)
				cell_acc(ctx, cd, grp, j, &ctx->acc[n * naggs + j]);
			if (++n == SIFT_VEC_LEN)
			{
				emit_cells(ctx, n);
				batch_reset(ctx);
				n = 0;
			}
		}
	}
	if (n > 0)
		emit_cells(ctx, n);
	ctx->has_period_row = false;
}

static void
fold_dist(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	const TwoPartBind *pb = &ctx->pb;
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;

	for (int j = 0; j < ctx->plan->naggs; j++)
	{
		const uint8 mode = pb->dist_mode[j];
		const int	d = pb->dist[j];
		const bool	is_str = pb->dist_str[j];
		const SiftAggCall *oa = &ctx->outer_spec->agg[j];
		const SiftTwoAggMap *am = &ctx->plan->agg[j];
		uint32		cap = 0,
					n = 0;
		int64		zval = 0;

		if (mode == DIST_SRC_NONE)
			continue;
		if (mode == DIST_SRC_ZONE_CONST)
		{
			const SiftZone *z = &pb->dist_zones[j][o->g];

			if (z->nnull == o->gd->nrows)
				continue;
			zval = z->min;
		}
		ctx->dv.type = is_str ? SVEC_STRVIEW : (sift_agg_class(oa->arg.typid) == SAGG_C_I32 ? SVEC_I32 : SVEC_I64);
		if (mode == DIST_SRC_LIST)
		{
			cap = is_str ? Max(pb->ddict[d].d.n, SIFT_PAG_DIST_LIST_MAX) : SIFT_PAG_DIST_LIST_MAX;
			sift_agg_preagg_dist_dvals_grow(GetMemoryChunkContext(ctx->acc), &ctx->dvals, &ctx->dvals_cap, cap);
		}
		batch_reset(ctx);
		for (uint32 c = 0; c < gran->ncells; c++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
			uint32		cmatch = 1;

			if (grp->row_count == 0 || !cell_passes(ctx, o, cd, grp))
				continue;
			if (ctx->use_month_cells &&
				(((grp->dim_null_mask >> pb->eb.range_month_dim) & 1) ||
				 !sift_agg_preagg_month_cell_matches(ctx->u->pipe->dim[ctx->range_dim],
													 (int32) grp->keys[pb->eb.range_month_dim],
													 true, ctx->rpay, ctx->outer_spec->nkeys,
													 ctx->match_rows, &cmatch) || cmatch == 0))
				continue;
			if (mode != DIST_SRC_LIST)
			{
				if (mode == DIST_SRC_DIM && ((grp->dim_null_mask >> d) & 1))
					continue;
				if (am->has_bin && !two_bin_hits(cd, pb, grp, pb->bin_mask[j]))
					continue;
				for (uint32 p = 0; p < cmatch; p++)
				{
					ctx->has_period_row = ctx->use_month_cells;
					ctx->period_row = ctx->use_month_cells ? ctx->match_rows[p] : 0;
					cell_dims(ctx, grp, n);
					sift_agg_preagg_dict_str_vec(&ctx->dv, mode == DIST_SRC_DIM && is_str ? &pb->dict[d] : NULL,
												 mode == DIST_SRC_DIM ? grp->keys[d] : zval, n);
					if (++n == SIFT_VEC_LEN)
					{
						emit_dist(ctx, j, n);
						batch_reset(ctx);
						n = 0;
					}
				}
				continue;
			}
			for (int b = 0; b < nb; b++)
			{
				const SiftPreaggDistRef *ref;
				uint8	   *bytes;
				uint32		nv;

				if (cd->bin_meas != 0 && !((pb->bin_mask[j] >> b) & 1))
					continue;
				ref = cd->bin_meas != 0 ? sift_pag_bin_dist(cd, grp, d, b) : sift_pag_dist(cd, grp, d);
				if ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY)
					continue;
				bytes = sift_preagg_gran_dist_read(gran->rel, gran, ref);
				nv = sift_preagg_dist_values(ref, bytes, ctx->dvals, cap);
				if (nv > cap)
					SIFT_FAIL_CORRUPT("sift: a set of distinct values names more codes than its dictionary holds");
				for (uint32 p = 0; p < cmatch; p++)
				{
					ctx->has_period_row = ctx->use_month_cells;
					ctx->period_row = ctx->use_month_cells ? ctx->match_rows[p] : 0;
					for (uint32 v = 0; v < nv; v++)
					{
						cell_dims(ctx, grp, n);
						sift_agg_preagg_dict_str_vec(&ctx->dv, is_str ? &pb->ddict[d] : NULL, ctx->dvals[v], n);
						if (++n == SIFT_VEC_LEN)
						{
							emit_dist(ctx, j, n);
							batch_reset(ctx);
							n = 0;
						}
					}
				}
			}
		}
		if (n > 0)
			emit_dist(ctx, j, n);
	}
	ctx->has_period_row = false;
}

static bool
two_preagg_try_granule(void *arg, const SiftF2GranOffer *o)
{
	TwoPreaggCtx *ctx = arg;
	TwoPartBind *pb = &ctx->pb;
	const SiftPreaggCubeDesc *cd;
	uint16		dead[SIFT_PREAGG_DEAD_MAX];
	uint32		nmatch = 1;
	MemoryContext old;
	SiftPreaggGran gran;
	bool		pruned = false,
				done = false;

	if (!sift_agg_group_takes_cells(ctx->outer_group))
		return false;
	if (!(o->desc->ext_flags & SIFT_PART_EXT_PREAGG) || !(o->gd->flags & SIFT_GDESC_HAS_PREAGG) || o->patch != NULL)
		return false;
	if (!pb->bound || pb->gen != o->desc->part_gen)
		bind_part(ctx, o);
	if (!pb->usable)
		return false;
	cd = &pb->pp->cube[pb->cube];
	if (!sift_agg_preagg_preds_pass_dims(o, ctx->pcx, ctx->u->ps.pred, ctx->u->ps.npred, ctx->psets, pb->eb.pred_dim, cd, &pb->pbind))
		return false;
	if (!sift_agg_preagg_rows_known(&ctx->u->vet, &ctx->u->vis, o))
		return false;
	if (sift_preagg_dead_rows(o, dead) != 0)
		return false;
	if (!sift_agg_preagg_elem_post_vis_ok(o, ctx->pcx, cd,
										  ctx->range_dim >= 0 ? ctx->u->pipe->dim[ctx->range_dim] : NULL,
										  ctx->range_leaf, ctx->month_leaf, true, ctx->rpay,
										  ctx->outer_spec->nkeys, &pb->pbind, &pb->eb,
										  &ctx->use_vq_cells, &ctx->use_month_cells,
										  &ctx->has_const_month, &ctx->const_month, &pruned,
										  &ctx->match_rows, &ctx->match_cap, &nmatch))
		return false;
	if (pruned)
	{
		ctx->u->stats->grans_preagg++;
		return true;
	}
	MemoryContextReset(ctx->gcx);
	old = MemoryContextSwitchTo(ctx->gcx);
	sift_preagg_gran_read(o->rel, pb->pp, pb->cube, o->g, &gran);
	if (gran.ncells > 0)
	{
		if ((!pb->has_dist || dist_gran_ok(ctx, o, cd, &gran)) &&
			sift_agg_preagg_elem_verify_cells(o, ctx->u->ps.pred, ctx->u->ps.npred, cd, pb->dict, &gran,
											  &pb->pbind, &pb->eb, ctx->psets, pb->key_dim, pb->is_list,
											  ctx->use_vq_cells,
											  ctx->plan->month_key_idx >= 0 && !ctx->has_const_month))
		{
			ctx->has_period_row = false;
			if (ctx->range_dim < 0 || ctx->use_month_cells)
			{
				fold_cells(ctx, o, cd, &gran);
				if (pb->has_dist)
					fold_dist(ctx, o, cd, &gran);
			}
			else
				for (uint32 p = 0; p < nmatch; p++)
				{
					sift_agg_preagg_range_set_period(ctx->u->pipe->dim[ctx->range_dim], ctx->match_rows[p],
													 ctx->rpay, ctx->outer_spec->nkeys, ctx->rvec, ctx->rvalid);
					fold_cells(ctx, o, cd, &gran);
					if (pb->has_dist)
						fold_dist(ctx, o, cd, &gran);
				}
			done = true;
		}
	}
	MemoryContextSwitchTo(old);
	ctx->u->stats->grans_preagg += done;
	return done;
}

bool
sift_agg_unnest_two_level(const SiftAggSpec *outer_spec, SiftAggGroup *outer_group,
						  const SiftTwoCellsPlan *plan, const SiftAggSpec *inner_spec,
						  SiftAggGroup *inner_group, Relation heap, Relation index,
						  ScanKey keys, int nkeys, Snapshot snap,
						  const struct SiftScopeRouter *router, SiftAggScanStats *stats,
						  struct SiftAggStarRun *star, bool *used_fallback)
{
	UnRun		run;
	UnRun	   *u = &run;
	TwoPreaggCtx ctx = {0};
	const SiftF2ExtBatch *b;

	*used_fallback = false;
	if (!sift_agg_preagg_fn_ok(inner_spec->ext->elem.fn) || !sift_agg_group_takes_cells(outer_group))
		return false;
	for (int i = 0; i < outer_spec->nkeys; i++)
		if (plan->key_ecol[i] < 0 && i != plan->month_key_idx && sift_agg_key_generic(outer_spec, &outer_spec->key[i]))
			return false;
	sift_f2_unnest_open(u, inner_spec, inner_group, heap, index, keys, nkeys, snap, stats, star);
	if ((inner_spec->ext->where != NIL && !u->where_preds) || !sift_agg_unnest_joins_once(u))
	{
		u->star = NULL;
		sift_f2_unnest_close(u);
		return false;
	}
	ctx.u = u;
	ctx.outer_spec = outer_spec;
	ctx.outer_group = outer_group;
	ctx.plan = plan;
	ctx.inner_spec = inner_spec;
	ctx.eev_cols = u->eev != NULL ? sift_agg_elem_eval_cols(u->eev) : 0;
	ctx.range_dim = -1;
	ctx.range_leaf = -1;
	ctx.month_leaf = -1;
	if (plan->month_key_idx >= 0)
		for (int i = 0; i < inner_spec->nkeys; i++)
			if (sift_agg_key_bin(inner_spec, i) != NULL)
			{
				ctx.month_leaf = u->cols[u->pipe->key_slot[i]].leaf;
				break;
			}
	for (int d = 0; d < u->x->ndims; d++)
		if (u->x->dim[d].mode == SAGG_J_RANGE_SMALL)
		{
			ctx.range_dim = d;
			ctx.range_leaf = u->cols[u->pipe->fslot[d][0]].leaf;
			break;
		}
	if (u->ps.npred > 0)
		ctx.psets = sift_f2_pred_sets_new(CurrentMemoryContext, u->ps.npred);
	for (int c = 0; c < u->nel; c++)
		ctx.ev[c] = (SiftVec) {
			.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
			.valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)),
			.dense = true,
			.type = u->st[0].etype[c]
		};
	for (int i = 0; i < outer_spec->nkeys; i++)
	{
		const int	c = plan->key_ecol[i];

		ctx.rpay[i] = -1;
		if (i == plan->month_key_idx)
		{
			ctx.kv_buf[i] = (SiftVec) {
				.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(int32) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
				.valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)),
				.dense = true,
				.type = SVEC_I32
			};
			ctx.keyvec[i] = &ctx.kv_buf[i];
		}
		else if (c < 0)
		{
			const int	pay = -1 - c;
			const SiftStarDim *dim = u->pipe->dim[ctx.range_dim];
			const SiftVecType vt = sift_agg_preagg_star_vec_type(dim, pay);

			ctx.rpay[i] = pay;
			ctx.rvalid[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
			ctx.rvec[i] = (SiftVec) {
				.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sift_gather_width(vt) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
				.valid = ctx.rvalid[i],
				.dense = true,
				.type = vt
			};
			ctx.keyvec[i] = &ctx.rvec[i];
		}
		else if (sift_agg_class(outer_spec->key[i].typid) == SAGG_C_I32 && ctx.ev[c].type == SVEC_I64)
		{
			ctx.kv_buf[i] = (SiftVec) {
				.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(int32) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
				.valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)),
				.dense = true,
				.type = SVEC_I32
			};
			ctx.keyvec[i] = &ctx.kv_buf[i];
		}
		else
			ctx.keyvec[i] = &ctx.ev[c];
	}
	ctx.dv = (SiftVec) {
		.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.all_valid = true,
		.dense = true
	};
	ctx.argvec = palloc0(Max(sift_agg_spec_nvec(outer_spec), 1) * sizeof(SiftVec *));
	ctx.acc = palloc(SIFT_VEC_LEN * outer_spec->naggs * sizeof(AggAcc));
	ctx.pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two preagg part");
	ctx.gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two preagg granule");
	u->ps.router = router;
	u->ps.gran_sink = two_preagg_try_granule;
	u->ps.gran_arg = &ctx;
	u->pull = sift_f2_pull_begin(u->host, snap, &u->ps);
	while ((b = sift_f2_pull_next(u->pull)) != NULL)
	{
		*used_fallback = true;
		sift_f2_unnest_batch(u, b);
	}
	sift_f2_unnest_pull_end(u);
	MemoryContextDelete(ctx.pcx);
	MemoryContextDelete(ctx.gcx);
	sift_f2_unnest_close(u);
	return true;
}
