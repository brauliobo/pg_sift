/*
 * col/f2/agg/unnest/par_gen.c - generalized compute-thread plan, worker fill (pure C, zero PG calls),
 * and leader fold for SAGG_E_EACH / SAGG_E_EACH_TEXT, dict-derived expressions, and broadcast LEFT JOIN dims.
 */
/* check-memory: allow-allocs the workers follow the threads of the pool and the columns of one statement, never the rows of the table */
#include "postgres.h"

#include "catalog/pg_type_d.h"

#include "agg/fsum.h"
#include "agg/par/pinrun.h"
#include "agg/settings.h"
#include "agg/star/dense.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/unnest/par_int.h"
#include "core/limits.h"
#include "core/popcount.h"

static inline bool
bit_at(const uint64 *m, uint32 i)
{
	return m == NULL || ((m[i >> 6] >> (i & 63)) & 1);
}

static bool
slot_to_src(const UnRun *u, int pipe_slot, Oid typid, UnParSrc *out)
{
	const SiftAggPipe *p = u->pipe;

	if (pipe_slot < 0)
		return false;
	if (pipe_slot < u->ncols)
	{
		if (u->cols[pipe_slot].json)
			return false;
		*out = (UnParSrc) {.kind = UPS_ATTR,.slot = pipe_slot,.typid = typid};
		return true;
	}
	if (pipe_slot < u->ncols + u->nel)
	{
		*out = (UnParSrc) {.kind = UPS_ELEM,.slot = pipe_slot - u->ncols,.typid = typid};
		return true;
	}
	if (pipe_slot < u->ncols + u->nel + u->spec->nderive)
	{
		const int	dk = pipe_slot - (u->ncols + u->nel);

		if (!sift_f2_unnest_dict_drv_active(u, dk))
			return false;
		*out = (UnParSrc) {.kind = UPS_DERIVE,.slot = dk,.typid = typid};
		return true;
	}
	for (int d = 0; d < p->ndims; d++)
	{
		const int	pay0 = p->pay_slot[d];
		const int	npay = u->x->dim[d].npay;

		if (pipe_slot >= pay0 && pipe_slot < pay0 + npay)
		{
			const SiftAggClass cls = sift_agg_class(typid);

			if (cls != SAGG_C_I32 && cls != SAGG_C_I64 && cls != SAGG_C_BOOL && cls != SAGG_C_F64 && cls != SAGG_C_TEXT)
				return false;
			*out = (UnParSrc) {.kind = UPS_DIM,.slot = d,.pay = pipe_slot - pay0,.typid = typid};
			return true;
		}
	}
	return false;
}

static bool
src_type_int_class(Oid typid)
{
	const SiftAggClass cls = sift_agg_class(typid);

	return cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL;
}

