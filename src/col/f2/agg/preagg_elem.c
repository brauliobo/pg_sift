/*
 * col/f2/agg/preagg_elem.c - what the row cubes (preagg.c), the cubes of element maps (map_preagg.c) and of two-level aggregates (two_preagg.c) share: where a leaf is in a cube, and the
 * dictionaries of the part that name the strings of its codes.
 */
#include "postgres.h"

#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/distinct/pg.h"
#include "agg/group/fast.h"
#include "agg/pipe.h"
#include "agg/star/star.h"
#include "agg/unnest/pairs.h"
#include "agg/unnest/test.h"
#include "agg/vexpr/str.h"
#include "col/f2/f2.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/pred/pred.h"
#include "col/granule/granule.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/popcount.h"

bool
sift_agg_preagg_fn_map(SiftAggElemFn fn)
{
	return fn >= SAGG_E_EACH;
}

bool
sift_agg_preagg_fn_ok(SiftAggElemFn fn)
{
	return sift_agg_preagg_fn_map(fn) || fn == SAGG_E_RECORDSET || fn == SAGG_E_ELEMS_TEXT || fn == SAGG_E_MEMBERS;
}

int
sift_agg_preagg_find_dim(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_leaf[d] == leaf)
			return d;
	return -1;
}

int
sift_agg_preagg_find_meas(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int i = 0; i < cd->nmeasures; i++)
		if (cd->meas_leaf[i] == leaf)
			return i;
	return -1;
}

int
sift_agg_preagg_find_dist(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int i = 0; i < cd->ndistinct; i++)
		if (cd->dist_leaf[i] == leaf)
			return i;
	return -1;
}

static SiftKeyDict
key_dict(const SiftF2GranOffer *o, const SiftPartDict *pd)
{
	return (SiftKeyDict) {.d = {.n = pd->n,.off = pd->off,.bytes = pd->bytes,.part = true},.gen = sift_agg_dict_gen(o->rel, o->desc->part_gen)};
}

bool
sift_agg_preagg_dim_dicts(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, SiftKeyDict *dict)
{
	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftPartDict *pd = cd->dim_kind[d] == SIFT_PDIM_DICT32 ? sift_part_dict_load(o->rel, o->part, cd->dim_leaf[d], SIFT_DICT_KIND_STR) : NULL;

		if (cd->dim_kind[d] == SIFT_PDIM_DICT32 && pd == NULL)
			return false;
		if (pd != NULL)
			dict[d] = key_dict(o, pd);
	}
	return true;
}

bool
sift_agg_preagg_dist_dict(const SiftF2GranOffer *o, int leaf, bool is_str, SiftKeyDict *out)
{
	const SiftPartDict *pd = sift_part_dict_load(o->rel, o->part, leaf, SIFT_DICT_KIND_STR);

	if (is_str != (pd != NULL))
		return false;
	if (pd != NULL)
		*out = key_dict(o, pd);
	return true;
}

static bool
sift_agg_preagg_dist_ref_ok(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int d, int b, bool is_str)
{
	const SiftPreaggDistRef *ref = cd->bin_meas != 0 ? sift_pag_bin_dist(cd, grp, d, b) : sift_pag_dist(cd, grp, d);
	const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

	if (mode == SIFT_PDIST_EMPTY)
		return true;
	if (mode == SIFT_PDIST_OVERFLOW)
		return false;
	return is_str ? (mode == SIFT_PDIST_U32_LIST || mode == SIFT_PDIST_DICT_BM) : (mode == SIFT_PDIST_I64_LIST);
}

void
sift_agg_preagg_dict_str_vec(SiftVec *v, const SiftKeyDict *dict, int64 code_key, uint32 n)
{
	if (v->type == SVEC_STRVIEW)
	{
		const uint32 code = sift_granule_dict_code(code_key, &dict->d);

		((SiftStrView *) v->data)[n] = sift_vstr_make(dict->d.bytes + dict->d.off[code], dict->d.off[code + 1] - dict->d.off[code]);
	}
	else if (v->type == SVEC_I32)
		((int32 *) v->data)[n] = (int32) code_key;
	else
		((int64 *) v->data)[n] = code_key;
}

bool
sift_agg_preagg_dist_gran_ok(const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran, int naggs, const int *dist, const bool *dist_str, const uint8 *bin_mask)
{
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;

	for (int j = 0; j < naggs; j++)
	{
		const int	d = dist[j];
		const bool	is_str = dist_str[j];

		if (d < 0)
			continue;
		for (uint32 c = 0; c < gran->ncells; c++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

			if (grp->row_count == 0)
				continue;
			for (int b = 0; b < nb; b++)
			{
				if (bin_mask != NULL && cd->bin_meas != 0 && !((bin_mask[j] >> b) & 1))
					continue;
				if (!sift_agg_preagg_dist_ref_ok(cd, grp, d, b, is_str))
					return false;
			}
		}
	}
	return true;
}

