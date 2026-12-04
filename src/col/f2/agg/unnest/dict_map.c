/*
 * col/f2/agg/unnest/dict_map.c - setup, per-granule cache preparation, dictionary-level expression
 * evaluation, and parallel slot filling for shredded JSONB map-key unnest (dict_int.h).
 */
/* check-memory: allow-allocs arrays follow the columns of one statement or the dictionary entries of one granule */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/expr/pg.h"
#include "agg/pg_exec.h"
#include "agg/pipe.h"
#include "agg/star/star.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/unnest/dict_int.h"

void
udm_copy_vec_cell(MemoryContext cx, SiftVecType t, int16 typlen, bool typbyval, void *dst_arr, uint32 dst_idx, const void *src_arr, uint32 src_idx)
{
	if (t == SVEC_STRVIEW)
	{
		SiftStrView sv = ((const SiftStrView *) src_arr)[src_idx];

		if (sv.len > 12)
		{
			char	   *buf = MemoryContextAlloc(cx, sv.len);

			memcpy(buf, sift_vstr_bytes(&sv), sv.len);
			sv = sift_vstr_make(buf, sv.len);
		}
		((SiftStrView *) dst_arr)[dst_idx] = sv;
	}
	else if (t == SVEC_DATUM && !typbyval)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);

		((Datum *) dst_arr)[dst_idx] = datumCopy(((const Datum *) src_arr)[src_idx], false, typlen);
		MemoryContextSwitchTo(old);
	}
	else
	{
		const size_t w = sift_gather_width(t);

		memcpy((char *) dst_arr + (size_t) dst_idx * w, (const char *) src_arr + (size_t) src_idx * w, w);
	}
}

static bool
kexpr_reads_only_elem0(const SiftAggExt *x, const Expr *e, Oid *in_typid)
{
	List	   *vars = NIL;
	const SiftAggCol *c;

	if (!sift_agg_pgexpr_vars(e, SIFT_AGG_PGX_RELID, 0, &vars) || list_length(vars) != 1)
		return false;
	c = &x->rcol[((const Var *) linitial(vars))->varattno - 1];
	if (c->src != SAGG_SRC_ELEM || c->slot != 0 || c->derive != 0)
		return false;
	*in_typid = c->typid;
	return true;
}

static SiftAggPgExpr *
open_elem0_kexpr(MemoryContext cx, Expr *e, Oid in_typid)
{
	List	   *vars = NIL;
	SiftAggPgIn pin = {.typid = in_typid,.scale = 0};
	SiftAggPgExpr *pg;

	sift_agg_pgexpr_vars(e, SIFT_AGG_PGX_RELID, 0, &vars);
	pg = sift_agg_pgexpr_open(cx, NULL, sift_agg_pgexpr_renumber(e, SIFT_AGG_PGX_RELID, 0, vars), 1, &pin);
	pg->restype = getBaseType(exprType((Node *) e));
	return pg;
}

static bool
is_attr_scalar_key(const SiftAggXDim *xd, int k)
{
	SiftAggClass cls;

	if (xd->kx[k] != 0 || xd->fsrc[k] != SAGG_SRC_ATTR)
		return false;
	cls = sift_agg_unnest_class(xd->ftype[k]);
	return cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL;
}

static bool
is_elem0_join_key(const SiftAggExt *x, const SiftAggXDim *xd, int k, Oid *kexpr_intype, Expr **kexpr_out)
{
	*kexpr_out = NULL;
	*kexpr_intype = InvalidOid;
	if (xd->kx[k] == 0)
		return xd->fsrc[k] == SAGG_SRC_ELEM && xd->fslot[k] == 0;
	*kexpr_out = (Expr *) list_nth(x->kexpr, xd->kx[k] - 1);
	return kexpr_reads_only_elem0(x, *kexpr_out, kexpr_intype);
}

