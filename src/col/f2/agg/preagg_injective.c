#include "postgres.h"

#include "agg/pipe.h"
#include "agg/distinct/pg.h"
#include "agg/unnest/pairs.h"
#include "agg/expr/pg.h"
#include "agg/unnest/test.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/preagg_elem.h"
#include "core/hash.h"
#include "core/memtrack.h"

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
	uint32		common_mask = ~UINT32_C(0);

	for (int s = 0; s < spec->nsets; s++)
		common_mask &= spec->set_mask[s];
	for (int i = 0; i < spec->nkeys; i++)
		if (spec->nsets != 0 && !((common_mask >> i) & 1))
			continue;
		else if (spec->key[i].derive == 0 && spec->key[i].src == SAGG_SRC_ELEM && spec->key[i].slot == 0)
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
	bool		inj = true;

	for (uint32 base = 0; base < dict->n && inj; base += SIFT_VEC_LEN)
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
			inj = (surv_seen += nact) <= 1;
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
		for (int i = 0; i < nk && inj; i++)
			inj = em->out[pipe->key_slot[kidx[i]]]->type != SVEC_DATUM;
		for (uint32 w = 0; w < (cnt + 63) / 64 && inj; w++)
			for (uint64 bits = bs->mask[w]; bits != 0 && inj; bits &= bits - 1)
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
							inj = false;
							break;
						}
					}
				if (inj)
				{
					hashes[ncells] = h;
					ht[at] = (int) ncells++;
				}
			}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return inj;
}