static bool
is_nullflag_pred(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int nf_dim, const SiftColPred *p)
{
	const SiftColDef *d = &o->schema->cols[p->col];

	return (p->op == SIFT_COLOP_ISNULL || p->op == SIFT_COLOP_NOTNULL) &&
		!sift_col_def_is_wide(d) && d->parent < 0 && d->lane == 0 &&
		cd->dim_leaf[nf_dim] == sift_f2_offer_leaf(o, p->col);
}

void
sift_agg_preagg_bind_nullflag_preds(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftColPred *preds, int npred,
									int nf_dim, SiftPreaggPredBind *pb, int *nf_covered)
{
	*nf_covered = 0;
	pb->nf_dim = nf_dim;
	pb->nf_want = 2;
	for (int k = 0; k < npred; k++)
	{
		pb->pred_nf_dim[k] = -1;
		pb->pred_nf_want[k] = 2;
		if (nf_dim >= 0 && is_nullflag_pred(o, cd, nf_dim, &preds[k]))
		{
			const uint8 want = preds[k].op == SIFT_COLOP_NOTNULL ? 1 : 0;

			pb->pred_nf_dim[k] = nf_dim;
			pb->pred_nf_want[k] = want;
			pb->nf_want = pb->nf_want == 2 ? want : (pb->nf_want == want ? want : 3);
			(*nf_covered)++;
		}
	}
}

static const SiftZone *
read_leaf_zones(const SiftF2GranOffer *o, MemoryContext pcx, int phys)
{
	const SiftSecDirEntry *zs = sift_part_section(o->part, SEC_ZONES);
	const uint32 ng = o->part->hdr.ngranules;
	SiftZone   *z;
	MemoryContext old;

	if (zs == NULL || phys < 0 || phys >= o->part->hdr.ncols ||
		zs->len != (uint64) o->part->hdr.ncols * ng * sizeof(SiftZone))
		return NULL;
	old = MemoryContextSwitchTo(pcx);
	z = palloc(ng * sizeof(SiftZone));
	sift_part_read_section_bytes(o->rel, o->part, zs, (uint64) phys * ng * sizeof(SiftZone), (uint64) ng * sizeof(SiftZone), z);
	MemoryContextSwitchTo(old);
	return z;
}

bool
sift_agg_preagg_preds_pass(const SiftF2GranOffer *o, MemoryContext pcx, const SiftColPred *preds, int npred,
						   struct SiftPredSet *psets, SiftPreaggPredBind *pb)
{
	if (npred == 0 || o->rows_pass)
		return true;
	for (int k = 0; k < npred; k++)
	{
		const SiftColPred *p = &preds[k];
		const int	phys = sift_f2_offer_leaf(o, p->col);
		const bool	exc = phys >= 0 && sift_f2_exc_has(pb->exc, pb->nexc, o->g, phys);

		if (pb->pred_nf_dim[k] >= 0)
		{
			if (exc)
				return false;
			continue;
		}
		if (!pb->pred_zones_done[k])
		{
			pb->pred_zones[k] = read_leaf_zones(o, pcx, phys);
			pb->pred_zones_done[k] = true;
		}
		if (pb->pred_zones[k] == NULL ||
			sift_f2_zone_verdict(&o->schema->cols[p->col], p, &pb->pred_zones[k][o->g], o->gd->nrows, exc, &psets[k]) != Z_ALL)
			return false;
	}
	return true;
}

