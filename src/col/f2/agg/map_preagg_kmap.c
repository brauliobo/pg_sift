/*
 * col/f2/agg/map_preagg_kmap.c - lookup-dim uniqueness, kdim probing, and per-granule kmap injectivity for map_preagg (col/f2/agg/map_preagg_int.h).
 */
/* check-memory: allow-allocs every array here follows the keys of one statement, one granule, or one small lookup dimension */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "port/pg_bitutils.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/distinct/pg.h"
#include "agg/star/int.h"
#include "agg/unnest/cells_int.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/map_preagg_int.h"
#include "core/hash.h"

bool
sift_agg_on_const_true(List *on)
{
	foreach_ptr(Node, e, on)
	{
		const Const *c = (const Const *) e;

		if (!IsA(e, Const) || c->constisnull || c->consttype != BOOLOID || !DatumGetBool(c->constvalue))
			return false;
	}
	return true;
}

static bool
kdim_attr_type_ok(Oid typid)
{
	typid = getBaseType(typid);
	return typid == INT2OID || typid == INT4OID || typid == INT8OID || typid == TEXTOID || typid == VARCHAROID;
}

static bool
kdim_key_ok(const UnRun *u, const SiftAggXDim *xd, const SiftStarDim *dim, int d, int k, bool *is_elem_out)
{
	if (xd->kx[k] != 0)
		return false;
	if (xd->fsrc[k] == SAGG_SRC_ELEM)
	{
		*is_elem_out = true;
		return xd->fslot[k] == 0 && getBaseType(xd->ftype[k]) == TEXTOID &&
			(getBaseType(xd->ktype[k]) == TEXTOID || getBaseType(xd->ktype[k]) == VARCHAROID) &&
			dim->shape.kcls[k] == SSC_STR;
	}
	if (xd->fsrc[k] == SAGG_SRC_ATTR && xd->fatt[k] > 0 &&
		kdim_attr_type_ok(xd->ftype[k]) && kdim_attr_type_ok(xd->ktype[k]))
	{
		const int	slot = u->pipe->fslot[d][k];
		const bool	is_str = sift_agg_class(xd->ftype[k]) == SAGG_C_TEXT;

		*is_elem_out = false;
		return slot >= 0 && slot < u->ncols && u->cols[slot].mask == 0 && !u->cols[slot].member &&
			!u->cols[slot].json && !u->cols[slot].month &&
			dim->shape.kcls[k] == (is_str ? SSC_STR : SSC_INT);
	}
	return false;
}

bool
sift_agg_map_dim_kdim_ok(const UnRun *u, int d, int *kdim_out)
{
	const SiftStarDim *dim = u->pipe->dim[d];
	const SiftAggXDim *xd = &u->x->dim[d];
	bool		e0 = false,
				e1 = false;

	if (*kdim_out >= 0 || dim->dense || dim->shape.mode != SAGG_J_LEFT_EQUI ||
		xd->nkeys != dim->shape.nkeys || (xd->nkeys != 1 && xd->nkeys != 2))
		return false;
	if (!kdim_key_ok(u, xd, dim, d, 0, &e0))
		return false;
	if (xd->nkeys == 1)
	{
		if (!e0)
			return false;
	}
	else if (!kdim_key_ok(u, xd, dim, d, 1, &e1) || e0 == e1)
		return false;
	*kdim_out = d;
	return true;
}

void
sift_agg_map_dim_close(SiftAggMapPreagg *m)
{
	MapDimCtx  *dc = &m->dim_ctx;

	for (int j = 0; j < dc->njexpr; j++)
	{
		SiftAggPgExpr *pg = dc->jexpr[j].pg;

		if (!dc->jexpr[j].owned || pg == NULL)
			continue;
		if (pg->econtext != NULL)
			FreeExprContext(pg->econtext, true);
		if (pg->slot != NULL)
			ExecDropSingleTupleTableSlot(pg->slot);
		if (pg->result_cx != NULL)
			MemoryContextDelete(pg->result_cx);
		if (pg->val_cache != NULL && pg->val_cache->cache_cx != NULL)
			MemoryContextDelete(pg->val_cache->cache_cx);
		dc->jexpr[j].pg = NULL;
	}
}

