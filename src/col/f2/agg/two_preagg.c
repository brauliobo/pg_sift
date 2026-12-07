/*
 * col/f2/agg/two_preagg.c - two-level post-cube re-aggregation over Format 2 per-fact element cubes (col/f2/agg/two_preagg.h).
 */
/* check-memory: allow-allocs every array here follows the keys and aggregates of one statement or the distinct values of one granule, not the rows of the table */
#include "postgres.h"

#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/group/int.h"
#include "agg/two/hash.h"
#include "agg/unnest/cells.h"
#include "col/f2/f2.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/map_preagg.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/two_preagg_derived.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/pred/pred.h"

static int
col_dim(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const TwoPartBind *pb, int col)
{
	return sift_agg_preagg_find_dim(cd, two_preagg_elem_leaf(ctx, o, pb, col));
}

static bool
bind_dims(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, TwoPartBind *pb, int *nf_covered)
{
	const bool	is_map = sift_agg_preagg_fn_map(ctx->inner_spec->ext->elem.fn);
	const uint8 want_kind = is_map ? SIFT_PCUBE_ELEMENTS : SIFT_PCUBE_KIND;
	const uint64 req_dims = ctx->plan->inner_elem_dims |
		(ctx->ext != NULL ? (ctx->ext->elem_where_cols | ctx->ext->mapped_elem_where_cols | ctx->ext->mapped_notnull_elem_mask) : 0);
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
			const int	d = col_dim(ctx, o, cd, pb, c);

			if (d < 0 || cd->dim_kind[d] != want || (vt != SVEC_STRVIEW && vt != SVEC_I64))
				return false;
			pb->cdim[c] = d;
			bound_mask |= UINT32_C(1) << d;
		}
	}
	if (is_map)
		pb->key_dim = col_dim(ctx, o, cd, pb, 0);
	for (int d = 0; d < cd->ndims; d++)
		if (!((bound_mask >> d) & 1))
		{
			if (cd->dim_kind[d] == SIFT_PDIM_NULLFLAG && nf_dim < 0)
				nf_dim = d;
			else if ((cd->dim_kind[d] == SIFT_PDIM_INT64 || cd->dim_kind[d] == SIFT_PDIM_MONTH ||
					  cd->dim_kind[d] == SIFT_PDIM_DICT32) &&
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
			case STWO_AGG_GROUPING:
				break;
			case STWO_AGG_ELEM_CNT_STAR:
				if (ctx->ext != NULL && ctx->ext->agg_fclause[j] > 0 && pb->comp_cube < 0 && !pb->enum_used)
					return false;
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
					!two_preagg_compile_bin_mask(cd, &am->bin, &pb->bin_mask[j]))
					return false;
				if (pb->nn_meas >= 0)
					pb->bin_mask[j] &= 31;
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
										!two_preagg_compile_bin_mask(cd, &am->bin, &pb->bin_mask[j])))
						return false;
					if (pb->nn_meas >= 0)
						pb->bin_mask[j] &= 31;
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
bind_cubes(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggPart *pp, SiftDerivedListPart *derived)
{
	TwoPartBind *pb = &ctx->pb;
	int			n_nf_preds = 0;

	for (int k = 0; k < ctx->u->ps.npred; k++)
		if (ctx->u->ps.pred[k].op == SIFT_COLOP_ISNULL || ctx->u->ps.pred[k].op == SIFT_COLOP_NOTNULL)
			n_nf_preds++;
	for (int k = 0; pp != NULL && k < pp->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &pp->cube[k];
		TwoPartBind cand = {.pp = pp,.derived = derived,.eb = pb->eb};
		int			nf_covered = 0;

		sift_agg_preagg_pred_bind_alloc(&cand.pbind, ctx->u->ps.npred, false);
		cand.pbind.exc = pb->pbind.exc;
		cand.pbind.nexc = pb->pbind.nexc;
		cand.eb.pred_dim = palloc(Max(ctx->u->ps.npred, 1) * sizeof(int));
		if (!bind_dims(ctx, o, cd, &cand, &nf_covered))
			continue;
		cand.score = (n_nf_preds - nf_covered) * 100 + cd->ndims;
		sift_agg_preagg_elem_bind_cube(o, cd, ctx->u->ps.pred, ctx->u->ps.npred, &cand.pbind,
									   ctx->range_leaf, ctx->month_leaf, &cand.eb, &cand.score);
		if (!two_preagg_bind_ext_part(ctx, o, cd, &cand, &cand.score) ||
			!two_preagg_bind_jexpr_part(ctx, o, cd, &cand, &cand.score))
			continue;
		if (ctx->ext != NULL && ctx->ext->lookup_dim >= 0 && cand.lookup_dim < 0)
			cand.score += 50;
		if ((!derived && cand.score >= pb->score) || !bind_aggs(ctx, o, cd, &cand))
			continue;
		cand.score += sift_agg_preagg_dist_score(cand.dist_mode, ctx->plan->naggs);
		if ((!derived && cand.score >= pb->score) || !sift_agg_preagg_dim_dicts(o, cd, cand.dict, derived))
			continue;
		cand.gen = pb->gen;
		cand.bound = true;
		cand.usable = true;
		cand.cube = k;
		cand.pbind.pred_zones = pb->pbind.pred_zones;
		cand.pbind.pred_zones_done = pb->pbind.pred_zones_done;
		if (derived)
			two_preagg_add_derived_cube(ctx, &cand);
		else
			*pb = cand;
	}
}