bool
sift_f2_unnest_par_build_plan(const UnRun *u, SiftParWordShape *sh, UnParPlan *plan)
{
	const SiftAggSpec *sp;
	const SiftAggPipe *p;
	const SiftAggExt *x;

	if (u == NULL || u->pipe == NULL)
		return false;
	sp = u->spec;
	p = u->pipe;
	x = u->x;
	if (sp->is_table || sp->nparts != 0 || sp->rows || sp->nsets != 0 ||
		sp->nfilters != 0 || sp->lock_k != 0 || sp->affine || sp->jsonqual != NIL || OidIsValid(sp->text_indexoid) ||
		sp->naggs < 0 || (sp->naggs == 0 && sp->nkeys == 0) || sp->naggs > SIFT_PAR_WORD_AGGS || sp->topk != 0 || sp->nkeys > sift_limit(par_group_keys, SIFT_PAR_GROUP_MAX_KEYS) ||
		x->series.lo > 0 || x->elem.semi || x->resid != NIL || x->jexpr != NIL || x->ndims > SIFT_STAR_MAX_DIMS ||
		p->rows != NULL || u->ncols > SIFT_UN_COLS_MAX)
		return false;
	*sh = (SiftParWordShape) {.nk = sp->nkeys};
	*plan = (UnParPlan) {.active = true,.ndims = x->ndims,.dict_dim_mask = 0,.parent_dim_mask = 0};
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];
		SiftAggJoinMode mode;
		bool		all_attr = xd->nkeys > 0;

		if (p->dim[d] == NULL)
			return false;
		mode = p->dim[d]->shape.mode;
		if ((mode != SAGG_J_LEFT_EQUI && mode != SAGG_J_INNER_EQUI) || x->on[d] != NIL ||
			p->found[d] != NULL || p->nparts[d] != 1 || xd->first_row || xd->probed)
			return false;
		plan->dim[d] = p->dim[d];
		plan->dmode[d] = mode;
		plan->dnkeys[d] = xd->nkeys;
		if (sift_f2_unnest_dict_dim_1key(u, d))
		{
			plan->dict_dim_mask |= UINT32_C(1) << d;
			continue;
		}
		for (int k = 0; k < xd->nkeys; k++)
		{
			if (sift_agg_class(xd->ftype[k]) != SAGG_C_TEXT && !src_type_int_class(xd->ftype[k]))
				return false;
			if (xd->kx[k] == 0)
			{
				if (!slot_to_src(u, p->fslot[d][k], xd->ftype[k], &plan->dkey[d][k]))
					return false;
				all_attr &= plan->dkey[d][k].kind == UPS_ATTR;
			}
			else
			{
				int			aslot,
							ak,
							ek;

				if (!sift_f2_unnest_dict_dim_2key(u, d, &aslot, &ak, &ek) || k != ek)
					return false;
				plan->dkey[d][k] = (UnParSrc) {.kind = UPS_DIM_KEXPR,.slot = d,.typid = xd->ftype[k]};
				all_attr = false;
			}
		}
		if (all_attr)
			plan->parent_dim_mask |= UINT32_C(1) << d;
	}
	for (int i = 0; i < sp->nkeys; i++)
	{
		const SiftAggCol *c = &sp->key[i];
		const SiftAggClass cls = sift_agg_class(c->typid);

		if (sift_agg_key_generic(sp, c) || !slot_to_src(u, p->key_slot[i], c->typid, &plan->key[i]))
			return false;
		if (cls == SAGG_C_TEXT)
			sh->gs.strs |= UINT32_C(1) << i;
		else if (!src_type_int_class(c->typid))
			return false;
	}
	{
		const int	max_sums = (int) sift_limit(par_group_sums, SIFT_PAR_GROUP_MAX_SUM);

		for (int j = 0; j < sp->naggs; j++)
		{
			const SiftAggCall *a = &sp->agg[j];
			UnParAgg   *pa = &plan->agg[j];

			sh->n_slot[j] = sh->v_slot[j] = -1;
			if (a->fclause != 0 || a->nxcols != 0)
				return false;
			pa->kind = a->kind;
			pa->n_slot = pa->v_slot = -1;
			if (a->kind == SAGG_COUNT_STAR)
				continue;
			if (!slot_to_src(u, p->arg_slot[j], a->arg.typid, &pa->src))
				return false;
			if (a->kind == SAGG_COUNT)
			{
				if (sh->nsum + 1 > max_sums)
					return false;
				pa->n_slot = sh->n_slot[j] = sh->nsum++;
				continue;
			}
			if (a->kind != SAGG_SUM && a->kind != SAGG_AVG)
				return false;
			if (a->arg.typid == FLOAT8OID)
			{
				if (sift_agg_exact_float || sh->nsum + 4 > max_sums)
					return false;
				pa->is_float = true;
				pa->v_slot = sh->v_slot[j] = sh->nsum;
				sh->gs.float_sums |= UINT64CONST(1) << sh->nsum;
				sh->gs.avg_sums |= (uint64) (a->kind == SAGG_AVG) << sh->nsum;
				sh->nsum += 4;
			}
			else if (a->arg.typid == INT8OID)
			{
				if (sh->nsum + 3 > max_sums)
					return false;
				pa->is_wide = true;
				pa->n_slot = sh->n_slot[j] = sh->nsum++;
				pa->v_slot = sh->v_slot[j] = sh->nsum;
				sh->gs.wide_sums |= UINT64CONST(1) << sh->nsum;
				sh->nsum += 2;
			}
			else if (a->arg.typid == INT2OID || a->arg.typid == INT4OID)
			{
				if (sh->nsum + 2 > max_sums)
					return false;
				pa->n_slot = sh->n_slot[j] = sh->nsum++;
				pa->v_slot = sh->v_slot[j] = sh->nsum++;
			}
			else
				return false;
		}
	}
	sh->gs.nk = Max(sp->nkeys, 1);
	sh->gs.nsum = sh->nsum;
	return sift_par_group_spec_holds(&sh->gs);
}

