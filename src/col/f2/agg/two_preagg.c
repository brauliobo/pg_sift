/*
 * col/f2/agg/two_preagg.c - two-level post-cube re-aggregation over Format 2 per-fact element cubes (col/f2/agg/two_preagg.h).
 */
/* check-memory: allow-allocs every array here follows the keys and aggregates of one statement or the distinct values of one granule, not the rows of the table */
#include "postgres.h"

#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/group/int.h"
#include "agg/unnest/cells.h"
#include "agg/vexpr/str.h"
#include "col/f2/f2.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/preagg/delta.h"

typedef struct TwoPartBind
{
	uint64		gen;
	bool		bound;
	bool		usable;
	bool		is_list;
	bool		has_dist;
	const SiftPreaggPart *pp;
	int			cube;
	int			cdim[SIFT_AGG_XELEM_COLS];
	int			meas[SIFT_TWO_CELLS_MAX_AGGS];
	int			dist[SIFT_TWO_CELLS_MAX_AGGS];
	bool		dist_str[SIFT_TWO_CELLS_MAX_AGGS];
	uint8		bin_mask[SIFT_TWO_CELLS_MAX_AGGS];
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
	AggVisMap	vis;
	TwoPartBind pb;
} TwoPreaggCtx;

static bool
elem_fn_map(SiftAggElemFn fn)
{
	return fn >= SAGG_E_EACH;
}

static bool
fn_ok(SiftAggElemFn fn)
{
	return elem_fn_map(fn) || fn == SAGG_E_RECORDSET || fn == SAGG_E_ELEMS_TEXT || fn == SAGG_E_MEMBERS;
}

static int
find_meas(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int i = 0; i < cd->nmeasures; i++)
		if (cd->meas_leaf[i] == leaf)
			return i;
	return -1;
}

static int
find_dist(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int i = 0; i < cd->ndistinct; i++)
		if (cd->dist_leaf[i] == leaf)
			return i;
	return -1;
}

static int
col_dim(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int c)
{
	const int	leaf = sift_f2_offer_leaf(o, ctx->inner_spec->ext->elem.col_leaf[c]);

	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_leaf[d] == leaf)
			return d;
	return -1;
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
bind_dims(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, TwoPartBind *pb)
{
	const bool	is_map = elem_fn_map(ctx->inner_spec->ext->elem.fn);
	const uint8 want_kind = is_map ? SIFT_PCUBE_ELEMENTS : SIFT_PCUBE_KIND;
	const uint64 req_dims = ctx->plan->inner_elem_dims;
	const int	nreq = pg_popcount64(req_dims);

	if ((cd->flags & SIFT_PCUBE_KIND) != want_kind || cd->ndims != nreq)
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
		}
	}
	pb->is_list = !is_map;
	return true;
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
				if ((pb->meas[j] = find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[am->ecol]))) < 0)
					return false;
				break;
			case STWO_AGG_FACT_AVG:
				if ((pb->meas[j] = find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[am->ecol]))) < 0)
					return false;
				if (!pb->is_list && cd->meas_kind[pb->meas[j]] < SIFT_PMEAS_F4)
					return false;
				break;
			case STWO_AGG_ELEM_SUM:
			case STWO_AGG_ELEM_SUM_AVG:
			case STWO_AGG_ELEM_MINMAX:
				if ((pb->meas[j] = find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[am->ecol]))) < 0)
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
					int			leaf,
								d;
					const SiftPartDict *pd;

					if (slot < 0 || slot >= ctx->u->ncols)
						return false;
					if (am->has_bin && (pb->is_list || cd->bin_meas == 0 ||
										cd->meas_leaf[cd->bin_meas - 1] != sift_f2_offer_leaf(o, e->col_leaf[am->bin.ecol]) ||
										!compile_bin_mask(cd, &am->bin, &pb->bin_mask[j])))
						return false;
					leaf = sift_f2_offer_leaf(o, ctx->u->cols[slot].leaf);
					if ((d = find_dist(cd, leaf)) < 0)
						return false;
					pd = sift_part_dict_load(o->rel, o->part, leaf, SIFT_DICT_KIND_STR);
					if (is_str != (pd != NULL))
						return false;
					if (is_str)
						pb->ddict[d] = (SiftKeyDict) {.d = {.n = pd->n,.off = pd->off,.bytes = pd->bytes,.part = true},.gen = sift_agg_dict_gen(o->rel, o->desc->part_gen)};
					pb->dist[j] = d;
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