static void
bind_part(TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	TwoPartBind *pb = &ctx->pb;
	const SiftStarDim *rdim = ctx->range_dim >= 0 ? ctx->u->pipe->dim[ctx->range_dim] : NULL;
	SiftDerivedListPart *derived;
	uint64		len;
	MemoryContext old;

	if (ctx->derived_cubes)
		sift_derived_list_close(ctx->derived_cubes->derived);
	MemoryContextReset(ctx->pcx);
	ctx->derived_cubes = NULL;
	ctx->match_rows = NULL;
	ctx->match_cap = 0;
	old = MemoryContextSwitchTo(ctx->pcx);
	*pb = (TwoPartBind) {.gen = o->desc->part_gen,.bound = true,.score = INT_MAX,.key_dim = -1,.pbind = {.nf_dim = -1,.nf_want = 2}};
	if (sift_agg_preagg_elem_bind_init(&pb->eb, ctx->inner_spec, o, rdim, ctx->range_leaf, ctx->u->ps.npred))
	{
		sift_agg_preagg_pred_bind_alloc(&pb->pbind, ctx->u->ps.npred, true);
		pb->pbind.exc = sift_part_read_section(o->rel, o->part, SEC_VARIANT_EXC, &len);
		pb->pbind.nexc = pb->pbind.exc != NULL ? (int) (len / sizeof(*pb->pbind.exc)) : 0;
		derived = two_preagg_derived_bind_part(ctx, o);
		if (derived != NULL)
			bind_cubes(ctx, o, derived->preagg, derived);
		if (ctx->derived_cubes != NULL)
			*pb = *ctx->derived_cubes;
		else
		{
			if (derived != NULL)
				sift_derived_list_close(derived);
			bind_cubes(ctx, o, sift_preagg_part_open(o->rel, o->part), NULL);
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
	if (ctx->sp.batch_cx != NULL)
		MemoryContextReset(ctx->sp.batch_cx);
	for (int c = 0; c < ctx->u->nel; c++)
		memset(ctx->ev[c].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		if (ctx->kv_buf[i].valid != NULL)
			memset(ctx->kv_buf[i].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		if (ctx->rpay[i] >= 0)
		{
			ctx->rvec[i].all_valid = false;
			memset(ctx->rvalid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
		}
}

static void
cell_dims(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp, TupleTableSlot *sp_slot, uint32 n)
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
	if (ctx->ext != NULL)
	{
		two_preagg_put_ext_keys(ctx, o, grp, sp_slot, n);
		return;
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

static inline uint64
cell_fcnt(const SiftPreaggCubeDesc *cd, const TwoPartBind *pb, const SiftPreaggGroupHdr *grp)
{
	if (pb->nn_meas >= 0)
		return (pb->is_list ? sift_pag_fact_meas(cd, grp, pb->nn_meas)
							: sift_pag_measure(cd, grp, pb->nn_meas))->count_nonnull;
	return pb->is_list ? *sift_pag_fact_count(cd, grp) : grp->row_count;
}

static void
cell_acc(const TwoPreaggCtx *ctx, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int j, AggAcc *out)
{
	const TwoPartBind *pb = &ctx->pb;
	const SiftTwoAggMap *am = &ctx->plan->agg[j];
	const SiftAggCall *oa = &ctx->outer_spec->agg[j];
	const uint64 fcnt = cell_fcnt(cd, pb, grp);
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
			if (ctx->ext != NULL && ctx->ext->agg_fclause[j] > 0)
				out->v0 = (int64) two_preagg_comp_count(ctx, grp, j);
			else if (pb->nn_meas >= 0)
				out->v0 = (int64) sift_pag_measure(cd, grp, pb->nn_meas)->count_nonnull;
			else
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
		case STWO_AGG_GROUPING:
		default:
			break;
	}
}

static void
prep_batch_sel(TwoPreaggCtx *ctx, uint32 n, SiftBatchSel *bs)
{
	for (int c = 0; c < ctx->u->nel; c++)
		ctx->ev[c].len = (uint16) n;
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		ctx->keyvec[i]->len = (uint16) n;
	*bs = (SiftBatchSel) {.n_raw = (uint16) n,.n_active = (uint16) n,.all_active = true};
	for (uint32 w = 0; w < (n + 63) / 64; w++)
		bs->mask[w] = w + 1 < (n + 63) / 64 || (n & 63) == 0 ? ~UINT64CONST(0) : (UINT64CONST(1) << (n & 63)) - 1;
}

static void
emit_cells(TwoPreaggCtx *ctx, uint32 n)
{
	SiftBatchSel bs;

	prep_batch_sel(ctx, n, &bs);
	if (bs.n_active > 0)
	{
		sift_agg_group_update_cells(ctx->outer_group, &bs, ctx->keyvec, NULL, ctx->acc);
		if (ctx->ext != NULL && ctx->ext->id_group != NULL)
			sift_agg_group_update_cells(ctx->ext->id_group, &bs, ctx->keyvec, NULL, ctx->acc);
	}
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
elem_where_passes(TwoPreaggCtx *ctx, const SiftPreaggGroupHdr *grp)
{
	SiftVec		ev1[SIFT_AGG_XELEM_COLS] = {0};
	SiftStrView buf1[SIFT_AGG_XELEM_COLS] = {0};
	uint64		valid1[SIFT_AGG_XELEM_COLS] = {0};
	uint64		keep[SIFT_VEC_WORDS] = {0};

	for (uint64 m = ctx->eev_cols; m != 0; m &= m - 1)
	{
		const int	c = pg_rightmost_one_pos64(m);
		const int	d = ctx->pb.cdim[c];

		ev1[c] = (SiftVec) {.data = &buf1[c],.valid = &valid1[c],.len = 1,.dense = true,.type = ctx->ev[c].type};
		if (!((grp->dim_null_mask >> d) & 1))
		{
			sift_agg_preagg_dict_str_vec(&ev1[c], &ctx->pb.dict[d], grp->keys[d], 0);
			valid1[c] = 1;
		}
	}
	sift_agg_elem_eval(ctx->eev, ev1, 0, 1, NULL, keep);
	return (keep[0] & 1) != 0;
}

static bool
cell_passes(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp)
{
	if (!sift_agg_preagg_elem_cell_passes(o, ctx->u->ps.pred, ctx->u->ps.npred, cd, ctx->pb.dict, grp,
										  &ctx->pb.pbind, &ctx->pb.eb, ctx->psets, ctx->pb.key_dim,
										  ctx->pb.is_list, ctx->use_vq_cells))
		return false;
	if (ctx->ext != NULL)
		for (uint64 m = ctx->ext->mapped_notnull_elem_mask; m != 0; m &= m - 1)
		{
			const int	c = pg_rightmost_one_pos64(m);
			const int	d = ctx->pb.cdim[c];

			if (d < 0 || ((grp->dim_null_mask >> d) & 1))
				return false;
		}
	if (ctx->pb.nn_meas >= 0 && cell_fcnt(cd, &ctx->pb, grp) == 0)
		return false;
	return ctx->eev == NULL || elem_where_passes(ctx, grp);
}

bool
two_preagg_cell_passes(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp)
{
	return cell_passes(ctx, o, cd, grp);
}

static bool
two_bin_hits(const SiftPreaggCubeDesc *cd, const TwoPartBind *pb, const SiftPreaggGroupHdr *grp, uint8 mask)
{
	const SiftPreaggBins *bins = pb->is_list ? sift_pag_fact_bins(cd, grp) : sift_pag_bins(cd, grp);
	const uint64 fcnt = cell_fcnt(cd, pb, grp);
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
	const bool	has_lookup = ctx->ext != NULL && ctx->ext->lookup_dim >= 0;
	uint32		n = 0;

	batch_reset(ctx);
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
		uint32		cmatch = 1;
		uint32		lrows[64];
		uint32		nl = 1;

		if (grp->row_count == 0 || !cell_passes(ctx, o, cd, grp))
			continue;
		if (ctx->use_month_cells &&
			(((grp->dim_null_mask >> ctx->pb.eb.range_month_dim) & 1) ||
			 !sift_agg_preagg_month_cell_matches(ctx->u->pipe->dim[ctx->range_dim],
												 (int32) grp->keys[ctx->pb.eb.range_month_dim],
												 true, ctx->rpay, ctx->outer_spec->nkeys,
												 ctx->match_rows, &cmatch) || cmatch == 0))
			continue;
		if (has_lookup)
		{
			nl = two_preagg_lookup_rows(ctx, o, grp, lrows, lengthof(lrows));
			if (nl == 0)
				continue;
		}
		else
			lrows[0] = 0;
		for (uint32 p = 0; p < cmatch; p++)
		{
			if (ctx->use_month_cells)
			{
				ctx->has_period_row = true;
				ctx->period_row = ctx->match_rows[p];
			}
			for (uint32 lr = 0; lr < nl; lr++)
			{
				ctx->lookup_row = lrows[lr];
				if (ctx->sp.hash != NULL)
				{
					TupleTableSlot *sp;

					two_preagg_probe_spine(ctx, o, grp);
					while ((sp = sift_two_hash_next(ctx->sp.hash)) != NULL)
					{
						cell_dims(ctx, o, grp, sp, n);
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
				else
				{
					cell_dims(ctx, o, grp, NULL, n);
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
		}
	}
	if (n > 0)
		emit_cells(ctx, n);
	if (ctx->use_month_cells)
		ctx->has_period_row = false;
}

static uint32
push_dist_emit(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp,
			   TupleTableSlot *sp, int j, const SiftKeyDict *dict, int64 val, uint32 n)
{
	cell_dims(ctx, o, grp, sp, n);
	sift_agg_preagg_dict_str_vec(&ctx->dv, dict, val, n);
	if (++n == SIFT_VEC_LEN)
	{
		emit_dist(ctx, j, n);
		batch_reset(ctx);
		return 0;
	}
	return n;
}

static void
fold_dist(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	const TwoPartBind *pb = &ctx->pb;
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;
	const bool	has_lookup = ctx->ext != NULL && ctx->ext->lookup_dim >= 0;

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
			uint32		lrows[64];
			uint32		nl = 1;

			if (grp->row_count == 0 || !cell_passes(ctx, o, cd, grp))
				continue;
			if (ctx->use_month_cells &&
				(((grp->dim_null_mask >> pb->eb.range_month_dim) & 1) ||
				 !sift_agg_preagg_month_cell_matches(ctx->u->pipe->dim[ctx->range_dim],
													 (int32) grp->keys[pb->eb.range_month_dim],
													 true, ctx->rpay, ctx->outer_spec->nkeys,
													 ctx->match_rows, &cmatch) || cmatch == 0))
				continue;
			if (has_lookup)
			{
				nl = two_preagg_lookup_rows(ctx, o, grp, lrows, lengthof(lrows));
				if (nl == 0)
					continue;
			}
			else
				lrows[0] = 0;
			if (mode != DIST_SRC_LIST)
			{
				if (mode == DIST_SRC_DIM && ((grp->dim_null_mask >> d) & 1))
					continue;
				if (am->has_bin && !two_bin_hits(cd, pb, grp, pb->bin_mask[j]))
					continue;
				for (uint32 p = 0; p < cmatch; p++)
				{
					if (ctx->use_month_cells)
					{
						ctx->has_period_row = true;
						ctx->period_row = ctx->match_rows[p];
					}
					for (uint32 lr = 0; lr < nl; lr++)
					{
						ctx->lookup_row = lrows[lr];
						if (ctx->sp.hash != NULL)
						{
							TupleTableSlot *sp;

							two_preagg_probe_spine(ctx, o, grp);
							while ((sp = sift_two_hash_next(ctx->sp.hash)) != NULL)
								n = push_dist_emit(ctx, o, grp, sp, j,
												   mode == DIST_SRC_DIM && is_str ? &pb->dict[d] : NULL,
												   mode == DIST_SRC_DIM ? grp->keys[d] : zval, n);
						}
						else
							n = push_dist_emit(ctx, o, grp, NULL, j,
											   mode == DIST_SRC_DIM && is_str ? &pb->dict[d] : NULL,
											   mode == DIST_SRC_DIM ? grp->keys[d] : zval, n);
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
					if (ctx->use_month_cells)
					{
						ctx->has_period_row = true;
						ctx->period_row = ctx->match_rows[p];
					}
					for (uint32 lr = 0; lr < nl; lr++)
					{
						ctx->lookup_row = lrows[lr];
						if (ctx->sp.hash != NULL)
						{
							TupleTableSlot *sp;

							two_preagg_probe_spine(ctx, o, grp);
							while ((sp = sift_two_hash_next(ctx->sp.hash)) != NULL)
								for (uint32 v = 0; v < nv; v++)
									n = push_dist_emit(ctx, o, grp, sp, j,
													   is_str ? &pb->ddict[d] : NULL,
													   ctx->dvals[v], n);
						}
						else
							for (uint32 v = 0; v < nv; v++)
								n = push_dist_emit(ctx, o, grp, NULL, j,
												   is_str ? &pb->ddict[d] : NULL,
												   ctx->dvals[v], n);
					}
				}
			}
		}
		if (n > 0)
			emit_dist(ctx, j, n);
	}
	if (ctx->use_month_cells)
		ctx->has_period_row = false;
}

static bool
two_preagg_try_cube(TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	TwoPartBind *pb = &ctx->pb;
	const SiftPreaggCubeDesc *cd;
	uint16		dead[SIFT_PREAGG_DEAD_MAX];
	uint32		nmatch = 1;
	MemoryContext old;
	SiftPreaggGran gran;
	bool		pruned = false,
				done = false;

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
		two_preagg_pair_note_gran(ctx, o);
		ctx->u->stats->grans_preagg++;
		return true;
	}
	MemoryContextReset(ctx->gcx);
	old = MemoryContextSwitchTo(ctx->gcx);
	sift_preagg_gran_read(o->rel, pb->pp, pb->cube, o->g, &gran);
	if (gran.ncells > 0)
	{
		const bool	has_month = ctx->ext != NULL ? ctx->ext->has_month : (ctx->plan->month_key_idx >= 0);

		if ((!pb->has_dist || dist_gran_ok(ctx, o, cd, &gran)) &&
			sift_agg_preagg_elem_verify_cells(o, ctx->u->ps.pred, ctx->u->ps.npred, cd, pb->dict, &gran,
											  &pb->pbind, &pb->eb, ctx->psets, pb->key_dim, pb->is_list,
											  ctx->use_vq_cells, has_month && !ctx->has_const_month) &&
			two_preagg_verify_ext_gran(ctx, o, cd, &gran, nmatch) &&
			two_preagg_verify_jexpr_gran(ctx, o) &&
			two_preagg_verify_month_unit(ctx, cd, &gran, nmatch))
		{
			ctx->has_period_row = false;
			if (ctx->range_dim < 0 || ctx->use_month_cells)
			{
				fold_cells(ctx, o, cd, &gran);
				if (pb->has_dist)
					fold_dist(ctx, o, cd, &gran);
			}
			else
			{
				for (uint32 p = 0; p < nmatch; p++)
				{
					sift_agg_preagg_range_set_period(ctx->u->pipe->dim[ctx->range_dim], ctx->match_rows[p],
													 ctx->rpay, ctx->outer_spec->nkeys, ctx->rvec, ctx->rvalid);
					ctx->has_period_row = true;
					ctx->period_row = ctx->match_rows[p];
					fold_cells(ctx, o, cd, &gran);
					if (pb->has_dist)
						fold_dist(ctx, o, cd, &gran);
				}
				ctx->has_period_row = false;
			}
			done = true;
		}
	}
	MemoryContextSwitchTo(old);
	if (done)
		two_preagg_pair_note_gran(ctx, o);
	ctx->u->stats->grans_preagg += done;
	return done;
}

static bool
two_preagg_try_granule(void *arg, const SiftF2GranOffer *o)
{
	TwoPreaggCtx *ctx = arg;
	TwoPartBind *pb = &ctx->pb;

	if (!sift_agg_group_takes_cells(ctx->outer_group) || !two_preagg_pair_gran_ok(ctx, o) || o->patch != NULL)
		return false;
	if (!(o->desc->ext_flags & SIFT_PART_EXT_PREAGG) && sift_part_section(o->part, SEC_DERIVED_LIST) == NULL)
		return false;
	if (!pb->bound || pb->gen != o->desc->part_gen)
		bind_part(ctx, o);
	if (!ctx->derived_cubes)
		return pb->usable && (o->gd->flags & SIFT_GDESC_HAS_PREAGG) && two_preagg_try_cube(ctx, o);
	if (!two_preagg_derived_gran_ok(ctx->derived_cubes, o))
		return false;
	for (TwoPartBind *cand = ctx->derived_cubes; cand != NULL; cand = cand->next)
	{
		bool ok;

		*pb = *cand;
		ok = two_preagg_try_cube(ctx, o);
		*cand = *pb;
		if (ok)
			return true;
	}
	return false;
}

bool
sift_agg_unnest_two_level(const SiftAggSpec *outer_spec, SiftAggGroup *outer_group,
						  const SiftTwoCellsPlan *plan, const SiftAggSpec *inner_spec,
						  SiftAggGroup *inner_group, Relation heap, Relation index,
						  ScanKey keys, int nkeys, Snapshot snap,
						  const struct SiftScopeRouter *router, SiftAggScanStats *stats,
						  struct SiftAggStarRun *star, bool *used_fallback)
{
	const SiftTwoExtPlan *ext = ((const SiftTwoExtPlan *) plan)->magic == SIFT_TWO_EXT_MAGIC
		? (const SiftTwoExtPlan *) plan : NULL;
	bool		ok;
	UnRun		run;
	UnRun	   *u = &run;
	MemoryContext pcx, gcx;
	TwoPreaggCtx ctx = {0};

	StaticAssertStmt(offsetof(SiftTwoExtPlan, base) == 0, "SiftTwoExtPlan.base must be first");
	*used_fallback = false;
	if (!sift_agg_preagg_fn_ok(inner_spec->ext->elem.fn) || !sift_agg_group_takes_cells(outer_group))
		return false;
	for (int i = 0; i < outer_spec->nkeys; i++)
		if (plan->key_ecol[i] < 0 && i != plan->month_key_idx && sift_agg_key_generic(outer_spec, &outer_spec->key[i]) &&
			(ext == NULL || (ext->keys[i].kind != STWO_KEY_JEXPR && ext->keys[i].kind != STWO_KEY_DERIVE &&
							 ext->keys[i].kind != STWO_KEY_SPINE && ext->keys[i].kind != STWO_KEY_CONST)))
			return false;
	sift_f2_unnest_open(u, inner_spec, inner_group, heap, index, keys, nkeys, snap, stats, star);
	if ((inner_spec->ext->where != NIL && !u->where_preds) || !two_preagg_joins_ok(u, ext))
	{
		u->star = NULL;
		sift_f2_unnest_close(u);
		return false;
	}
	ctx.u = u;
	ctx.outer_spec = outer_spec;
	ctx.outer_group = outer_group;
	ctx.plan = plan;
	ctx.ext = ext;
	ctx.inner_spec = inner_spec;
	if (!two_preagg_spine_init(&ctx))
	{
		two_preagg_spine_close(&ctx);
		u->star = NULL;
		sift_f2_unnest_close(u);
		return false;
	}
	ctx.range_dim = -1;
	ctx.range_leaf = -1;
	ctx.month_leaf = two_preagg_find_month_leaf(u, ext);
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
		const uint8 kind = ext != NULL ? ext->keys[i].kind : STWO_KEY_NONE;

		ctx.rpay[i] = -1;
		if (ext != NULL && kind != STWO_KEY_NONE && kind != STWO_KEY_ELEM && kind != STWO_KEY_RDIM_PAY)
			two_preagg_alloc_key_vec(&ctx, i, outer_spec->key[i].typid);
		else if (i == plan->month_key_idx)
			two_preagg_alloc_key_vec(&ctx, i, DATEOID);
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
			two_preagg_alloc_key_vec(&ctx, i, outer_spec->key[i].typid);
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
	ctx.pcx = pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two preagg part");
	ctx.gcx = gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two preagg granule");
	u->ps.router = router;
	u->ps.gran_sink = two_preagg_try_granule;
	u->ps.gran_arg = &ctx;
	PG_TRY();
	{
		ok = two_preagg_pull(&ctx, snap, used_fallback);
	}
	PG_FINALLY();
	{
		MemoryContextDelete(pcx);
		MemoryContextDelete(gcx);
	}
	PG_END_TRY();
	two_preagg_spine_close(&ctx);
	u->star = NULL;
	sift_f2_unnest_close(u);
	return ok;
}