bool
sift_f2_unnest_par_ok(const UnRun *u)
{
	SiftParWordShape sh;
	UnParPlan	plan;

	return sift_par_unnest_shape(u->spec, &sh) || sift_f2_unnest_par_build_plan(u, &sh, &plan);
}

UnParWorker *
sift_f2_unnest_par_worker_new(MemoryContext cx, const SiftParWordShape *sh)
{
	UnParWorker *w = MemoryContextAllocAligned(cx, sizeof(UnParWorker), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);

	for (int j = 0; j < sh->gs.nk; j++)
		if (sift_par_group_is_str(&sh->gs, j))
			w->str[j] = MemoryContextAlloc(cx, (size_t) SIFT_UN_PAIRS_MAX * sizeof(SiftStrRef));
		else
			w->key[j] = MemoryContextAlloc(cx, (size_t) SIFT_UN_PAIRS_MAX * sizeof(uint64));
	for (int m = 0; m < sh->nsum; m++)
		w->arg[m] = MemoryContextAlloc(cx, (size_t) SIFT_UN_PAIRS_MAX * sizeof(uint64));
	return w;
}

static inline void
read_src_cell(const UnParPlan *plan, const UnParSlot *sl, const UnParSrc *s, uint32 pidx, uint32 eidx, const uint32 match[SIFT_STAR_MAX_DIMS],
			  bool *valid_out, int64 *i_out, double *f_out, SiftStrRef *str_out)
{
	const SiftVec *v;
	uint32		idx;

	switch (s->kind)
	{
		case UPS_ATTR:
			v = &sl->base.col[s->slot];
			idx = pidx;
			*valid_out = v->all_valid || bit_at(v->valid, idx);
			break;
		case UPS_ELEM:
			if (eidx == SIFT_UNNEST_NONE)
			{
				*valid_out = false;
				return;
			}
			v = &sl->base.elem[s->slot];
			idx = eidx;
			*valid_out = v->all_valid || bit_at(v->valid, idx);
			break;
		case UPS_DERIVE:
			{
				const uint32 code = eidx == SIFT_UNNEST_NONE ? sl->dict_n : sl->dict_codes[eidx];
				const SiftVecType t = sl->drv_type[s->slot];

				*valid_out = ((sl->drv_valid[s->slot][code >> 6] >> (code & 63)) & 1) != 0;
				if (!*valid_out)
					return;
				if (t == SVEC_STRVIEW)
				{
					const SiftStrView *sv = &((const SiftStrView *) sl->drv_data[s->slot])[code];

					*str_out = (SiftStrRef) {(const uint8 *) sift_vstr_bytes(sv), sv->len};
				}
				else if (t == SVEC_F64)
					*f_out = ((const double *) sl->drv_data[s->slot])[code];
				else if (t == SVEC_I32)
					*i_out = ((const int32 *) sl->drv_data[s->slot])[code];
				else if (t == SVEC_BOOL)
					*i_out = ((const uint8 *) sl->drv_data[s->slot])[code];
				else
					*i_out = ((const int64 *) sl->drv_data[s->slot])[code];
				return;
			}
		case UPS_DIM:
			{
				const SiftStarDim *dim = plan->dim[s->slot];
				const uint32 row = match[s->slot];
				const int	pay = s->pay;

				if (row == 0 || sift_star_pay_null(dim, pay, row - 1))
				{
					*valid_out = false;
					return;
				}
				*valid_out = true;
				if (dim->shape.pcls[pay] == SSC_STR)
				{
					const uint64 off = sift_star_pay_bits(dim, pay, row - 1);
					const uint32 len = sift_star_pay_len(dim, pay, row - 1);

					*str_out = (SiftStrRef) {(const uint8 *) (dim->arena + off), len};
				}
				else if (dim->shape.pcls[pay] == SSC_F64)
				{
					const uint64 bits = sift_star_pay_bits(dim, pay, row - 1);

					memcpy(f_out, &bits, sizeof(double));
				}
				else
					*i_out = (int64) sift_star_pay_bits(dim, pay, row - 1);
				return;
			}
		default:
			*valid_out = false;
			return;
	}
	if (!*valid_out)
		return;
	if (v->type == SVEC_STRVIEW)
	{
		const SiftStrView *sv = &((const SiftStrView *) v->data)[idx];

		*str_out = (SiftStrRef) {(const uint8 *) sift_vstr_bytes(sv), sv->len};
	}
	else if (v->type == SVEC_DICT32)
	{
		const SiftGranuleDict *d = v->dict;
		const uint32 code = ((const uint32 *) v->data)[idx];

		*str_out = (SiftStrRef) {(const uint8 *) (d->bytes + d->off[code]), d->off[code + 1] - d->off[code]};
	}
	else if (v->type == SVEC_F64)
		*f_out = ((const double *) v->data)[idx];
	else if (v->type == SVEC_I32)
		*i_out = ((const int32 *) v->data)[idx];
	else if (v->type == SVEC_BOOL)
		*i_out = ((const uint8 *) v->data)[idx];
	else
		*i_out = ((const int64 *) v->data)[idx];
}