static bool
pay_row_eq(const SiftStarDim *d, const int *pay, int np, uint32 ra, uint32 rb)
{
	for (int k = 0; k < np; k++)
	{
		const int	p = pay[k];
		const bool	na = sift_star_pay_null(d, p, ra),
					nb = sift_star_pay_null(d, p, rb);

		if (na || nb)
		{
			if (na != nb)
				return false;
			continue;
		}
		if (d->shape.pcls[p] == SSC_STR)
		{
			const uint32 la = sift_star_pay_len(d, p, ra),
						lb = sift_star_pay_len(d, p, rb);

			if (la != lb || memcmp(d->arena + sift_star_pay_bits(d, p, ra),
								   d->arena + sift_star_pay_bits(d, p, rb), la) != 0)
				return false;
		}
		else if (d->shape.pcls[p] == SSC_F64)
		{
			double		fa,
						fb;
			const uint64 ba = sift_star_pay_bits(d, p, ra),
						bb = sift_star_pay_bits(d, p, rb);

			memcpy(&fa, &ba, sizeof(fa));
			memcpy(&fb, &bb, sizeof(fb));
			if (sift_distinct_f64_bits(fa) != sift_distinct_f64_bits(fb))
				return false;
		}
		else if (sift_star_pay_bits(d, p, ra) != sift_star_pay_bits(d, p, rb))
			return false;
	}
	return true;
}

static uint64
pay_row_hash(const SiftStarDim *d, const int *pay, int np, uint32 r)
{
	uint64		h = 0;

	for (int k = 0; k < np; k++)
	{
		const int	p = pay[k];
		uint64		kh;

		if (sift_star_pay_null(d, p, r))
			kh = UINT64CONST(0x9e3779b97f4a7c15);
		else if (d->shape.pcls[p] == SSC_STR)
			kh = sift_fmix64(sift_aggk_hash_bytes(d->arena + sift_star_pay_bits(d, p, r), sift_star_pay_len(d, p, r)));
		else if (d->shape.pcls[p] == SSC_F64)
		{
			double		f;
			const uint64 bits = sift_star_pay_bits(d, p, r);

			memcpy(&f, &bits, sizeof(f));
			kh = sift_fmix64(sift_distinct_f64_bits(f));
		}
		else
			kh = sift_fmix64(sift_star_pay_bits(d, p, r));
		h = sift_fmix64(h * 31 + kh);
	}
	return h;
}

static bool
chain_distinct_ok(const SiftStarDim *d, const int *pay, int np, uint32 head, uint32 len)
{
	if (len <= 8)
	{
		for (uint32 ra = head; ra != 0; ra = d->next[ra - 1])
			for (uint32 rb = d->next[ra - 1]; rb != 0; rb = d->next[rb - 1])
				if (pay_row_eq(d, pay, np, ra - 1, rb - 1))
					return false;
		return true;
	}
	{
		const uint32 cap = pg_nextpower2_32(len * 2);
		uint32	   *ht = palloc0(cap * sizeof(uint32));
		uint64	   *hv = palloc(cap * sizeof(uint64));
		bool		ok = true;

		for (uint32 r = head; r != 0 && ok; r = d->next[r - 1])
		{
			const uint64 h = pay_row_hash(d, pay, np, r - 1);
			uint32		at = (uint32) h & (cap - 1);

			for (; ht[at] != 0; at = (at + 1) & (cap - 1))
				if (hv[at] == h && pay_row_eq(d, pay, np, ht[at] - 1, r - 1))
				{
					ok = false;
					break;
				}
			ht[at] = r;
			hv[at] = h;
		}
		pfree(ht);
		pfree(hv);
		return ok;
	}
}