static bool
init_dim_mapping(UnRun *u, UnDictMap *dm)
{
	const SiftAggExt *x = u->x;
	const SiftAggXDim *xd;
	const SiftAggPipe *p = u->pipe;
	const SiftAggExec *ex = u->spec->exec;
	Oid			in_typid = InvalidOid;
	Expr	   *ke = NULL;

	if (x->ndims != 1 || x->on[0] != NIL || x->series.lo > 0 || x->elem.semi || p->rows != NULL || p->found[0] != NULL || p->nparts[0] != 1)
		return false;
	xd = &x->dim[0];
	if (xd->mode != SAGG_J_LEFT_EQUI || xd->first_row || xd->probed)
		return false;
	if (x->jexpr != NIL && ex != NULL && ex->joined != NULL)
		return false;
	if (xd->nkeys == 1)
	{
		if (!is_elem0_join_key(x, xd, 0, &in_typid, &ke))
			return false;
		dm->dim_1key = true;
		dm->elem_key_idx = 0;
	}
	else if (xd->nkeys == 2)
	{
		if (is_attr_scalar_key(xd, 0) && is_elem0_join_key(x, xd, 1, &in_typid, &ke))
		{
			dm->attr_key_idx = 0;
			dm->elem_key_idx = 1;
		}
		else if (is_attr_scalar_key(xd, 1) && is_elem0_join_key(x, xd, 0, &in_typid, &ke))
		{
			dm->attr_key_idx = 1;
			dm->elem_key_idx = 0;
		}
		else
			return false;
		dm->dim_1key = false;
		dm->attr_slot = p->fslot[0][dm->attr_key_idx];
	}
	else
		return false;
	if (ke != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(dm->cx);

		dm->dim_kexpr = open_elem0_kexpr(dm->cx, ke, in_typid);
		sift_vx_out_init(&dm->dim_kout, dm->cx);
		dm->dim_ktype = sift_agg_type_native(dm->dim_kexpr->restype) ? sift_agg_result_vec_type(dm->dim_kexpr->restype) : SVEC_DATUM;
		dm->dim_kwidth = sift_gather_width(dm->dim_ktype);
		get_typlenbyval(dm->dim_kexpr->restype, &dm->dim_ktyplen, &dm->dim_ktypbyval);
		MemoryContextSwitchTo(old);
	}
	for (int c = 0; c < xd->npay; c++)
	{
		const int	s = p->pay_slot[0] + c;

		dm->pay_data[c] = MemoryContextAllocAligned(dm->cx, SIFT_VEC_LEN * sift_gather_width(p->type[s]) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		dm->pay_valid[c] = MemoryContextAllocZero(dm->cx, SIFT_VEC_WORDS * sizeof(uint64));
	}
	if (x->jexpr != NIL)
	{
		MemoryContext old = MemoryContextSwitchTo(dm->cx);

		dm->njoined = list_length(x->jexpr);
		dm->joined = MemoryContextAllocZero(dm->cx, dm->njoined * sizeof(UnDictJoinExpr));
		for (int j = 0; j < dm->njoined; j++)
		{
			Expr	   *je = (Expr *) list_nth(x->jexpr, j);
			List	   *vars = NIL;
			SiftAggPgIn pin[SIFT_AGG_MAX_COLS];
			UnDictJoinExpr *uj = &dm->joined[j];

			sift_agg_pgexpr_vars(je, SIFT_AGG_PGX_RELID, 0, &vars);
			uj->nin = list_length(vars);
			for (int v = 0; v < uj->nin; v++)
			{
				const SiftAggCol *rc = &x->rcol[((const Var *) list_nth(vars, v))->varattno - 1];

				uj->rcol[v] = (int) (rc - x->rcol);
				pin[v] = (SiftAggPgIn) {.typid = rc->typid,.scale = rc->scale};
			}
			uj->pg = sift_agg_pgexpr_open(dm->cx, NULL, sift_agg_pgexpr_renumber(je, SIFT_AGG_PGX_RELID, 0, vars), uj->nin, pin);
			uj->pg->restype = getBaseType(exprType((Node *) je));
			sift_vx_out_init(&uj->out, dm->cx);
		}
		MemoryContextSwitchTo(old);
	}
	dm->dim_active = true;
	return true;
}

static bool
elem0_needed_outside_dict(const UnRun *u, const UnDictMap *dm)
{
	const int	slot0 = u->ncols;
	const SiftAggPipe *p = u->pipe;

	if (!u->eused[0])
		return false;
	for (int i = 0; i < u->spec->nkeys; i++)
		if (p->key_slot[i] == slot0)
			return true;
	for (int v = 0; v < sift_agg_spec_nvec(u->spec); v++)
		if (p->arg_slot[v] == slot0)
			return true;
	for (int k = 0; k < u->spec->nderive; k++)
		if (!dm->drv[k].active && u->spec->derive[k].kind == SVD_PG_EXPR)
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(u->spec, &u->spec->derive[k], &it);
			for (int c = 0; c < it.nin; c++)
				if (u->pgslot[k][c] == slot0)
					return true;
		}
		else if (!dm->drv[k].active)
		{
			for (int c = 0; c < u->arith[k].nin; c++)
				if (u->arith[k].in[c] == slot0)
					return true;
		}
	if (!dm->dim_active)
	{
		for (int d = 0; d < u->x->ndims; d++)
		{
			for (int k = 0; k < u->x->dim[d].nkeys; k++)
				if (p->fslot[d][k] == slot0)
					return true;
			if (u->x->on[d] != NIL)
				for (int i = 0; i < u->x->nrcol; i++)
					if (p->rslot[i] == slot0)
						return true;
		}
		if (u->x->resid != NIL || u->x->jexpr != NIL || u->x->kexpr != NIL)
			for (int i = 0; i < u->x->nrcol; i++)
				if (p->rslot[i] == slot0)
					return true;
	}
	else if (u->x->resid != NIL || dm->njoined > 0)
	{
		for (int i = 0; i < u->x->nrcol; i++)
			if (p->rslot[i] == slot0)
				return true;
	}
	return false;
}