static bool
range_rows_distinct_ok(const SiftStarDim *dim, const int *rpay, int nkeys, const uint32 *rows, uint32 nmatch)
{
	for (uint32 a = 0; a < nmatch; a++)
		for (uint32 b = a + 1; b < nmatch; b++)
		{
			bool		same = true;

			for (int i = 0; i < nkeys && same; i++)
			{
				const int	pay = rpay[i];
				uint32		ra = rows[a] + 1,
							rb = rows[b] + 1;
				uint64		va = 0,
							vb = 0,
							nna[SIFT_VEC_WORDS],
							nnb[SIFT_VEC_WORDS];

				if (pay < 0)
					continue;
				if (dim->shape.pcls[pay] == SSC_STR)
				{
					SiftStrView sa = {0},
								sb = {0};

					sift_star_gather_str(dim, pay, &ra, 1, &sa, nna);
					sift_star_gather_str(dim, pay, &rb, 1, &sb, nnb);
					same = (nna[0] & 1) == (nnb[0] & 1) && (!(nna[0] & 1) || (sa.len == sb.len && memcmp(sift_vstr_bytes(&sa), sift_vstr_bytes(&sb), sa.len) == 0));
				}
				else
				{
					sift_star_gather_bits(dim, pay, &ra, 1, &va, nna);
					sift_star_gather_bits(dim, pay, &rb, 1, &vb, nnb);
					if ((nna[0] & 1) != (nnb[0] & 1))
						same = false;
					else if ((nna[0] & 1) && dim->shape.pcls[pay] == SSC_F64)
					{
						double		fa,
									fb;

						memcpy(&fa, &va, sizeof(fa));
						memcpy(&fb, &vb, sizeof(fb));
						same = sift_distinct_f64_bits(fa) == sift_distinct_f64_bits(fb);
					}
					else if (nna[0] & 1)
						same = va == vb;
				}
			}
			if (same)
				return false;
		}
	return true;
}

bool
sift_agg_preagg_range_match(const SiftF2GranOffer *o, MemoryContext pcx, const struct SiftStarDim *dim, int range_leaf,
							SiftPreaggPredBind *pb, bool distinct_pay, const int *rpay, int nkeys,
							uint32 **match_rows, uint32 *match_cap, uint32 *nmatch)
{
	const int	phys = sift_f2_offer_leaf(o, range_leaf);
	const SiftColDef *def = &o->schema->cols[range_leaf];
	const SiftZone *z;

	*nmatch = 0;
	if (phys < 0 || sift_col_def_is_wide(def) || def->parent >= 0 || def->lane != 0 ||
		def->store != SIFT_COLS_INT || sift_col_def_has_kinds(def))
		return false;
	if (dim->nrng == 0)
		return true;
	if (!pb->range_zones_done)
	{
		pb->range_zones = read_leaf_zones(o, pcx, phys);
		pb->range_zones_done = true;
	}
	if (pb->range_zones == NULL || sift_f2_exc_has(pb->exc, pb->nexc, o->g, phys))
		return false;
	z = &pb->range_zones[o->g];
	if (z->flags & SIFT_ZONE_NONE)
		return true;
	if (dim->nrng > *match_cap)
	{
		MemoryContext old = MemoryContextSwitchTo(pcx);

		*match_rows = *match_rows ? repalloc(*match_rows, dim->nrng * sizeof(uint32)) : palloc(dim->nrng * sizeof(uint32));
		*match_cap = dim->nrng;
		MemoryContextSwitchTo(old);
	}
	for (uint32 r = 0; r < dim->nrng; r++)
	{
		int64		lo = dim->rng_lo[r],
					hi = dim->rng_hi[r];

		if (!dim->shape.lo_inc)
		{
			if (lo == PG_INT64_MAX)
				continue;
			lo++;
		}
		if (!dim->shape.hi_inc)
		{
			if (hi == PG_INT64_MIN)
				continue;
			hi--;
		}
		if (lo > hi || z->max < lo || z->min > hi)
			continue;
		if (lo <= z->min && z->max <= hi)
		{
			if (z->nnull > 0)
				return false;
			(*match_rows)[(*nmatch)++] = dim->rng_ord[r];
		}
		else
			return false;
	}
	if (*nmatch > 1 && distinct_pay && !range_rows_distinct_ok(dim, rpay, nkeys, *match_rows, *nmatch))
		return false;
	return true;
}

SiftVecType
sift_agg_preagg_star_vec_type(const struct SiftStarDim *dim, int pay)
{
	switch (dim->shape.pcls[pay])
	{
		case SSC_STR:
			return SVEC_STRVIEW;
		case SSC_F64:
			return SVEC_F64;
		default:
			return SVEC_I64;
	}
}

void
sift_agg_preagg_range_set_period(const struct SiftStarDim *dim, uint32 row, const int *rpay, int nkeys, SiftVec *rvec, uint64 **rvalid)
{
	const uint32 dr = row + 1;

	for (int i = 0; i < nkeys; i++)
	{
		const int	pay = rpay[i];
		uint64		val = 0,
					nn[SIFT_VEC_WORDS];

		if (pay < 0)
			continue;
		if (rvec[i].type == SVEC_STRVIEW)
		{
			SiftStrView sv = {0};
			SiftStrView *dst = (SiftStrView *) rvec[i].data;

			sift_star_gather_str(dim, pay, &dr, 1, &sv, nn);
			for (uint32 k = 0; k < SIFT_VEC_LEN; k++)
				dst[k] = sv;
		}
		else
		{
			uint64	   *dst = (uint64 *) rvec[i].data;

			sift_star_gather_bits(dim, pay, &dr, 1, &val, nn);
			for (uint32 k = 0; k < SIFT_VEC_LEN; k++)
				dst[k] = val;
		}
		rvec[i].all_valid = (nn[0] & 1) != 0;
		memset(rvalid[i], (nn[0] & 1) ? 0xff : 0x00, SIFT_VEC_WORDS * sizeof(uint64));
	}
}