static bool
build_probe_vec(const UnParPlan *plan, UnParWorker *w, const UnParSlot *sl, int k, const UnParSrc *src, uint32 m)
{
	SiftVec	   *v = &w->dkey_v[k];
	uint64	   *valid = w->dkey_valid[k];
	bool		all_valid = true;

	memset(valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	if (src->kind == UPS_DIM_KEXPR)
	{
		const UnParSlotKexpr *ke = &sl->kexpr[src->slot];
		const size_t kw = ke->width;
		const bool	is_str = ke->type == SVEC_STRVIEW;

		if (!ke->active || (ke->type != SVEC_STRVIEW && ke->type != SVEC_I32 &&
							ke->type != SVEC_I64 && ke->type != SVEC_BOOL))
			return false;
		for (uint32 i = 0; i < m; i++)
		{
			const uint32 e = w->eidx[i];
			const uint32 code = e == SIFT_UNNEST_NONE ? sl->dict_n : sl->dict_codes[e];

			if ((ke->valid[code >> 6] >> (code & 63)) & 1)
			{
				valid[i >> 6] |= UINT64CONST(1) << (i & 63);
				if (is_str)
					w->dkey_s[k][i] = ((const SiftStrView *) ke->data)[code];
				else if (ke->type == SVEC_I32)
					w->dkey_i[k][i] = ((const int32 *) ke->data)[code];
				else if (ke->type == SVEC_BOOL)
					w->dkey_i[k][i] = ((const uint8 *) ke->data)[code];
				else
					memcpy(&w->dkey_i[k][i], (const char *) ke->data + (size_t) code * kw, Min(kw, sizeof(int64)));
			}
			else
				all_valid = false;
		}
		*v = (SiftVec) {.type = is_str ? SVEC_STRVIEW : SVEC_I64,.data = is_str ? (void *) w->dkey_s[k] : (void *) w->dkey_i[k],
			.valid = valid,.len = (uint16) m,.all_valid = all_valid,.dense = true};
		return true;
	}
	if (src->kind == UPS_ATTR || src->kind == UPS_ELEM || src->kind == UPS_DERIVE)
	{
		const SiftAggClass cls = sift_agg_class(src->typid);
		const bool	is_str = cls == SAGG_C_TEXT;
		uint32		dummy[SIFT_STAR_MAX_DIMS] = {0};

		for (uint32 i = 0; i < m; i++)
		{
			bool		ok = false;
			int64		iv = 0;
			double		fv = 0;
			SiftStrRef	sr = {0};

			read_src_cell(plan, sl, src, w->pidx[i], w->eidx[i], dummy, &ok, &iv, &fv, &sr);
			if (ok)
			{
				valid[i >> 6] |= UINT64CONST(1) << (i & 63);
				if (is_str)
					w->dkey_s[k][i] = sift_vstr_make((const char *) sr.p, sr.len);
				else
					w->dkey_i[k][i] = iv;
			}
			else
				all_valid = false;
		}
		*v = (SiftVec) {.type = is_str ? SVEC_STRVIEW : SVEC_I64,.data = is_str ? (void *) w->dkey_s[k] : (void *) w->dkey_i[k],
			.valid = valid,.len = (uint16) m,.all_valid = all_valid,.dense = true};
		return true;
	}
	return false;
}

bool
sift_f2_unnest_par_gen_fill(const SiftAggSpec *spec, const SiftParWordShape *sh, const UnParPlan *plan,
							bool left, UnParWorker *w, const UnParSlot *sl, SiftParGroupBatch *out, SiftErr *err)
{
	const SiftArrayLayout lay = {.n_parents = sl->base.n,.n_elems = sl->base.nelems,
		.block_elem_off = sl->base.block_off,.lengths = sl->base.lengths,.offsets = sl->base.offsets};
	uint64		pmask[SIFT_VEC_WORDS];
	SiftUnnestIn in = {.lay = &lay,.parent_mask = pmask,.elem_mask = sl->base.emask,
		.doc_valid = sl->base.doc_valid,.left = left};
	SiftUnnestCursor cur = {0};
	uint64		none[SIFT_VEC_WORDS];
	uint32		out_n = 0;

	if (sl->serial_only)
		return sift_err_fill(err, SIFT_ERR_SERIAL, 0, 0, "non-dict granule"), false;
	memcpy(pmask, sl->base.mask, sizeof(pmask));
	for (uint32 pm = plan->parent_dim_mask; pm != 0; pm &= pm - 1)
	{
		const int	d = __builtin_ctz(pm);
		const SiftStarDim *dim = plan->dim[d];
		SiftStarProbe pr = {.n = (uint16) sl->base.n,.active = pmask};

		for (int k = 0; k < plan->dnkeys[d]; k++)
			pr.key[k] = &sl->base.col[plan->dkey[d][k].slot];
		sift_star_probe(dim, &pr, w->pmatch[d]);
		if (!dim->unique_keys)
		{
			for (uint32 r = 0; r < sl->base.n; r++)
				if (bit_at(pmask, r) && w->pmatch[d][r] != 0 && dim->next[w->pmatch[d][r] - 1] != 0)
					return sift_err_fill(err, SIFT_ERR_SERIAL, 0, 0, "multi-match dimension key"), false;
		}
		if (plan->dmode[d] == SAGG_J_INNER_EQUI)
			for (uint32 r = 0; r < sl->base.n; r++)
				if (w->pmatch[d][r] == 0)
					pmask[r >> 6] &= ~(UINT64CONST(1) << (r & 63));
	}
	while (!sift_unnest_done(&in, &cur))
	{
		const uint32 m = sift_unnest_expand(&in, &cur, w->pidx, w->eidx, SIFT_UN_BATCH, none);
		const uint32 words = (m + 63) / 64;

		if (m == 0)
			continue;
		memset(w->active, 0, sizeof(w->active));
		for (uint32 i = 0; i < m; i++)
			w->active[i >> 6] |= UINT64CONST(1) << (i & 63);
		for (int d = 0; d < plan->ndims; d++)
		{
			const SiftStarDim *dim = plan->dim[d];

			if ((plan->dict_dim_mask >> d) & 1)
			{
				if (!((sl->dict_dim_mask >> d) & 1))
					return sift_err_fill(err, SIFT_ERR_SERIAL, 0, 0, "missing dict dim"), false;
				for (uint32 i = 0; i < m; i++)
				{
					const uint32 e = w->eidx[i];
					const uint32 code = e == SIFT_UNNEST_NONE ? sl->dict_n : sl->dict_codes[e];

					w->match[d][i] = sl->dim_row[d][code];
					if (sl->dim_multi[d][code])
						return sift_err_fill(err, SIFT_ERR_SERIAL, 0, 0, "multi-match dimension key"), false;
				}
			}
			else if ((plan->parent_dim_mask >> d) & 1)
			{
				const uint32 *pm = w->pmatch[d];

				for (uint32 i = 0; i < m; i++)
					w->match[d][i] = pm[w->pidx[i]];
			}
			else
			{
				SiftStarProbe pr = {.n = (uint16) m,.active = w->active};

				for (int k = 0; k < plan->dnkeys[d]; k++)
				{
					if (!build_probe_vec(plan, w, sl, k, &plan->dkey[d][k], m))
						return sift_err_fill(err, SIFT_ERR_SERIAL, 0, 0, "unsupported probe key"), false;
					pr.key[k] = &w->dkey_v[k];
				}
				sift_star_probe(dim, &pr, w->match[d]);
				if (!dim->unique_keys)
				{
					for (uint32 i = 0; i < m; i++)
						if (w->match[d][i] != 0 && dim->next[w->match[d][i] - 1] != 0)
							return sift_err_fill(err, SIFT_ERR_SERIAL, 0, 0, "multi-match dimension key"), false;
				}
			}
			if (plan->dmode[d] == SAGG_J_INNER_EQUI)
				for (uint32 i = 0; i < m; i++)
					if (w->match[d][i] == 0)
						w->active[i >> 6] &= ~(UINT64CONST(1) << (i & 63));
		}
		for (uint32 ww = 0; ww < words; ww++)
			for (uint64 bits = w->active[ww]; bits != 0; bits &= bits - 1)
			{
				const uint32 i = ww * 64 + (uint32) __builtin_ctzll(bits);
				uint32		pmatch[SIFT_STAR_MAX_DIMS];

				if (out_n >= SIFT_UN_PAIRS_MAX)
					return sift_err_fill(err, SIFT_ERR_ARENA_FULL, 0, 0, "the pairs of the item are more than the sink holds"), false;
				for (int d = 0; d < plan->ndims; d++)
					pmatch[d] = w->match[d][i];
				if (sh->nk == 0)
					w->key[0][out_n] = 0;
				for (int j = 0; j < sh->nk; j++)
				{
					bool		ok = false;
					int64		iv = 0;
					double		fv = 0;
					SiftStrRef	sr = {0};

					read_src_cell(plan, sl, &plan->key[j], w->pidx[i], w->eidx[i], pmatch, &ok, &iv, &fv, &sr);
					if (sift_par_group_is_str(&sh->gs, j))
						w->str[j][out_n] = ok ? sr : (SiftStrRef) {NULL, SIFT_STR_NULL};
					else
					{
						const uint64 kw = ok ? ((uint64) iv ^ SIGN_FLIP) : NULL_WORD;

						if (ok && kw == NULL_WORD)
							return sift_err_fill(err, SIFT_ERR_SERIAL, 0, 0, "the NULL key word is the scan's"), false;
						w->key[j][out_n] = kw;
					}
				}
				for (int a = 0; a < spec->naggs; a++)
				{
					const UnParAgg *pa = &plan->agg[a];
					bool		ok = false;
					int64		iv = 0;
					double		fv = 0;
					SiftStrRef	sr = {0};

					if (pa->kind == SAGG_COUNT_STAR)
						continue;
					read_src_cell(plan, sl, &pa->src, w->pidx[i], w->eidx[i], pmatch, &ok, &iv, &fv, &sr);
					if (pa->kind == SAGG_COUNT)
					{
						w->arg[pa->n_slot][out_n] = ok ? 1 : 0;
						continue;
					}
					if (pa->is_float)
					{
						const AggAcc acc = fsum_of_double(fv, ok);

						w->arg[pa->v_slot + 0][out_n] = (uint64) acc.n;
						w->arg[pa->v_slot + 1][out_n] = acc.v0;
						w->arg[pa->v_slot + 2][out_n] = (uint64) acc.v1;
						w->arg[pa->v_slot + 3][out_n] = (uint64) acc.aux;
					}
					else
					{
						w->arg[pa->n_slot][out_n] = ok ? 1 : 0;
						w->arg[pa->v_slot][out_n] = ok ? (uint64) iv : 0;
						if (pa->is_wide)
							w->arg[pa->v_slot + 1][out_n] = ok ? (uint64) (iv >> 63) : 0;
					}
				}
				out_n++;
			}
	}
	out->n = out_n;
	for (int j = 0; j < SIFT_PAR_GROUP_MAX_KEYS; j++)
	{
		out->key[j] = w->key[j];
		out->str[j] = w->str[j];
	}
	for (int m = 0; m < sh->nsum; m++)
		out->arg[m] = w->arg[m];
	return true;
}

void
sift_f2_unnest_par_gen_fold(SiftAggGroup *g, const SiftAggSpec *spec, const SiftParWordShape *sh,
							const UnParPlan *plan, const SiftParGroupRow *row)
{
	int64		key[SIFT_AGG_MAX_KEYS] = {0};
	SiftAggStrIn str[SIFT_AGG_MAX_KEYS] = {{0}};
	SiftAggAccIn acc[SIFT_PAR_WORD_AGGS];
	uint64		nulls = 0;

	for (int i = 0; i < sh->nk; i++)
	{
		const bool	text = sift_par_group_is_str(&sh->gs, i);
		const bool	null = text ? row->str[i].len == SIFT_STR_NULL : row->key[i] == NULL_WORD;

		nulls |= (uint64) null << i;
		if (text)
			str[i] = (SiftAggStrIn) {(const char *) row->str[i].p, row->str[i].len};
		else
			key[i] = null ? 0 : (int64) (row->key[i] ^ SIGN_FLIP);
	}
	for (int j = 0; j < spec->naggs; j++)
	{
		const UnParAgg *pa = &plan->agg[j];

		acc[j] = (SiftAggAccIn) {.n = (int64) (pa->n_slot >= 0 ? row->sum[pa->n_slot] : row->count)};
		if (pa->v_slot >= 0)
		{
			if (pa->is_float)
			{
				acc[j].n = (int64) row->sum[pa->v_slot + 0];
				acc[j].v0 = row->sum[pa->v_slot + 1];
				acc[j].v1 = (int64) row->sum[pa->v_slot + 2];
				acc[j].aux = (int64) row->sum[pa->v_slot + 3];
				acc[j].fsum = true;
			}
			else if (pa->is_wide)
			{
				acc[j].v0 = row->sum[pa->v_slot];
				acc[j].v1 = (int64) row->sum[pa->v_slot + 1];
			}
			else
			{
				acc[j].v0 = row->sum[pa->v_slot];
				acc[j].v1 = (int64) acc[j].v0 < 0 ? -1 : 0;
			}
		}
	}
	sift_agg_group_fold_rec(g, key, str, nulls, acc);
}