void
sift_f2_unnest_dict_open(UnRun *u)
{
	const SiftAggElemFn fn = u->x->elem.fn;
	UnDictMap  *dm;
	MemoryContext cx;

	if (fn != SAGG_E_EACH && fn != SAGG_E_EACH_TEXT)
		return;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 unnest dict map");
	dm = MemoryContextAllocZero(cx, sizeof(UnDictMap));
	dm->cx = cx;
	dm->gcx = sift_mem_allocset_create(cx, "sift f2 unnest dict granule");
	for (int k = 0; k < u->spec->nderive; k++)
	{
		const SiftAggDerive *d = &u->spec->derive[k];
		SiftAggPgItem it;

		if (d->kind != SVD_PG_EXPR)
			continue;
		sift_agg_pgexpr_item(u->spec, d, &it);
		if (it.nin == 1 && it.col[0].src == SAGG_SRC_ELEM && it.col[0].slot == 0 && it.col[0].derive == 0)
		{
			UnDictDrv  *dr = &dm->drv[k];

			dr->active = true;
			dr->vtype = sift_agg_pgexpr_vec_type(u->spec, d);
			dr->width = sift_gather_width(dr->vtype);
			get_typlenbyval(it.restype, &dr->typlen, &dr->typbyval);
			dr->pg = u->pg[k];
			dr->slot = u->ncols + u->nel + k;
			dm->any_drv = true;
		}
	}
	(void) init_dim_mapping(u, dm);
	dm->need_elem0_sv = elem0_needed_outside_dict(u, dm);
	dm->slot_vec = MemoryContextAllocZero(cx, Max(u->pipe->nslots, 1) * sizeof(SiftVec *));
	dm->keyvec = MemoryContextAllocZero(cx, Max(u->spec->nkeys, 1) * sizeof(SiftVec *));
	dm->argvec = MemoryContextAllocZero(cx, Max(sift_agg_spec_nvec(u->spec), 1) * sizeof(SiftVec *));
	u->dict_map = dm;
}

void
sift_f2_unnest_dict_close(UnRun *u)
{
	UnDictMap  *dm = u->dict_map;

	if (dm == NULL)
		return;
	if (dm->dim_kexpr != NULL)
	{
		FreeExprContext(dm->dim_kexpr->econtext, true);
		ExecDropSingleTupleTableSlot(dm->dim_kexpr->slot);
	}
	for (int j = 0; j < dm->njoined; j++)
	{
		FreeExprContext(dm->joined[j].pg->econtext, true);
		ExecDropSingleTupleTableSlot(dm->joined[j].pg->slot);
	}
	MemoryContextDelete(dm->cx);
	u->dict_map = NULL;
}