/* Mandatory O(dim->nrows) soundness check for !unique_keys lookup dim with SAGG_COUNT_ROWS */
bool
sift_agg_map_ldim_distinct_ok(const SiftAggMapPreagg *m)
{
	const SiftAggSpec *spec = m->spec;
	const MapDimCtx *dc = &m->dim_ctx;
	const SiftStarDim *dim = m->u->pipe->dim[dc->ldim];
	int			pay[SIFT_STAR_MAX_PAY];
	int			np = 0;
	uint32		common_mask = ~UINT32_C(0);

	if (!m->has_count_rows || sift_agg_ldim_keys_unique(dim))
		return true;
	if (dc->njexpr > 0)
		return false;
	for (int s = 0; s < spec->nsets; s++)
		common_mask &= spec->set_mask[s];
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];
		bool		seen = false;

		if (spec->nsets > 0 && !((common_mask >> i) & 1))
			continue;
		if (k->derive != 0 || k->src != SAGG_SRC_DIM || k->dim != dc->ldim)
			continue;
		if (sift_agg_key_generic(spec, k))
			return false;
		for (int j = 0; j < np; j++)
			seen |= pay[j] == k->slot;
		if (!seen)
		{
			if (np >= SIFT_STAR_MAX_PAY)
				return false;
			pay[np++] = k->slot;
		}
	}
	if (np == 0)
		return false;
	for (uint32 slot = 0; slot < dim->ht_cap; slot++)
	{
		const uint32 head = dim->head[slot];
		uint32		len = 0;

		if (head == 0 || dim->next[head - 1] == 0)
			continue;
		for (uint32 r = head; r != 0; r = dim->next[r - 1])
			len++;
		if (!chain_distinct_ok(dim, pay, np, head, len))
			return false;
	}
	return true;
}

static bool
kdim_rows_key_eq(const SiftStarDim *d, uint32 a, uint32 b)
{
	for (int k = 0; k < d->shape.nkeys; k++)
	{
		const bool	na = d->null[k][a],
					nb = d->null[k][b];

		if (na || nb)
		{
			if (na != nb)
				return false;
			continue;
		}
		if (d->shape.kcls[k] == SSC_STR)
		{
			if (d->len[k][a] != d->len[k][b] ||
				memcmp(d->arena + d->col[k][a], d->arena + d->col[k][b], d->len[k][a]) != 0)
				return false;
		}
		else if (d->col[k][a] != d->col[k][b])
			return false;
	}
	return true;
}

bool
sift_agg_kmap_dim_keys_unique(const SiftStarDim *dim)
{
	if (dim->unique_keys)
		return true;
	for (uint32 slot = 0; slot < dim->ht_cap; slot++)
	{
		const uint32 head = dim->head[slot];

		if (head == 0 || dim->next[head - 1] == 0)
			continue;
		for (uint32 ra = head; ra != 0; ra = dim->next[ra - 1])
		{
			const uint32 a = ra - 1;

			if (sift_star_row_null_key(dim, a))
				continue;
			for (uint32 rb = dim->next[a]; rb != 0; rb = dim->next[rb - 1])
				if (!sift_star_row_null_key(dim, rb - 1) && kdim_rows_key_eq(dim, a, rb - 1))
					return false;
		}
	}
	return true;
}