static bool
col_only_slot0(const SiftAggSpec *spec, const SiftAggCol *c)
{
	if (c->derive == 0)
		return c->src == SAGG_SRC_ELEM && c->slot == 0;
	{
		const SiftAggDerive *d = &spec->derive[c->derive - 1];

		if (d->kind != SVD_PG_EXPR)
		{
			for (int i = 0; i < d->ncond; i++)
				if (!col_only_slot0(spec, &d->cond[i]))
					return false;
			return col_only_slot0(spec, &d->src);
		}
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, d, &it);
			for (int i = 0; i < it.nin; i++)
				if (!col_only_slot0(spec, &it.col[i]))
					return false;
			return true;
		}
	}
}

static void
mark_slot0_derives(const SiftAggSpec *spec, const SiftAggCol *c, bool *need)
{
	if (c->derive == 0)
		return;
	{
		const int	k = c->derive - 1;
		const SiftAggDerive *d = &spec->derive[k];

		if (need[k])
			return;
		need[k] = true;
		if (d->kind != SVD_PG_EXPR)
		{
			for (int i = 0; i < d->ncond; i++)
				mark_slot0_derives(spec, &d->cond[i], need);
			mark_slot0_derives(spec, &d->src, need);
		}
		else
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, d, &it);
			for (int i = 0; i < it.nin; i++)
				mark_slot0_derives(spec, &it.col[i], need);
		}
	}
}

typedef struct InjKeyCell
{
	bool		isnull;
	uint64		val;
	SiftStrView sv;
} InjKeyCell;

static bool
inj_cell_eq(const SiftVec *v, const InjKeyCell *a, const InjKeyCell *b)
{
	if (a->isnull != b->isnull)
		return false;
	if (a->isnull)
		return true;
	if (v->type == SVEC_STRVIEW)
		return a->sv.len == b->sv.len && memcmp(sift_vstr_bytes(&a->sv), sift_vstr_bytes(&b->sv), a->sv.len) == 0;
	return a->val == b->val;
}