void
udm_prepare_granule(UnRun *u, UnDictMap *dm, const SiftGranuleDict *dict)
{
	const uint32 cap = dict->n + 1;
	const uint32 words = (cap + 63) / 64 + 1;
	MemoryContext old = MemoryContextSwitchTo(dm->gcx);

	MemoryContextReset(dm->gcx);
	dm->dict_gen = dict->gcx_gen;
	dm->keep_gen = 0;
	dm->dict_keep = NULL;
	dm->dict_sv = MemoryContextAllocAligned(dm->gcx, Max(dict->n, 1) * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	for (uint32 c = 0; c < dict->n; c++)
		dm->dict_sv[c] = sift_vstr_make(dict->bytes + dict->off[c], dict->off[c + 1] - dict->off[c]);
	dm->seen = MemoryContextAllocZero(dm->gcx, cap);
	for (int k = 0; k < u->spec->nderive; k++)
		if (dm->drv[k].active)
		{
			dm->drv[k].data = MemoryContextAllocAligned(dm->gcx, (Size) cap * dm->drv[k].width + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
			dm->drv[k].valid = MemoryContextAllocZero(dm->gcx, words * sizeof(uint64));
		}
	if (dm->dim_active)
	{
		if (dm->dim_kexpr != NULL)
		{
			dm->kexpr_data = MemoryContextAllocAligned(dm->gcx, (Size) cap * dm->dim_kwidth + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
			dm->kexpr_valid = MemoryContextAllocZero(dm->gcx, words * sizeof(uint64));
		}
		if (dm->dim_1key)
		{
			dm->dim_row = MemoryContextAllocZero(dm->gcx, cap * sizeof(uint32));
			dm->dim_multi = MemoryContextAllocZero(dm->gcx, cap);
		}
		else
		{
			dm->pair_ht = MemoryContextAllocZero(dm->gcx, UDM_PAIR_HT_CAP * sizeof(UnDictPairSlot));
			dm->pair_used = 0;
		}
	}
	MemoryContextSwitchTo(old);
}

void
udm_use_dict(UnRun *u, UnDictMap *dm, const SiftGranuleDict *dict)
{
	if (!sift_dict_cache_valid(dict, dm->dict_gen))
		udm_prepare_granule(u, dm, dict);
}

void
sift_f2_unnest_dict_reset(UnRun *u)
{
	UnDictMap  *dm = u->dict_map;

	if (dm == NULL)
		return;
	MemoryContextReset(dm->gcx);
	dm->dict_gen = dm->keep_gen = 0;
	dm->batch_active = false;
	dm->dict = NULL;
	dm->codes = NULL;
	dm->valid0 = NULL;
	dm->dict_sv = NULL;
	dm->seen = NULL;
	dm->dict_keep = NULL;
}

void
udm_eval_expr_on_todo(MemoryContext dst_cx, SiftAggPgExpr *pg, SiftVecType vtype, int16 typlen, bool typbyval,
					  const SiftStrView *dict_sv, uint32 dict_n, const uint32 *todo, uint32 ntodo,
					  void *dst_data, uint64 *dst_valid, SiftVxOut *out)
{
	SiftStrView in_sv[SIFT_VEC_LEN] pg_attribute_aligned(SIFT_VEC_ALIGN);
	uint64		in_valid[SIFT_VEC_WORDS];
	SiftVec		in_v = {.type = SVEC_STRVIEW,.data = in_sv,.valid = in_valid,.all_valid = false,.dense = true};
	const SiftVec *in_p = &in_v;
	SiftBatchSel bs;

	for (uint32 off = 0; off < ntodo; off += SIFT_VEC_LEN)
	{
		const uint32 cnt = Min(SIFT_VEC_LEN, ntodo - off);

		memset(in_valid, 0, sizeof(in_valid));
		memset(bs.mask, 0, sizeof(bs.mask));
		for (uint32 i = 0; i < cnt; i++)
		{
			const uint32 code = todo[off + i];

			bs.mask[i >> 6] |= UINT64CONST(1) << (i & 63);
			if (code < dict_n)
			{
				in_sv[i] = dict_sv[code];
				in_valid[i >> 6] |= UINT64CONST(1) << (i & 63);
			}
		}
		in_v.len = (uint16) cnt;
		bs.n_raw = bs.n_active = (uint16) cnt;
		bs.all_active = true;
		bs.has_sel = false;
		sift_agg_pgexpr_derive(pg, &in_p, &bs, out);
		for (uint32 i = 0; i < cnt; i++)
		{
			const uint32 code = todo[off + i];

			if (udm_bit_at(out->vec.valid, i) || out->vec.all_valid)
			{
				udm_copy_vec_cell(dst_cx, vtype, typlen, typbyval, dst_data, code, out->vec.data, i);
				dst_valid[code >> 6] |= UINT64CONST(1) << (code & 63);
			}
		}
	}
}

void
udm_probe_1key_todo(UnRun *u, UnDictMap *dm, const uint32 *todo, uint32 ntodo)
{
	const SiftStarDim *dim = u->pipe->dim[0];
	SiftStrView key_sv[SIFT_VEC_LEN] pg_attribute_aligned(SIFT_VEC_ALIGN);
	char		key_buf[SIFT_VEC_LEN * 32 + SIFT_VEC_PAD] pg_attribute_aligned(SIFT_VEC_ALIGN);
	uint64		key_valid[SIFT_VEC_WORDS];
	uint64		active[SIFT_VEC_WORDS];
	uint32		match[SIFT_VEC_LEN];

	for (uint32 off = 0; off < ntodo; off += SIFT_VEC_LEN)
	{
		const uint32 cnt = Min(SIFT_VEC_LEN, ntodo - off);
		SiftVec		kvec;
		SiftStarProbe pr = {.n = (uint16) cnt,.active = active};

		memset(key_valid, 0, sizeof(key_valid));
		memset(active, 0, sizeof(active));
		if (dm->dim_kexpr == NULL)
		{
			for (uint32 i = 0; i < cnt; i++)
			{
				const uint32 code = todo[off + i];

				active[i >> 6] |= UINT64CONST(1) << (i & 63);
				if (code < dm->dict->n)
				{
					key_sv[i] = dm->dict_sv[code];
					key_valid[i >> 6] |= UINT64CONST(1) << (i & 63);
				}
			}
			kvec = (SiftVec) {.type = SVEC_STRVIEW,.data = key_sv,.valid = key_valid,.len = (uint16) cnt,.all_valid = false,.dense = true};
		}
		else
		{
			const size_t w = dm->dim_kwidth;
			void	   *dst = dm->dim_ktype == SVEC_STRVIEW ? (void *) key_sv : (void *) key_buf;

			for (uint32 i = 0; i < cnt; i++)
			{
				const uint32 code = todo[off + i];

				active[i >> 6] |= UINT64CONST(1) << (i & 63);
				if ((dm->kexpr_valid[code >> 6] >> (code & 63)) & 1)
				{
					memcpy((char *) dst + (size_t) i * w, (const char *) dm->kexpr_data + (size_t) code * w, w);
					key_valid[i >> 6] |= UINT64CONST(1) << (i & 63);
				}
			}
			kvec = (SiftVec) {.type = dm->dim_ktype,.data = dst,.valid = key_valid,.len = (uint16) cnt,.all_valid = false,.dense = true,
				.typid = dm->dim_ktype == SVEC_DATUM ? dm->dim_kexpr->restype : InvalidOid,
				.typlen = dm->dim_ktyplen,.typbyval = dm->dim_ktypbyval};
		}
		pr.key[0] = &kvec;
		sift_star_probe(dim, &pr, match);
		for (uint32 i = 0; i < cnt; i++)
		{
			const uint32 code = todo[off + i];
			const uint32 row = match[i];

			dm->dim_row[code] = row;
			dm->dim_multi[code] = (!dim->unique_keys && row != 0 && dim->next[row - 1] != 0) ? 1 : 0;
		}
	}
}

static void
resolve_slot_todo(UnRun *u, UnDictMap *dm, uint32 ntodo)
{
	for (int k = 0; k < u->spec->nderive; k++)
		if (dm->drv[k].active)
			udm_eval_expr_on_todo(dm->gcx, dm->drv[k].pg, dm->drv[k].vtype, dm->drv[k].typlen, dm->drv[k].typbyval,
								  dm->dict_sv, dm->dict->n, dm->todo, ntodo, dm->drv[k].data, dm->drv[k].valid, &u->pgout[k]);
	if (dm->dim_active)
	{
		if (dm->dim_kexpr != NULL)
			udm_eval_expr_on_todo(dm->gcx, dm->dim_kexpr, dm->dim_ktype, dm->dim_ktyplen, dm->dim_ktypbyval,
								  dm->dict_sv, dm->dict->n, dm->todo, ntodo, dm->kexpr_data, dm->kexpr_valid, &dm->dim_kout);
		if (dm->dim_1key)
			udm_probe_1key_todo(u, dm, dm->todo, ntodo);
	}
}

static void *
udm_alloc_vec_buf(MemoryContext cx, void *old, size_t old_bytes, size_t new_bytes)
{
	void	   *p = MemoryContextAllocAligned(cx, new_bytes + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);

	if (old != NULL)
	{
		if (old_bytes > 0)
			memcpy(p, old, old_bytes);
		pfree(old);
	}
	return p;
}

bool
sift_f2_unnest_dict_fill_slot(UnRun *u, const SiftF2ExtBatch *b, UnParSlot *sl, uint32 first, uint32 nelems)
{
	UnDictMap  *dm = u->dict_map;
	const SiftF2ElemStream *es = b->elem;
	const SiftGranuleDict *dict;
	const uint32 *codes;
	const uint64 *valid0;
	uint32		ntodo = 0;
	uint32		cap;

	sl->serial_only = false;
	sl->has_dict = false;
	sl->has_dict_dim = false;
	sl->has_kexpr = false;
	sl->ndrv = u->spec->nderive;
	if (dm == NULL || es == NULL || es->child_type[0] != SVEC_DICT32 || es->child_dict[0] == NULL)
	{
		if (u->spec->nderive > 0 || (u->x->ndims > 0 && dm != NULL && dm->dim_kexpr != NULL))
			sl->serial_only = true;
		return false;
	}
	dict = es->child_dict[0];
	codes = (const uint32 *) es->child_data[0];
	valid0 = es->child_valid[0];
	udm_use_dict(u, dm, dict);
	dm->dict = dict;
	dm->codes = codes;
	dm->valid0 = valid0;
	sl->has_dict = true;
	sl->dict_n = dict->n;
	cap = dict->n + 1;
	if (sl->dict_codes == NULL)
		sl->dict_codes = MemoryContextAlloc(dm->cx, SIFT_UN_CHUNK_ELEMS * sizeof(uint32));
	for (uint32 e = 0; e < nelems; e++)
		sl->dict_codes[e] = udm_bit_at(valid0, first + e) ? codes[first + e] : dict->n;
	if (cap > sl->dict_cap)
	{
		const uint32 new_cap = Max(cap, sl->dict_cap * 2);
		const uint32 nwords = (new_cap + 63) / 64 + 1;
		const uint32 old_nwords = (sl->dict_cap + 63) / 64 + 1;
		MemoryContext old = MemoryContextSwitchTo(dm->cx);

		sl->dim_row = sl->dim_row == NULL ? palloc0(new_cap * sizeof(uint32)) : repalloc0(sl->dim_row, sl->dict_cap * sizeof(uint32), new_cap * sizeof(uint32));
		sl->dim_multi = sl->dim_multi == NULL ? palloc0(new_cap) : repalloc0(sl->dim_multi, sl->dict_cap, new_cap);
		if (dm->dim_kexpr != NULL)
		{
			const size_t kw = dm->dim_kwidth;

			sl->kexpr_data = udm_alloc_vec_buf(dm->cx, sl->kexpr_data, (Size) sl->dict_cap * kw, (Size) new_cap * kw);
			sl->kexpr_valid = sl->kexpr_valid == NULL ? palloc0(nwords * sizeof(uint64)) : repalloc0(sl->kexpr_valid, old_nwords * sizeof(uint64), nwords * sizeof(uint64));
		}
		for (int k = 0; k < u->spec->nderive; k++)
			if (dm->drv[k].active)
			{
				const size_t w = dm->drv[k].width;

				sl->drv_data[k] = udm_alloc_vec_buf(dm->cx, sl->drv_data[k], (Size) sl->dict_cap * w, (Size) new_cap * w);
				sl->drv_valid[k] = sl->drv_valid[k] == NULL ? palloc0(nwords * sizeof(uint64)) : repalloc0(sl->drv_valid[k], old_nwords * sizeof(uint64), nwords * sizeof(uint64));
			}
		sl->dict_cap = new_cap;
		MemoryContextSwitchTo(old);
	}
	for (uint32 i = 0; i <= nelems; i++)
	{
		const uint32 code = i < nelems ? sl->dict_codes[i] : dict->n;

		if (!dm->seen[code])
		{
			dm->seen[code] = 1;
			dm->todo[ntodo++] = code;
			if (ntodo == SIFT_VEC_LEN)
			{
				resolve_slot_todo(u, dm, ntodo);
				ntodo = 0;
			}
		}
	}
	if (ntodo > 0)
		resolve_slot_todo(u, dm, ntodo);
	for (int k = 0; k < u->spec->nderive; k++)
		if (dm->drv[k].active)
		{
			const UnDictDrv *dr = &dm->drv[k];
			const uint32 words = (cap + 63) / 64 + 1;

			sl->drv_width[k] = dr->width;
			sl->drv_type[k] = dr->vtype;
			memcpy(sl->drv_valid[k], dr->valid, words * sizeof(uint64));
			for (uint32 c = 0; c < cap; c++)
				if ((dr->valid[c >> 6] >> (c & 63)) & 1)
					udm_copy_vec_cell(sl->base.strings, dr->vtype, dr->typlen, dr->typbyval, sl->drv_data[k], c, dr->data, c);
		}
	if (dm->dim_active && dm->dim_kexpr != NULL)
	{
		const uint32 words = (cap + 63) / 64 + 1;

		sl->has_kexpr = true;
		sl->kexpr_width = dm->dim_kwidth;
		sl->kexpr_type = dm->dim_ktype;
		sl->kexpr_restype = dm->dim_kexpr->restype;
		sl->kexpr_typlen = dm->dim_ktyplen;
		sl->kexpr_typbyval = dm->dim_ktypbyval;
		memcpy(sl->kexpr_valid, dm->kexpr_valid, words * sizeof(uint64));
		for (uint32 c = 0; c < cap; c++)
			if ((dm->kexpr_valid[c >> 6] >> (c & 63)) & 1)
				udm_copy_vec_cell(sl->base.strings, dm->dim_ktype, dm->dim_ktyplen, dm->dim_ktypbyval, sl->kexpr_data, c, dm->kexpr_data, c);
	}
	if (dm->dim_active && dm->dim_1key)
	{
		sl->has_dict_dim = true;
		memcpy(sl->dim_row, dm->dim_row, cap * sizeof(uint32));
		memcpy(sl->dim_multi, dm->dim_multi, cap);
	}
	return true;
}

bool
sift_f2_unnest_dict_drv_active(const UnRun *u, int k)
{
	return u->dict_map != NULL && k >= 0 && k < u->spec->nderive && u->dict_map->drv[k].active;
}

bool
sift_f2_unnest_dict_dim_active(const UnRun *u)
{
	return u->dict_map != NULL && u->dict_map->dim_active;
}

bool
sift_f2_unnest_dict_dim_1key(const UnRun *u)
{
	return u->dict_map != NULL && u->dict_map->dim_active && u->dict_map->dim_1key;
}

bool
sift_f2_unnest_dict_dim_2key(const UnRun *u, int *attr_slot, int *attr_key_idx, int *elem_key_idx)
{
	const UnDictMap *dm = u->dict_map;

	if (dm == NULL || !dm->dim_active || dm->dim_1key)
		return false;
	*attr_slot = dm->attr_slot;
	*attr_key_idx = dm->attr_key_idx;
	*elem_key_idx = dm->elem_key_idx;
	return true;
}