uint32
sift_agg_map_dim_kdim_first(const SiftAggMapPreagg *m, const SiftPreaggGroupHdr *grp)
{
	const MapDimCtx *dc = &m->dim_ctx;
	const MapBind *pb = &m->pb;
	const SiftStarDim *dim = m->u->pipe->dim[dc->kdim];
	const int	kd = pb->key_dim;
	const SiftGranuleDict *dict;
	uint32		code,
				elen,
				alen = 0,
				slot;
	const char *ep,
			   *ap = NULL;
	bool		attr_str = false;
	int64		attr_i = 0;
	uint64		h = 0;

	if (dim->nrows == 0 || kd < 0 || ((grp->dim_null_mask >> kd) & 1))
		return 0;
	dict = &pb->dict[kd].d;
	code = sift_granule_dict_code(grp->keys[kd], dict);
	ep = dict->bytes + dict->off[code];
	elen = dict->off[code + 1] - dict->off[code];
	if (dc->kdim_attr_key >= 0)
	{
		const MapReqBind *rb = &pb->db.req[dc->kdim_req];

		attr_str = dc->req[dc->kdim_req].is_str;
		if (rb->dim < 0)
		{
			if (m->req_const_null[dc->kdim_req])
				return 0;
			attr_i = m->req_const_val[dc->kdim_req];
		}
		else
		{
			if ((grp->dim_null_mask >> rb->dim) & 1)
				return 0;
			if (attr_str)
			{
				const SiftGranuleDict *adict = &pb->dict[rb->dim].d;
				const uint32 acode = sift_granule_dict_code(grp->keys[rb->dim], adict);

				ap = adict->bytes + adict->off[acode];
				alen = adict->off[acode + 1] - adict->off[acode];
			}
			else
				attr_i = grp->keys[rb->dim];
		}
	}
	for (int c = 0; c < dim->shape.nkeys; c++)
	{
		const uint64 kh = c == dc->kdim_elem_key ? sift_star_hash_bytes64(ep, elen) :
			attr_str ? sift_star_hash_bytes64(ap, alen) : sift_star_mix64((uint64) attr_i);

		h = sift_star_mix64(h * 31 + kh);
	}
	slot = (uint32) h & (dim->ht_cap - 1);
	for (; dim->head[slot] != 0; slot = (slot + 1) & (dim->ht_cap - 1))
	{
		const uint32 r0 = dim->head[slot] - 1;
		bool		match = true;

		for (int c = 0; c < dim->shape.nkeys && match; c++)
		{
			if (dim->null[c][r0])
				match = false;
			else if (c == dc->kdim_elem_key)
				match = dim->len[c][r0] == elen && (elen == 0 || memcmp(dim->arena + dim->col[c][r0], ep, elen) == 0);
			else if (attr_str)
				match = dim->len[c][r0] == alen && (alen == 0 || memcmp(dim->arena + dim->col[c][r0], ap, alen) == 0);
			else
				match = dim->col[c][r0] == (uint64) attr_i;
		}
		if (match)
			return dim->head[slot];
	}
	return 0;
}

uint32
sift_agg_map_dim_kdim_next(const SiftAggMapPreagg *m, uint32 dr)
{
	const SiftStarDim *dim = m->u->pipe->dim[m->dim_ctx.kdim];

	return dr == 0 ? 0 : dim->next[dr - 1];
}

void
sift_agg_map_dim_kdim_cell(SiftAggMapPreagg *m, uint32 n)
{
	const MapDimCtx *dc = &m->dim_ctx;
	const SiftStarDim *dim = m->u->pipe->dim[dc->kdim];
	const uint32 dr = dc->kdim_row;

	if (dr == 0)
		return;
	for (uint32 mask = dc->kdim_pay_used; mask != 0; mask &= mask - 1)
	{
		const int	p = pg_rightmost_one_pos32(mask);
		const SiftVecType vt = dc->kvec[p].type;
		uint64		nn[SIFT_VEC_WORDS] = {0};

		if (vt == SVEC_STRVIEW)
		{
			SiftStrView sv = {0};

			sift_star_gather_str(dim, p, &dr, 1, &sv, nn);
			((SiftStrView *) dc->kvec[p].data)[n] = sv;
		}
		else if (vt == SVEC_DATUM && dim->shape.pcls[p] == SSC_STR)
		{
			uint64		val = 0;

			sift_star_gather_datum(dim, p, &dr, 1, &val, nn);
			((uint64 *) dc->kvec[p].data)[n] = val;
		}
		else
		{
			uint64		val = 0;

			sift_star_gather_bits(dim, p, &dr, 1, &val, nn);
			((uint64 *) dc->kvec[p].data)[n] = val;
		}
		if (nn[0] & 1)
			dc->kvalid[p][n >> 6] |= UINT64CONST(1) << (n & 63);
	}
}