static bool
bind_dicts(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, TwoPartBind *pb)
{
	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftPartDict *pd = cd->dim_kind[d] == SIFT_PDIM_DICT32 ? sift_part_dict_load(o->rel, o->part, cd->dim_leaf[d], SIFT_DICT_KIND_STR) : NULL;

		if (cd->dim_kind[d] == SIFT_PDIM_DICT32 && pd == NULL)
			return false;
		if (pd != NULL)
			pb->dict[d] = (SiftKeyDict) {.d = {.n = pd->n,.off = pd->off,.bytes = pd->bytes,.part = true},.gen = sift_agg_dict_gen(o->rel, o->desc->part_gen)};
	}
	return true;
}

static void
bind_part(TwoPreaggCtx *ctx, const SiftF2GranOffer *o)
{
	TwoPartBind *pb = &ctx->pb;
	MemoryContext old;

	MemoryContextReset(ctx->pcx);
	old = MemoryContextSwitchTo(ctx->pcx);
	*pb = (TwoPartBind) {.gen = o->desc->part_gen,.bound = true};
	pb->pp = sift_preagg_part_open(o->rel, o->part);
	for (int k = 0; pb->pp != NULL && k < pb->pp->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &pb->pp->cube[k];
		TwoPartBind try = {0};

		if (bind_dims(ctx, o, cd, &try) && bind_aggs(ctx, o, cd, &try) && bind_dicts(o, cd, &try))
		{
			try.gen = pb->gen;
			try.bound = true;
			try.usable = true;
			try.pp = pb->pp;
			try.cube = k;
			*pb = try;
			break;
		}
	}
	MemoryContextSwitchTo(old);
}

static bool
dist_gran_ok(const TwoPreaggCtx *ctx, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	const TwoPartBind *pb = &ctx->pb;
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;

	for (int j = 0; j < ctx->plan->naggs; j++)
	{
		const int	d = pb->dist[j];
		const bool	is_str = pb->dist_str[j];

		if (d < 0)
			continue;
		for (uint32 c = 0; c < gran->ncells; c++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

			if (grp->row_count == 0)
				continue;
			for (int b = 0; b < nb; b++)
			{
				const SiftPreaggDistRef *ref;
				uint8		mode;

				if (cd->bin_meas != 0 && !((pb->bin_mask[j] >> b) & 1))
					continue;
				ref = cd->bin_meas != 0 ? sift_pag_bin_dist(cd, grp, d, b) : sift_pag_dist(cd, grp, d);
				mode = ref->mode & SIFT_PDIST_MODE_MASK;
				if (mode == SIFT_PDIST_EMPTY)
					continue;
				if (mode == SIFT_PDIST_OVERFLOW)
					return false;
				if (is_str ? (mode != SIFT_PDIST_U32_LIST && mode != SIFT_PDIST_DICT_BM) : (mode != SIFT_PDIST_I64_LIST))
					return false;
			}
		}
	}
	return true;
}