bool
sift_agg_preagg_map_injective(const SiftAggSpec *spec, SiftUnEmit *em, SiftAggElemEval *eev,
							  const SiftAggPipe *pipe, const SiftGranuleDict *dict, MemoryContext pcx,
							  uint64 *keep)
{
	int			kidx[SIFT_AGG_MAX_KEYS],
				nk = 0;
	bool		need_drv[SIFT_AGG_MAX_DERIVE] = {0};
	bool		filter_dict;
	uint32		surv_seen = 0,
				ht_cap,
				ncells = 0;
	MemoryContext cx,
				old;
	int		   *ht;
	InjKeyCell *cells;
	uint64	   *hashes;
	SiftVec		ev[SIFT_AGG_XELEM_COLS] = {0};

	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].derive == 0 && spec->key[i].src == SAGG_SRC_ELEM && spec->key[i].slot == 0)
			return true;
		else if (col_only_slot0(spec, &spec->key[i]))
		{
			kidx[nk++] = i;
			mark_slot0_derives(spec, &spec->key[i], need_drv);
		}
	if (dict->n <= 1)
		return true;
	filter_dict = eev != NULL && (sift_agg_elem_eval_cols(eev) & ~UINT64CONST(1)) == 0;
	if (nk == 0 && !filter_dict)
		return false;
	cx = sift_mem_allocset_create(pcx, "sift map preagg inject");
	old = MemoryContextSwitchTo(cx);
	ht_cap = pg_nextpower2_32(Max(dict->n * 2, 16));
	ht = palloc(ht_cap * sizeof(int));
	memset(ht, -1, ht_cap * sizeof(int));
	cells = nk > 0 ? MemoryContextAllocAligned(cx, (Size) dict->n * nk * sizeof(InjKeyCell), SIFT_VEC_ALIGN, 0) : NULL;
	hashes = nk > 0 ? palloc(dict->n * sizeof(uint64)) : NULL;
	for (uint32 base = 0; base < dict->n; base += SIFT_VEC_LEN)
	{
		const uint32 cnt = Min(SIFT_VEC_LEN, dict->n - base);
		const int	slot0 = em->ncols;
		SiftStrView *sv0 = (SiftStrView *) em->out_data[slot0];
		uint64	   *valid0 = em->out_valid[slot0];
		SiftBatchSel *bs = em->obs;
		uint32		nact = 0;

		em->out[slot0] = &em->outv[slot0];
		memset(valid0, 0xff, SIFT_VEC_WORDS * sizeof(uint64));
		for (uint32 r = 0; r < cnt; r++)
		{
			const uint32 off = dict->off[base + r];

			sv0[r] = sift_vstr_make(dict->bytes + off, dict->off[base + r + 1] - off);
		}
		em->outv[slot0] = (SiftVec) {.data = sv0,.valid = valid0,.len = (uint16) cnt,.all_valid = true,.dense = true,.type = SVEC_STRVIEW};
		ev[0] = em->outv[slot0];
		memset(keep, 0, (SIFT_VEC_WORDS + 1) * sizeof(uint64));
		if (filter_dict)
			sift_agg_elem_eval(eev, ev, 0, cnt, NULL, keep);
		else
			for (uint32 r = 0; r < cnt; r++)
				keep[r >> 6] |= UINT64CONST(1) << (r & 63);
		*bs = (SiftBatchSel) {.n_raw = (uint16) cnt};
		for (uint32 w = 0; w < (cnt + 63) / 64; w++)
			nact += (uint32) sift_pc64(bs->mask[w] = keep[w]);
		bs->n_active = (uint16) nact;
		bs->all_active = nact == cnt;
		if (nact == 0)
			continue;
		if (nk == 0)
		{
			surv_seen += nact;
			if (surv_seen > 1)
			{
				MemoryContextSwitchTo(old);
				MemoryContextDelete(cx);
				return false;
			}
			continue;
		}
		for (int k = 0; k < spec->nderive; k++)
			if (need_drv[k])
			{
				if (spec->derive[k].kind == SVD_PG_EXPR)
					sift_un_emit_pg_pairs(em, k);
				else
					sift_un_emit_arith_pairs(em, k, cnt);
			}
		for (int i = 0; i < nk; i++)
			if (em->out[pipe->key_slot[kidx[i]]]->type == SVEC_DATUM)
			{
				MemoryContextSwitchTo(old);
				MemoryContextDelete(cx);
				return false;
			}
		for (uint32 w = 0; w < (cnt + 63) / 64; w++)
			for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
			{
				const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));
				uint64		h = 0;
				InjKeyCell *cur = &cells[(Size) ncells * nk];
				uint32		at;

				for (int i = 0; i < nk; i++)
				{
					const SiftVec *v = em->out[pipe->key_slot[kidx[i]]];
					const bool	ok = v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1);
					uint64		kh;

					cur[i].isnull = !ok;
					if (!ok)
						kh = UINT64CONST(0x9e3779b97f4a7c15);
					else if (v->type == SVEC_STRVIEW)
					{
						SiftStrView s = ((const SiftStrView *) v->data)[r];
						char	   *copy = s.len > 12 ? palloc(s.len) : NULL;

						if (copy != NULL)
						{
							memcpy(copy, sift_vstr_bytes(&s), s.len);
							s = sift_vstr_make(copy, s.len);
						}
						cur[i].sv = s;
						kh = sift_fmix64(sift_aggk_hash_bytes(sift_vstr_bytes(&s), s.len));
					}
					else
					{
						const uint64 val = v->type == SVEC_F64 ? sift_distinct_f64_bits(((const double *) v->data)[r]) :
							v->type == SVEC_I32 ? (uint64) (int64) ((const int32 *) v->data)[r] :
							v->type == SVEC_BOOL ? (uint64) ((const uint8 *) v->data)[r] :
							((const uint64 *) v->data)[r];

						cur[i].val = val;
						kh = sift_fmix64(val);
					}
					h = sift_fmix64(h * 31 + kh);
				}
				for (at = (uint32) h & (ht_cap - 1); ht[at] >= 0; at = (at + 1) & (ht_cap - 1))
					if (hashes[ht[at]] == h)
					{
						bool		eq = true;

						for (int i = 0; i < nk && eq; i++)
							eq = inj_cell_eq(em->out[pipe->key_slot[kidx[i]]], &cells[(Size) ht[at] * nk + i], &cur[i]);
						if (eq)
						{
							MemoryContextSwitchTo(old);
							MemoryContextDelete(cx);
							return false;
						}
					}
				hashes[ncells] = h;
				ht[at] = (int) ncells++;
			}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return true;
}