static bool
kmap_col_depends(const SiftAggMapPreagg *m, const SiftAggCol *c)
{
	const SiftAggSpec *spec = m->spec;
	const MapDimCtx *dc = &m->dim_ctx;

	if (c->derive > 0)
	{
		const SiftAggDerive *d = &spec->derive[c->derive - 1];

		if (d->kind != SVD_PG_EXPR)
		{
			for (int i = 0; i < d->ncond; i++)
				if (kmap_col_depends(m, &d->cond[i]))
					return true;
			return kmap_col_depends(m, &d->src);
		}
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, d, &it);
			for (int i = 0; i < it.nin; i++)
				if (kmap_col_depends(m, &it.col[i]))
					return true;
			return false;
		}
	}
	if (c->src == SAGG_SRC_ELEM && c->slot == 0)
		return true;
	if (dc->kdim >= 0 && c->src == SAGG_SRC_DIM && c->dim == dc->kdim)
		return true;
	if (c->src == SAGG_SRC_DIM && c->dim == SIFT_AGG_JOINED_DIM)
	{
		for (int j = 0; j < dc->njexpr; j++)
			if (dc->jexpr[j].is_jexpr && dc->jexpr[j].idx == c->slot)
			{
				for (int i = 0; i < dc->jexpr[j].nin; i++)
					if (dc->jexpr[j].src_kind[i] == MJ_SRC_KDIM || dc->jexpr[j].src_kind[i] == MJ_SRC_ELEM0)
						return true;
				return false;
			}
	}
	return false;
}

static bool
collect_kmap_keys(const SiftAggMapPreagg *m, int *kidx, int *nk)
{
	const SiftAggSpec *spec = m->spec;
	uint32		common_mask = ~UINT32_C(0);

	*nk = 0;
	for (int s = 0; s < spec->nsets; s++)
		common_mask &= spec->set_mask[s];
	for (int i = 0; i < spec->nkeys; i++)
	{
		if (spec->nsets > 0 && !((common_mask >> i) & 1))
			continue;
		if (kmap_col_depends(m, &spec->key[i]))
		{
			if (sift_agg_key_generic(spec, &spec->key[i]))
				return false;
			kidx[(*nk)++] = i;
		}
	}
	return true;
}

bool
sift_agg_map_dim_kmap_keys_ok(const SiftAggMapPreagg *m)
{
	int			kidx[SIFT_AGG_MAX_KEYS];
	int			nk = 0;

	return collect_kmap_keys(m, kidx, &nk);
}

typedef struct KmapRowCtx
{
	uint8		null_mask;
	int64		keys[SIFT_PREAGG_MAX_DIMS];
} KmapRowCtx;

typedef struct KmapInjCell
{
	bool		isnull;
	uint64		val;
	SiftStrView sv;
} KmapInjCell;

static bool
row_ctx_eq(const KmapRowCtx *a, const KmapRowCtx *b, int ndims, int key_dim)
{
	if (a->null_mask != b->null_mask)
		return false;
	for (int d = 0; d < ndims; d++)
		if (d != key_dim && a->keys[d] != b->keys[d])
			return false;
	return true;
}

static bool
kmap_inj_cell_eq(const SiftVec *v, const KmapInjCell *a, const KmapInjCell *b)
{
	if (a->isnull != b->isnull)
		return false;
	if (a->isnull)
		return true;
	if (v->type == SVEC_STRVIEW)
		return a->sv.len == b->sv.len && (a->sv.len == 0 || memcmp(sift_vstr_bytes(&a->sv), sift_vstr_bytes(&b->sv), a->sv.len) == 0);
	return a->val == b->val;
}