static void
batch_reset(TwoPreaggCtx *ctx)
{
	for (int c = 0; c < ctx->u->nel; c++)
		memset(ctx->ev[c].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
		if (ctx->kv_buf[i].valid != NULL)
			memset(ctx->kv_buf[i].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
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
			if (ctx->ev[c].type == SVEC_STRVIEW)
			{
				const SiftKeyDict *dict = &pb->dict[d];
				const uint32 code = (uint32) grp->keys[d];

				((SiftStrView *) ctx->ev[c].data)[n] = sift_vstr_make(dict->d.bytes + dict->d.off[code], dict->d.off[code + 1] - dict->d.off[code]);
			}
			else
				((int64 *) ctx->ev[c].data)[n] = grp->keys[d];
			ctx->ev[c].valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
	for (int i = 0; i < ctx->outer_spec->nkeys; i++)
	{
		const int	c = ctx->plan->key_ecol[i];
		const int	d = pb->cdim[c];

		if (ctx->kv_buf[i].type != SVEC_I32 || ((grp->dim_null_mask >> d) & 1))
			continue;
		((int32 *) ctx->kv_buf[i].data)[n] = (int32) grp->keys[d];
		ctx->kv_buf[i].valid[n >> 6] |= UINT64CONST(1) << (n & 63);
	}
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
				out->n = sum;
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

static void
fold_cells(TwoPreaggCtx *ctx, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	const int	naggs = ctx->outer_spec->naggs;
	uint32		n = 0;

	batch_reset(ctx);
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

		if (grp->row_count == 0)
			continue;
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
	if (n > 0)
		emit_cells(ctx, n);
}

static void
fold_dist(TwoPreaggCtx *ctx, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	const TwoPartBind *pb = &ctx->pb;
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;

	for (int j = 0; j < ctx->plan->naggs; j++)
	{
		const int	d = pb->dist[j];
		const bool	is_str = pb->dist_str[j];
		const SiftAggCall *oa = &ctx->outer_spec->agg[j];
		uint32		cap,
					n = 0;

		if (d < 0)
			continue;
		cap = is_str ? Max(pb->ddict[d].d.n, SIFT_PAG_DIST_LIST_MAX) : SIFT_PAG_DIST_LIST_MAX;
		if (cap > ctx->dvals_cap)
		{
			MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(ctx->acc));

			ctx->dvals = ctx->dvals ? repalloc(ctx->dvals, cap * sizeof(int64)) : palloc(cap * sizeof(int64));
			ctx->dvals_cap = cap;
			MemoryContextSwitchTo(old);
		}
		ctx->dv.type = is_str ? SVEC_STRVIEW : (sift_agg_class(oa->arg.typid) == SAGG_C_I32 ? SVEC_I32 : SVEC_I64);
		batch_reset(ctx);
		for (uint32 c = 0; c < gran->ncells; c++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

			if (grp->row_count == 0)
				continue;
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
				nv = Min(sift_preagg_dist_values(ref, bytes, ctx->dvals, cap), cap);
				for (uint32 v = 0; v < nv; v++)
				{
					cell_dims(ctx, grp, n);
					if (is_str)
					{
						const SiftKeyDict *dict = &pb->ddict[d];
						const uint32 code = (uint32) ctx->dvals[v];

						((SiftStrView *) ctx->dv.data)[n] = sift_vstr_make(dict->d.bytes + dict->d.off[code], dict->d.off[code + 1] - dict->d.off[code]);
					}
					else if (ctx->dv.type == SVEC_I32)
						((int32 *) ctx->dv.data)[n] = (int32) ctx->dvals[v];
					else
						((int64 *) ctx->dv.data)[n] = ctx->dvals[v];
					if (++n == SIFT_VEC_LEN)
					{
						emit_dist(ctx, j, n);
						batch_reset(ctx);
						n = 0;
					}
				}
			}
		}
		if (n > 0)
			emit_dist(ctx, j, n);
	}
}

static bool
two_preagg_try_granule(void *arg, const SiftF2GranOffer *o)
{
	TwoPreaggCtx *ctx = arg;
	const TwoPartBind *pb = &ctx->pb;
	uint16		dead[SIFT_PREAGG_DEAD_MAX];
	MemoryContext old;
	SiftPreaggGran gran;
	bool		done = false;

	if (!sift_agg_group_takes_cells(ctx->outer_group))
		return false;
	if (!(o->desc->ext_flags & SIFT_PART_EXT_PREAGG) || !(o->gd->flags & SIFT_GDESC_HAS_PREAGG) || o->patch != NULL)
		return false;
	if (ctx->inner_spec->ext->where != NIL && !o->rows_pass)
		return false;
	if (!pb->bound || pb->gen != o->desc->part_gen)
		bind_part(ctx, o);
	if (!pb->usable)
		return false;
	if (!sift_agg_preagg_rows_known(&ctx->u->vet, &ctx->vis, o))
		return false;
	if (sift_preagg_dead_rows(o, dead) != 0)
		return false;
	MemoryContextReset(ctx->gcx);
	old = MemoryContextSwitchTo(ctx->gcx);
	sift_preagg_gran_read(o->rel, pb->pp, pb->cube, o->g, &gran);
	if (gran.ncells > 0)
	{
		const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];

		if (!pb->has_dist || dist_gran_ok(ctx, cd, &gran))
		{
			fold_cells(ctx, cd, &gran);
			if (pb->has_dist)
				fold_dist(ctx, cd, &gran);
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
						  bool *used_fallback)
{
	UnRun		run;
	UnRun	   *u = &run;
	TwoPreaggCtx ctx = {0};
	const SiftF2ExtBatch *b;

	*used_fallback = false;
	if (!fn_ok(inner_spec->ext->elem.fn) || !sift_agg_group_takes_cells(outer_group))
		return false;
	sift_f2_unnest_open(u, inner_spec, inner_group, heap, index, keys, nkeys, snap, stats, NULL);
	if (inner_spec->ext->where != NIL && !u->where_preds)
	{
		sift_f2_unnest_close(u);
		return false;
	}
	ctx.u = u;
	ctx.outer_spec = outer_spec;
	ctx.outer_group = outer_group;
	ctx.plan = plan;
	ctx.inner_spec = inner_spec;
	ctx.eev_cols = u->eev != NULL ? sift_agg_elem_eval_cols(u->eev) : 0;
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

		if (sift_agg_class(outer_spec->key[i].typid) == SAGG_C_I32 && ctx.ev[c].type == SVEC_I64)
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
	sift_agg_vis_init(&ctx.vis, CurrentMemoryContext);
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
	sift_agg_vis_free(&ctx.vis);
	MemoryContextDelete(ctx.pcx);
	MemoryContextDelete(ctx.gcx);
	sift_f2_unnest_close(u);
	return true;
}
