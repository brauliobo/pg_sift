/*
 * agg/unnest/test_dim_exec.c - runtime execution of test_dim lookup probes, match predicates (ON), and residual predicates.
 */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/agg.h"
#include "agg/datum.h"
#include "agg/expr/pg.h"
#include "agg/gather.h"
#include "agg/star/run.h"
#include "agg/unnest/test_dim_exec.h"
#include "agg/vclass.h"
#include "agg/vexpr.h"
#include "core/check.h"

typedef struct DimTestPred
{
	SiftAggPgExpr *pg;
	SiftAggCol	col[SIFT_AGG_MAX_COLS];
	int			attr_slot[SIFT_AGG_MAX_COLS];
	void	   *gdata[SIFT_AGG_MAX_COLS];
	uint64		gvalid[SIFT_AGG_MAX_COLS][SIFT_VEC_WORDS];
	void	   *pdata[SIFT_AGG_MAX_COLS];
	uint64		pvalid[SIFT_AGG_MAX_COLS][SIFT_VEC_WORDS];
	int16		typlen[SIFT_AGG_MAX_COLS];
	bool		typbyval[SIFT_AGG_MAX_COLS];
	SiftVecType ptype[SIFT_AGG_MAX_COLS];
} DimTestPred;

typedef struct DimTestLookup
{
	int			key_attr_slot[SIFT_STAR_MAX_KEYS];
	void	   *gdata[SIFT_STAR_MAX_KEYS];
	uint64		gvalid[SIFT_STAR_MAX_KEYS][SIFT_VEC_WORDS];
	uint32	   *match;
	SiftAggPgExpr *kpg[SIFT_STAR_MAX_KEYS];
	SiftVxOut	kout[SIFT_STAR_MAX_KEYS];
	int			krcol[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	void	   *k_gdata[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	uint64	   *k_gvalid[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	void	   *k_pdata[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	uint64	   *k_pvalid[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	SiftVecType k_ptype[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	int16		k_typlen[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	bool		k_typbyval[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	void	   *key_pdata[SIFT_STAR_MAX_KEYS];
	uint64	   *key_pvalid[SIFT_STAR_MAX_KEYS];
	SiftVecType key_ptype[SIFT_STAR_MAX_KEYS];
	int16		key_typlen[SIFT_STAR_MAX_KEYS];
	bool		key_typbyval[SIFT_STAR_MAX_KEYS];
	DimTestPred *on_pred;
} DimTestLookup;

struct DimTestRes
{
	const SiftAggExt *x;
	int			xt_dim,
				nlookups;
	DimTestLookup *lookups;
	DimTestPred *res;
	uint32		need_main_dim;
	uint32	   *m_match[SIFT_STAR_MAX_DIMS];
	void	   *m_gdata[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];
	uint64	   *m_gvalid[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];
};

static SiftVecType
dim_pay_vec_type(Oid typid)
{
	const SiftAggClass cls = sift_agg_class(typid);

	return !sift_agg_type_native(typid) ? SVEC_DATUM : cls == SAGG_C_F64 ? SVEC_F64 : cls == SAGG_C_TEXT ? SVEC_STRVIEW : SVEC_I64;
}

static void
alloc_dim_pay(MemoryContext cx, Oid typid, SiftVecType *ptype, void **pdata, uint64 **pvalid, int16 *typlen, bool *typbyval)
{
	*ptype = dim_pay_vec_type(typid);
	*pdata = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sift_gather_width(*ptype) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	if (pvalid != NULL)
		*pvalid = MemoryContextAllocZero(cx, SIFT_VEC_WORDS * sizeof(uint64));
	if (*ptype == SVEC_DATUM)
		get_typlenbyval(typid, typlen, typbyval);
}

static DimTestPred *
open_pred(MemoryContext cx, const SiftAggExt *x, const List *spec, ParamListInfo params, uint32 *need_main_dim)
{
	DimTestPred *pr = MemoryContextAllocZero(cx, sizeof(DimTestPred));
	const Const *ccols = lsecond(spec);
	const bytea *b = DatumGetByteaPP(ccols->constvalue);
	const int	nin = (int) (VARSIZE_ANY_EXHDR(b) / sizeof(SiftAggCol));
	SiftAggPgIn pin[SIFT_AGG_MAX_COLS];

	for (int i = 0; i < nin; i++)
	{
		memcpy(&pr->col[i], VARDATA_ANY(b) + (Size) i * sizeof(SiftAggCol), sizeof(SiftAggCol));
		pr->attr_slot[i] = -1;
		pin[i] = (SiftAggPgIn) {.typid = pr->col[i].typid,.scale = pr->col[i].scale};
		if (pr->col[i].src == SAGG_SRC_ATTR)
			pr->gdata[i] = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		else if (pr->col[i].src == SAGG_SRC_DIM)
		{
			if (pr->col[i].dim < x->nmain)
				*need_main_dim |= UINT32_C(1) << pr->col[i].dim;
			alloc_dim_pay(cx, pr->col[i].typid, &pr->ptype[i], &pr->pdata[i], NULL, &pr->typlen[i], &pr->typbyval[i]);
		}
	}
	pr->pg = sift_agg_pgexpr_open(cx, NULL, linitial(spec), nin, pin);
	if (params != NULL)
		pr->pg->econtext->ecxt_param_list_info = params;
	return pr;
}

DimTestRes *
sift_agg_dim_test_open(MemoryContext cx, const SiftAggExt *x, int xt_dim, int nlookups,
					   const List *res, const List *on_list, ParamListInfo params)
{
	DimTestRes *dr = MemoryContextAllocZero(cx, sizeof(DimTestRes));

	dr->x = x;
	dr->xt_dim = xt_dim;
	dr->nlookups = xt_dim >= 0 ? Max(nlookups, 1) : 0;
	if (dr->nlookups > 0)
		dr->lookups = MemoryContextAllocZero(cx, (Size) dr->nlookups * sizeof(DimTestLookup));
	dr->res = open_pred(cx, x, res, params, &dr->need_main_dim);
	for (int li = 0; li < dr->nlookups; li++)
	{
		DimTestLookup *lk = &dr->lookups[li];
		const SiftAggXDim *xd = &x->dim[xt_dim + li];

		for (int c = 0; c < SIFT_STAR_MAX_KEYS; c++)
			lk->key_attr_slot[c] = -1;
		for (int c = 0; c < xd->nkeys; c++)
		{
			if (xd->kx[c] > 0)
			{
				Expr	   *ke = list_nth(x->kexpr, xd->kx[c] - 1);
				List	   *vars = NIL;
				SiftAggPgIn kpin[SIFT_AGG_MAX_COLS];
				int			knin;

				sift_agg_pgexpr_vars(ke, 1, 0, &vars);
				knin = list_length(vars);
				for (int j = 0; j < knin; j++)
				{
					const int	ri = ((const Var *) list_nth(vars, j))->varattno - 1;
					const SiftAggCol *rc = &x->rcol[ri];

					lk->krcol[c][j] = ri;
					kpin[j] = (SiftAggPgIn) {.typid = rc->typid,.scale = rc->scale};
					if (rc->src == SAGG_SRC_ATTR)
					{
						lk->k_gdata[c][j] = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
						lk->k_gvalid[c][j] = MemoryContextAllocZero(cx, SIFT_VEC_WORDS * sizeof(uint64));
					}
					else if (rc->src == SAGG_SRC_DIM)
					{
						if (rc->dim < x->nmain)
							dr->need_main_dim |= UINT32_C(1) << rc->dim;
						alloc_dim_pay(cx, rc->typid, &lk->k_ptype[c][j], &lk->k_pdata[c][j], &lk->k_pvalid[c][j],
									  &lk->k_typlen[c][j], &lk->k_typbyval[c][j]);
					}
				}
				lk->kpg[c] = sift_agg_pgexpr_open(cx, NULL, sift_agg_pgexpr_renumber(ke, 1, 0, vars), knin, kpin);
				if (params != NULL)
					lk->kpg[c]->econtext->ecxt_param_list_info = params;
				lk->kpg[c]->restype = getBaseType(exprType((Node *) ke));
				sift_vx_out_init(&lk->kout[c], cx);
			}
			else if (xd->fsrc[c] == SAGG_SRC_DIM)
			{
				if (xd->fdim[c] < x->nmain)
					dr->need_main_dim |= UINT32_C(1) << xd->fdim[c];
				alloc_dim_pay(cx, xd->ftype[c], &lk->key_ptype[c], &lk->key_pdata[c], &lk->key_pvalid[c],
							  &lk->key_typlen[c], &lk->key_typbyval[c]);
			}
		}
		lk->match = MemoryContextAllocZero(cx, SIFT_VEC_LEN * sizeof(uint32));
		if (on_list != NIL && li < list_length(on_list))
		{
			const List *on_spec = (const List *) list_nth(on_list, li);

			if (on_spec != NIL)
				lk->on_pred = open_pred(cx, x, on_spec, params, &dr->need_main_dim);
		}
	}
	for (int md = 0; md < x->nmain; md++)
		if ((dr->need_main_dim >> md) & 1)
		{
			dr->m_match[md] = MemoryContextAllocZero(cx, SIFT_VEC_LEN * sizeof(uint32));
			for (int mk = 0; mk < x->dim[md].nkeys; mk++)
			{
				dr->m_gdata[md][mk] = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
				dr->m_gvalid[md][mk] = MemoryContextAllocZero(cx, SIFT_VEC_WORDS * sizeof(uint64));
			}
		}
	return dr;
}

static int
dim_key_slot(const SiftAggXDim *dim, int key, SiftAggTestColumnSlot slot, void *arg)
{
	if (sift_agg_xdim_key_is_col(dim, key) && dim->fsrc[key] == SAGG_SRC_ATTR)
	{
		const SiftAggCol col = sift_agg_xdim_key_col(dim, key);

		return slot(arg, &col);
	}
	return -1;
}

static void
bind_pred(DimTestPred *pr, SiftAggTestColumnSlot slot, void *arg)
{
	for (int i = 0; i < pr->pg->nin; i++)
		if (pr->col[i].src == SAGG_SRC_ATTR)
			pr->attr_slot[i] = slot(arg, &pr->col[i]);
}

void
sift_agg_dim_test_bind(MemoryContext cx, const SiftAggExt *x, DimTestRes *dr, int xt_dim,
					   SiftAggTestColumnSlot slot, void *arg, int *rcol_slot,
					   int main_key_slot[][SIFT_STAR_MAX_KEYS])
{
	for (int li = 0; li < dr->nlookups; li++)
	{
		DimTestLookup *lk = &dr->lookups[li];
		const SiftAggXDim *xd = &x->dim[xt_dim + li];

		for (int c = 0; c < xd->nkeys; c++)
		{
			lk->key_attr_slot[c] = dim_key_slot(xd, c, slot, arg);
			if (lk->key_attr_slot[c] >= 0)
				lk->gdata[c] = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
			for (int j = 0; lk->kpg[c] != NULL && j < lk->kpg[c]->nin; j++)
			{
				const int	ri = lk->krcol[c][j];

				if (x->rcol[ri].src == SAGG_SRC_ATTR)
					rcol_slot[ri] = slot(arg, &x->rcol[ri]);
			}
		}
		if (lk->on_pred != NULL)
			bind_pred(lk->on_pred, slot, arg);
	}
	bind_pred(dr->res, slot, arg);
	for (int md = 0; md < x->nmain; md++)
		if ((dr->need_main_dim >> md) & 1)
			for (int c = 0; c < x->dim[md].nkeys; c++)
				main_key_slot[md][c] = dim_key_slot(&x->dim[md], c, slot, arg);
}

static void
slice_vec(SiftVec *dst, const SiftVec *src, uint32 at, uint32 cnt)
{
	*dst = *src;
	if (dst->data != NULL)
		dst->data = (char *) dst->data + (Size) at * sift_gather_width(dst->type);
	if (dst->valid != NULL)
		dst->valid += at / 64;
	dst->len = (uint16) cnt;
}

static void
gather_star_col(const SiftStarDim *dim, int slot, const uint32 *match, uint32 cnt, SiftVecType ptype, Oid typid, int16 typlen, bool typbyval, void *pdata, uint64 *pvalid, SiftVec *out)
{
	*out = (SiftVec) {.data = pdata,.valid = pvalid,.len = (uint16) cnt,.all_valid = false,.dense = true,.type = ptype,.typid = typid,.typlen = typlen,.typbyval = typbyval};
	if (dim == NULL || (dim->nrows == 0 && dim->lazy == NULL) || match == NULL)
	{
		memset(pvalid, 0, SIFT_VEC_WORDS * sizeof(uint64));
		return;
	}
	if (ptype == SVEC_STRVIEW)
		sift_star_gather_str(dim, slot, match, (uint16) cnt, (SiftStrView *) pdata, pvalid);
	else if (ptype == SVEC_DATUM && dim->shape.pcls[slot] == SSC_STR)
		sift_star_gather_datum(dim, slot, match, (uint16) cnt, (uint64 *) pdata, pvalid);
	else
		sift_star_gather_bits(dim, slot, match, (uint16) cnt, (uint64 *) pdata, pvalid);
}

static void
probe_main_dims(const SiftAggExt *x, const struct SiftAggStarRun *star, DimTestRes *dr,
				int main_key_slot[][SIFT_STAR_MAX_KEYS], const SiftVec *col, const uint32 *idx,
				uint32 cnt, const uint64 *mask, const SiftStarDim *mdims[])
{
	for (int md = 0; md < x->nmain; md++)
	{
		const SiftAggXDim *mxd = &x->dim[md];
		SiftStarProbe mpr = {.n = (uint16) cnt,.active = mask};
		SiftVec		mkv[SIFT_STAR_MAX_KEYS];

		mdims[md] = NULL;
		if (!((dr->need_main_dim >> md) & 1))
			continue;
		mdims[md] = sift_agg_star_dim(star, md);
		if (mdims[md] == NULL || (mdims[md]->nrows == 0 && mdims[md]->lazy == NULL))
			continue;
		for (int mk = 0; mk < mxd->nkeys; mk++)
		{
			SIFT_INVARIANT(main_key_slot[md][mk] >= 0, "main dim key slot is bound for test_dim probe");
			sift_vec_gather(&mkv[mk], dr->m_gvalid[md][mk], dr->m_gdata[md][mk], &col[main_key_slot[md][mk]], idx, cnt);
			mpr.key[mk] = &mkv[mk];
		}
		sift_star_probe(mdims[md], &mpr, dr->m_match[md]);
	}
}

static void
eval_pred(const SiftAggExt *x, const struct SiftAggStarRun *star, DimTestRes *dr, DimTestPred *pr,
		  const SiftVec *ev, const SiftVec *col, const uint32 *idx, uint32 at, uint32 cnt,
		  const SiftStarDim *const *mdims, const SiftBatchSel *bs)
{
	SiftVec		iv[SIFT_AGG_MAX_COLS];
	const SiftVec *in[SIFT_AGG_MAX_COLS];

	for (int i = 0; i < pr->pg->nin; i++)
	{
		const SiftAggCol *c = &pr->col[i];

		if (c->src == SAGG_SRC_ELEM)
			slice_vec(&iv[i], &ev[c->slot], at, cnt);
		else if (c->src == SAGG_SRC_ATTR)
			sift_vec_gather(&iv[i], pr->gvalid[i], pr->gdata[i], &col[pr->attr_slot[i]], idx, cnt);
		else
		{
			const SiftStarDim *sd = c->dim < x->nmain ? mdims[c->dim] : sift_agg_star_dim(star, c->dim);
			const uint32 *sm = c->dim < x->nmain ? dr->m_match[c->dim] : dr->lookups[c->dim - dr->xt_dim].match;

			gather_star_col(sd, c->slot, sm, cnt, pr->ptype[i], c->typid, pr->typlen[i], pr->typbyval[i],
							pr->pdata[i], pr->pvalid[i], &iv[i]);
		}
		in[i] = &iv[i];
	}
	sift_agg_pgexpr_eval(pr->pg, in, bs);
}

static void
filter_lookup_on(const SiftAggExt *x, const struct SiftAggStarRun *star, DimTestRes *dr,
				 DimTestLookup *lk, const SiftStarDim *dim, const SiftVec *ev, const SiftVec *col,
				 const uint32 *idx, uint32 at, uint32 cnt, uint32 words,
				 const SiftStarDim *const *mdims, const SiftBatchSel *bs)
{
	SiftBatchSel obs = {.n_raw = (uint16) cnt};
	uint64		pending = 0;

	for (uint32 w = 0; w < words; w++)
	{
		uint64		m = 0;

		for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint32 bit = (uint32) __builtin_ctzll(bits);

			if (lk->match[w * 64 + bit] != 0)
				m |= UINT64CONST(1) << bit;
		}
		obs.mask[w] = m;
		pending |= m;
	}
	while (pending != 0)
	{
		uint64		next_pending = 0;

		eval_pred(x, star, dr, lk->on_pred, ev, col, idx, at, cnt, mdims, &obs);
		for (uint32 w = 0; w < words; w++)
		{
			uint64		retry = 0;

			for (uint64 bits = obs.mask[w]; bits != 0; bits &= bits - 1)
			{
				const uint32 bit = (uint32) __builtin_ctzll(bits);
				const uint32 r = w * 64 + bit;

				if (!lk->on_pred->pg->isnull[r] && DatumGetBool(lk->on_pred->pg->vals[r]))
					continue;
				lk->match[r] = dim->dense ? 0 : dim->next[lk->match[r] - 1];
				if (lk->match[r] != 0)
					retry |= UINT64CONST(1) << bit;
			}
			obs.mask[w] = retry;
			next_pending |= retry;
		}
		pending = next_pending;
	}
}

void
sift_agg_dim_test_eval(const SiftAggExt *x, const struct SiftAggStarRun *star, DimTestRes *dr,
					   const int *rcol_slot, int main_key_slot[][SIFT_STAR_MAX_KEYS],
					   uint32 *row_idx, uint64 *keep, const SiftVec *ev, const SiftVec *col,
					   const uint32 *par, uint32 row, uint32 lo, uint32 hi)
{
	if (par == NULL)
		for (uint32 i = 0; i < Min(hi - lo, SIFT_VEC_LEN); i++)
			row_idx[i] = row;
	for (uint32 at = lo - lo % 64; at < hi; at += SIFT_VEC_LEN)
	{
		const uint32 cnt = Min(SIFT_VEC_LEN, hi - at);
		const uint32 words = (cnt + 63) / 64;
		const uint32 *idx = par != NULL ? par + at : row_idx;
		SiftBatchSel bs = {.n_raw = (uint16) cnt};
		SiftVec		kv[SIFT_STAR_MAX_KEYS];
		const SiftStarDim *mdims[SIFT_STAR_MAX_DIMS];
		uint64		any = 0,
					pass;

		for (uint32 w = 0; w < words; w++)
			bs.mask[w] = keep[at / 64 + w];
		if (at < lo)
			bs.mask[0] &= ~UINT64CONST(0) << (lo - at);
		if (cnt & 63)
			bs.mask[words - 1] &= (UINT64CONST(1) << (cnt & 63)) - 1;
		for (uint32 w = 0; w < words; w++)
			any |= bs.mask[w];
		if (any == 0)
			continue;
		if (dr->need_main_dim != 0)
			probe_main_dims(x, star, dr, main_key_slot, col, idx, cnt, bs.mask, mdims);
		for (int li = 0; li < dr->nlookups; li++)
		{
			DimTestLookup *lk = &dr->lookups[li];
			const int	dim_idx = dr->xt_dim + li;
			const SiftAggXDim *xd = &x->dim[dim_idx];
			const SiftStarDim *dim = sift_agg_star_dim(star, dim_idx);

			if (dim != NULL && (dim->nrows > 0 || dim->lazy != NULL))
			{
				SiftStarProbe pr = {.n = (uint16) cnt,.active = bs.mask};

				for (int c = 0; c < xd->nkeys; c++)
				{
					if (xd->kx[c] > 0)
					{
						SiftVec		kin_v[SIFT_AGG_MAX_COLS];
						const SiftVec *kin[SIFT_AGG_MAX_COLS];

						for (int j = 0; j < lk->kpg[c]->nin; j++)
						{
							const int	ri = lk->krcol[c][j];
							const SiftAggCol *rc = &x->rcol[ri];

							if (rc->src == SAGG_SRC_DIM)
							{
								const SiftStarDim *sd = rc->dim < x->nmain ? mdims[rc->dim] : sift_agg_star_dim(star, rc->dim);
								const uint32 *sm = rc->dim < x->nmain ? dr->m_match[rc->dim] : dr->lookups[rc->dim - dr->xt_dim].match;

								gather_star_col(sd, rc->slot, sm, cnt, lk->k_ptype[c][j],
												rc->typid, lk->k_typlen[c][j], lk->k_typbyval[c][j], lk->k_pdata[c][j], lk->k_pvalid[c][j], &kin_v[j]);
							}
							else if (rc->src == SAGG_SRC_ELEM)
								slice_vec(&kin_v[j], &ev[rc->slot], at, cnt);
							else
							{
								SIFT_INVARIANT(rcol_slot[ri] >= 0, "test_dim kexpr attribute slot is bound");
								sift_vec_gather(&kin_v[j], lk->k_gvalid[c][j], lk->k_gdata[c][j], &col[rcol_slot[ri]], idx, cnt);
							}
							kin[j] = &kin_v[j];
						}
						sift_agg_pgexpr_derive(lk->kpg[c], kin, &bs, &lk->kout[c]);
						pr.key[c] = &lk->kout[c].vec;
						continue;
					}
					if (xd->fsrc[c] == SAGG_SRC_ELEM)
						slice_vec(&kv[c], &ev[xd->fslot[c]], at, cnt);
					else if (xd->fsrc[c] == SAGG_SRC_DIM)
					{
						const int	fd = xd->fdim[c];
						const SiftStarDim *sd = fd < x->nmain ? mdims[fd] : sift_agg_star_dim(star, fd);
						const uint32 *sm = fd < x->nmain ? dr->m_match[fd] : dr->lookups[fd - dr->xt_dim].match;

						gather_star_col(sd, xd->fslot[c], sm, cnt, lk->key_ptype[c],
										xd->ftype[c], lk->key_typlen[c], lk->key_typbyval[c], lk->key_pdata[c], lk->key_pvalid[c], &kv[c]);
					}
					else
					{
						SIFT_INVARIANT(lk->key_attr_slot[c] >= 0 && lk->gdata[c] != NULL, "test_dim key attribute slot is bound");
						sift_vec_gather(&kv[c], lk->gvalid[c], lk->gdata[c], &col[lk->key_attr_slot[c]], idx, cnt);
					}
					pr.key[c] = &kv[c];
				}
				sift_star_probe(dim, &pr, lk->match);
				if (lk->on_pred != NULL)
					filter_lookup_on(x, star, dr, lk, dim, ev, col, idx, at, cnt, words, mdims, &bs);
				if (xd->mode == SAGG_J_INNER_EQUI)
				{
					any = 0;
					sift_star_apply(dim, lk->match, NULL, (uint16) cnt, bs.mask);
					for (uint32 w = 0; w < words; w++)
					{
						any |= bs.mask[w];
						keep[at / 64 + w] &= bs.mask[w];
					}
					if (any == 0)
						break;
				}
			}
			else if (xd->mode == SAGG_J_INNER_EQUI)
			{
				for (uint32 w = 0; w < words; w++)
					keep[at / 64 + w] &= ~bs.mask[w];
				any = 0;
				break;
			}
			else
				memset(lk->match, 0, cnt * sizeof(uint32));
		}
		if (any == 0)
			continue;
		eval_pred(x, star, dr, dr->res, ev, col, idx, at, cnt, mdims, &bs);
		for (uint32 w = 0; w < words; w++)
		{
			pass = 0;
			for (uint64 bits = bs.mask[w]; bits != 0; bits &= bits - 1)
			{
				const uint32 bit = (uint32) __builtin_ctzll(bits);
				const uint32 r = w * 64 + bit;

				if (!dr->res->pg->isnull[r] && DatumGetBool(dr->res->pg->vals[r]))
					pass |= UINT64CONST(1) << bit;
			}
			keep[at / 64 + w] &= ~bs.mask[w] | pass;
		}
	}
}