static bool
inj_check_cell(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
			   int key_dim, const int *kidx, int nk, uint16 r,
			   int *ht, uint32 ht_cap, KmapRowCtx *row_ctxs, KmapInjCell *cells,
			   uint64 *hashes, int64 *key_codes, uint32 *ncells)
{
	KmapRowCtx	cur_ctx = {.null_mask = grp->dim_null_mask & ~(UINT8_C(1) << key_dim)};
	KmapInjCell *cur = nk > 0 ? &cells[(Size) (*ncells) * nk] : NULL;
	uint64		h = sift_fmix64((uint64) cur_ctx.null_mask + 1);
	uint32		at;

	for (int d = 0; d < cd->ndims; d++)
	{
		if (d == key_dim)
			continue;
		if ((cur_ctx.null_mask >> d) & 1)
			h = sift_fmix64(h * 31 + UINT64CONST(0x9e3779b97f4a7c15));
		else
		{
			cur_ctx.keys[d] = grp->keys[d];
			h = sift_fmix64(h * 31 + sift_fmix64((uint64) cur_ctx.keys[d]));
		}
	}
	for (int i = 0; i < nk; i++)
	{
		const SiftVec *v = m->keyvec[kidx[i]];
		const bool	ok = v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1);
		uint64		kh;

		cur[i].isnull = !ok;
		if (!ok)
			kh = UINT64CONST(0x9e3779b97f4a7c15);
		else if (v->type == SVEC_STRVIEW)
		{
			SiftStrView s = ((const SiftStrView *) v->data)[r];

			if (s.len > 12)
			{
				char	   *copy = palloc(s.len);

				memcpy(copy, sift_vstr_bytes(&s), s.len);
				s = sift_vstr_make(copy, s.len);
			}
			cur[i].sv = s;
			kh = sift_fmix64(sift_aggk_hash_bytes(sift_vstr_bytes(&s), s.len));
		}
		else
		{
			const uint64 val = v->type == SVEC_I32 ? (uint64) (int64) ((const int32 *) v->data)[r] :
				v->type == SVEC_BOOL ? (uint64) (((const uint8 *) v->data)[r] != 0) :
				((const uint64 *) v->data)[r];

			cur[i].val = val;
			kh = sift_fmix64(val);
		}
		h = sift_fmix64(h * 31 + kh);
	}
	for (at = (uint32) h & (ht_cap - 1); ht[at] >= 0; at = (at + 1) & (ht_cap - 1))
	{
		const uint32 idx = (uint32) ht[at];

		if (hashes[idx] == h && row_ctx_eq(&row_ctxs[idx], &cur_ctx, cd->ndims, key_dim))
		{
			bool		eq = true;

			for (int i = 0; i < nk && eq; i++)
				eq = kmap_inj_cell_eq(m->keyvec[kidx[i]], &cells[(Size) idx * nk + i], &cur[i]);
			if (eq)
				return key_codes[idx] == grp->keys[key_dim];
		}
	}
	hashes[*ncells] = h;
	row_ctxs[*ncells] = cur_ctx;
	key_codes[*ncells] = grp->keys[key_dim];
	ht[at] = (int) (*ncells)++;
	return true;
}

uint32
sift_agg_map_kmap_fold_dist(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
							const SiftPreaggGroupHdr *grp, int j, uint8 mode, int d, bool is_str,
							int64 zval, int nb, uint32 cap, uint32 cmatch, uint32 n, MapFoldDistFn fn)
{
	uint32		kr;

	if (m->dim_ctx.kdim < 0)
		return fn(m, cd, gran, grp, j, mode, d, is_str, zval, nb, cap, cmatch, n);
	kr = sift_agg_map_dim_kdim_first(m, grp);
	do
	{
		m->dim_ctx.kdim_row = kr;
		n = fn(m, cd, gran, grp, j, mode, d, is_str, zval, nb, cap, cmatch, n);
		kr = kr != 0 ? sift_agg_map_dim_kdim_next(m, kr) : 0;
	} while (kr != 0);
	return n;
}

uint32
sift_agg_map_kmap_fold_cell(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
							uint32 cmatch, uint32 n, MapFoldCellFn fn)
{
	uint32		kr;

	if (m->dim_ctx.kdim < 0)
		return fn(m, cd, grp, cmatch, n);
	kr = sift_agg_map_dim_kdim_first(m, grp);
	do
	{
		m->dim_ctx.kdim_row = kr;
		n = fn(m, cd, grp, cmatch, n);
		kr = kr != 0 ? sift_agg_map_dim_kdim_next(m, kr) : 0;
	} while (kr != 0);
	return n;
}

bool
sift_agg_map_dim_kmap_gran_injective(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
									  const SiftPreaggGran *gran, uint32 nmatch, const MapKmapOps *ops)
{
	const SiftAggSpec *spec = m->spec;
	const MapDimCtx *dc = &m->dim_ctx;
	const int	key_dim = m->pb.key_dim;
	int			kidx[SIFT_AGG_MAX_KEYS];
	int			nk = 0;
	uint32		ht_cap;
	int		   *ht;
	KmapRowCtx *row_ctxs;
	KmapInjCell *cells;
	uint64	   *hashes;
	int64	   *key_codes;
	uint32		cell_idx[SIFT_VEC_LEN];
	uint32		n = 0,
				ncells = 0;
	bool		ok = true;

	if (key_dim < 0 || cd->dim_kind[key_dim] != SIFT_PDIM_DICT32 || !collect_kmap_keys(m, kidx, &nk))
		return false;
	ht_cap = pg_nextpower2_32(Max(gran->ncells * 2, 16));
	ht = palloc(ht_cap * sizeof(int));
	memset(ht, -1, ht_cap * sizeof(int));
	row_ctxs = palloc(Max(gran->ncells, 1) * sizeof(KmapRowCtx));
	cells = nk > 0 ? MemoryContextAllocAligned(CurrentMemoryContext, (Size) Max(gran->ncells, 1) * nk * sizeof(KmapInjCell), SIFT_VEC_ALIGN, 0) : NULL;
	hashes = palloc(Max(gran->ncells, 1) * sizeof(uint64));
	key_codes = palloc(Max(gran->ncells, 1) * sizeof(int64));

	m->has_period_row = false;
	if (m->range_dim >= 0 && m->match_rows != NULL && nmatch > 0)
		m->period_row = m->match_rows[0];
	ops->batch_reset(m);
	for (uint32 c = 0; c <= gran->ncells && ok; c++)
	{
		if (c < gran->ncells)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);
			uint32		cmatch = 1;

			if (grp->row_count == 0 || !ops->cell_passes(m, o, cd, grp))
				continue;
			if (m->use_month_cells &&
				(((grp->dim_null_mask >> m->pb.eb.range_month_dim) & 1) ||
				 !sift_agg_preagg_month_cell_matches(m->u->pipe->dim[m->range_dim],
													 sift_agg_preagg_cell_month(cd, grp, m->pb.eb.range_month_dim),
													 m->has_count_rows, m->dist_rpay,
													 spec->nkeys, m->match_rows, &cmatch) || cmatch == 0))
				continue;
			if (m->use_month_cells)
				m->period_row = m->match_rows[0];
			if (dc->ldim >= 0)
			{
				const uint32 lr = sift_agg_map_dim_ldim_first(m, grp);

				if (lr == 0)
					continue;
				m->dim_ctx.ldim_row = lr;
			}
			m->dim_ctx.kdim_row = sift_agg_map_dim_kdim_first(m, grp);
			cell_idx[n] = c;
			ops->cell_dims(m, grp, n);
			n++;
			if (n < SIFT_VEC_LEN)
				continue;
		}
		if (n > 0)
		{
			const SiftBatchSel *bs = m->u->em.obs;

			ops->prep_batch(m, n, true);
			for (int i = 0; i < nk && ok; i++)
				if (m->keyvec[kidx[i]]->type == SVEC_DATUM)
					ok = false;
			for (uint32 w = 0; ok && w < (n + 63) / 64; w++)
				for (uint64 bits = bs->mask[w]; ok && bits != 0; bits &= bits - 1)
				{
					const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));
					const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, cell_idx[r]);

					if (!inj_check_cell(m, cd, grp, key_dim, kidx, nk, r,
										ht, ht_cap, row_ctxs, cells, hashes, key_codes, &ncells))
						ok = false;
				}
			ops->batch_reset(m);
			n = 0;
		}
	}
	return ok;
}
