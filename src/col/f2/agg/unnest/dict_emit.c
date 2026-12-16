/*
 * col/f2/agg/unnest/dict_emit.c - batch emission, element filter evaluation, and 1-key/2-key
 * LEFT JOIN bypass using the per-granule dictionary cache (dict_int.h).
 */
/* check-memory: allow-allocs arrays follow the columns of one statement or the dictionary entries of one granule */
#include "postgres.h"

#include "utils/memutils.h"

#include "agg/group/int.h"
#include "agg/join/lookup.h"
#include "agg/star/star.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/unnest/dict_int.h"
#include "core/popcount.h"

static inline uint64
mix64(uint64 x)
{
	x += UINT64CONST(0x9e3779b97f4a7c15);
	x = (x ^ (x >> 30)) * UINT64CONST(0xbf58476d1ce4e5b9);
	x = (x ^ (x >> 27)) * UINT64CONST(0x94d049bb133111eb);
	return x ^ (x >> 31);
}

void
sift_f2_unnest_dict_begin_batch(UnRun *u, const SiftF2ExtBatch *b, SiftVec *ev)
{
	UnDictMap  *dm = u->dict_map;
	const SiftF2ElemStream *es = b->elem;

	if (dm == NULL)
		return;
	if (es == NULL || es->child_type[0] != SVEC_DICT32 || es->child_dict[0] == NULL)
	{
		dm->batch_active = false;
		return;
	}
	dm->batch_active = true;
	dm->dict = es->child_dict[0];
	dm->codes = (const uint32 *) es->child_data[0];
	dm->valid0 = es->child_valid[0];
	if (!udm_use_dict(u, dm, dm->dict))
		dm->batch_active = false;
}

const uint64 *
sift_f2_unnest_dict_elem_keep(UnRun *u, const SiftF2ExtBatch *b, const SiftVec *ev)
{
	UnDictMap  *dm = u->dict_map;
	const SiftF2ElemStream *es = b->elem;
	const SiftGranuleDict *dict;
	const uint32 *codes;
	const uint64 *valid0;
	const uint32 words = (es->n_elems + 63) / 64 + 1;

	if (dm == NULL || u->eev == NULL || es->child_type[0] != SVEC_DICT32 || es->child_dict[0] == NULL ||
		sift_agg_elem_eval_cols(u->eev) != 1)
		return NULL;
	dict = es->child_dict[0];
	codes = (const uint32 *) es->child_data[0];
	valid0 = es->child_valid[0];
	if (!sift_dict_cache_valid(dict, dm->keep_gen) || dm->dict_keep == NULL)
	{
		const uint32 nent = dict->n + 1;
		SiftStrView *sv = MemoryContextAllocAligned(u->bcx, Max((Size) nent * sizeof(SiftStrView), 1) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
		uint64	   *sv_valid = MemoryContextAllocZero(u->bcx, ((nent + 63) / 64 + 1) * sizeof(uint64));
		SiftVec		dv = {.type = SVEC_STRVIEW,.data = sv,.valid = sv_valid,.len = (uint16) Min(nent, UINT16_MAX),.all_valid = false,.dense = true};
		MemoryContext old = MemoryContextSwitchTo(dm->gcx);

		if (!udm_use_dict(u, dm, dict))
		{
			MemoryContextSwitchTo(old);
			return NULL;
		}
		dm->dict_keep = MemoryContextAllocZero(dm->gcx, ((nent + 63) / 64 + 1) * sizeof(uint64));
		MemoryContextSwitchTo(old);
		for (uint32 c = 0; c < dict->n; c++)
		{
			sv[c] = dm->dict_sv[c];
			sv_valid[c >> 6] |= UINT64CONST(1) << (c & 63);
		}
		sift_agg_elem_eval(u->eev, &dv, 0, nent, NULL, dm->dict_keep);
		dm->keep_gen = dict->gcx_gen;
	}
	if (words > dm->batch_keep_cap)
	{
		dm->batch_keep = MemoryContextAllocZero(dm->cx, words * sizeof(uint64));
		dm->batch_keep_cap = words;
	}
	else if (es->elem_lo < es->elem_hi)
	{
		const uint32 w0 = es->elem_lo / 64;
		const uint32 w1 = (es->elem_hi + 63) / 64;

		memset(dm->batch_keep + w0, 0, (w1 - w0) * sizeof(uint64));
	}
	for (uint32 e = es->elem_lo; e < es->elem_hi; e++)
	{
		const uint32 code = udm_bit_at(valid0, e) ? codes[e] : dict->n;

		if ((dm->dict_keep[code >> 6] >> (code & 63)) & 1)
			dm->batch_keep[e >> 6] |= UINT64CONST(1) << (e & 63);
	}
	return dm->batch_keep;
}

static uint32
resolve_todo(UnRun *u, UnDictMap *dm, uint32 m, bool *elem0_all_valid)
{
	const uint32 n = dm->dict->n;
	uint64	   *e0_valid = u->eused[0] ? u->em.out_valid[u->ncols] : NULL;
	bool		all_valid = true;
	uint32		ntodo = 0;

	if (e0_valid != NULL)
		memset(e0_valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (uint32 i = 0; i < m; i++)
	{
		const uint32 e = u->eidx[i];
		const uint32 code = (e != SIFT_GATHER_NONE && udm_bit_at(dm->valid0, e)) ? dm->codes[e] : n;

		dm->codes_out[i] = code;
		if (code < n)
		{
			if (e0_valid != NULL)
				e0_valid[i >> 6] |= UINT64CONST(1) << (i & 63);
		}
		else
			all_valid = false;
		if (!dm->seen[code])
		{
			dm->seen[code] = 1;
			dm->todo[ntodo++] = code;
		}
	}
	*elem0_all_valid = all_valid;
	if (ntodo == 0)
		return 0;
	for (int k = 0; k < u->spec->nderive; k++)
		if (dm->drv[k].active)
			udm_eval_expr_on_todo(dm->gcx, dm->drv[k].pg, dm->drv[k].vtype, dm->drv[k].typlen, dm->drv[k].typbyval,
								  dm->dict_sv, n, dm->todo, ntodo, dm->drv[k].data, dm->drv[k].valid, &u->em.pgout[k]);
	for (uint32 bm = dm->dim_mask; bm != 0; bm &= bm - 1)
	{
		const int	d = __builtin_ctz(bm);
		UnDictDim  *dd = &dm->dims[d];

		if (dd->dim_kexpr != NULL)
			udm_eval_expr_on_todo(dm->gcx, dd->dim_kexpr, dd->dim_ktype, dd->dim_ktyplen, dd->dim_ktypbyval,
								  dm->dict_sv, n, dm->todo, ntodo, dd->kexpr_data, dd->kexpr_valid, &dd->dim_kout);
		if (dd->dim_1key)
			udm_probe_1key_todo(u, dm, d, dm->todo, ntodo);
	}
	return ntodo;
}

static void
gather_dict_vec(SiftVec *out, uint64 *out_valid, void *out_data, SiftVecType t, int16 typlen, bool typbyval, Oid typid,
				const void *dict_data, const uint64 *dict_valid, const uint32 *codes_out, uint32 m)
{
	const size_t w = sift_gather_width(t);
	bool		all_valid = true;

	memset(out_valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (uint32 i = 0; i < m; i++)
	{
		const uint32 code = codes_out[i];
		const bool	ok = dict_valid == NULL || ((dict_valid[code >> 6] >> (code & 63)) & 1);

		if (ok)
		{
			memcpy((char *) out_data + (size_t) i * w, (const char *) dict_data + (size_t) code * w, w);
			out_valid[i >> 6] |= UINT64CONST(1) << (i & 63);
		}
		else
		{
			memset((char *) out_data + (size_t) i * w, 0, w);
			all_valid = false;
		}
	}
	*out = (SiftVec) {.data = out_data,.valid = out_valid,.len = (uint16) m,.all_valid = all_valid,.dense = true,.type = t,
		.typid = typid,.typlen = typlen,.typbyval = typbyval};
}

static void
gather_elem0_sv(UnRun *u, const UnDictMap *dm, uint32 m)
{
	const int	slot0 = u->ncols;
	const uint32 n = dm->dict->n;
	SiftStrView *dst = (SiftStrView *) u->em.out_data[slot0];
	uint64	   *valid = u->em.out_valid[slot0];
	bool		all_valid = true;

	memset(valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (uint32 i = 0; i < m; i++)
	{
		const uint32 code = dm->codes_out[i];

		if (code < n)
		{
			dst[i] = dm->dict_sv[code];
			valid[i >> 6] |= UINT64CONST(1) << (i & 63);
		}
		else
		{
			dst[i] = (SiftStrView) {0};
			all_valid = false;
		}
	}
	*u->em.out[slot0] = (SiftVec) {.data = dst,.valid = valid,.len = (uint16) m,.all_valid = all_valid,.dense = true,.type = SVEC_STRVIEW};
}

static inline int64
attr_int_at(const SiftVec *v, uint32 r)
{
	if (v->type == SVEC_I32)
		return ((const int32 *) v->data)[r];
	if (v->type == SVEC_BOOL)
		return ((const uint8 *) v->data)[r];
	return ((const int64 *) v->data)[r];
}

static void
bind_elem0_dict(UnRun *u, UnDictMap *dm, const SiftVec *elem0, uint32 m, bool all_valid)
{
	const int	slot0 = u->ncols;

	*u->em.out[slot0] = (SiftVec) {
		.data = dm->codes_out,
		.valid = all_valid ? NULL : u->em.out_valid[slot0],
		.len = (uint16) m,
		.all_valid = all_valid,
		.dense = true,
		.type = SVEC_DICT32,
		.dict = elem0->dict
	};
}

static bool
resolve_2key_matches(UnRun *u, UnDictMap *dm, const SiftVec *fact, int d, uint32 m, uint32 *match_out)
{
	UnDictDim  *dd = &dm->dims[d];
	const SiftStarDim *dim = u->pipe->dim[d];
	const SiftVec *av = &fact[dd->attr_slot];
	const uint32 n = dm->dict->n;
	uint16		miss_row[SIFT_VEC_LEN];
	uint16		miss_uid[SIFT_VEC_LEN];
	int64		uniq_attr[SIFT_VEC_LEN];
	uint32		uniq_code[SIFT_VEC_LEN];
	uint32		uniq_slot[SIFT_VEC_LEN];
	uint16		ovf_ht[SIFT_VEC_LEN * 2];
	bool		ovf_init = false;
	uint32		nmiss = 0;
	uint32		nuniq = 0;
	bool		has_multi = false;

	Assert(m <= SIFT_VEC_LEN);
	for (uint32 i = 0; i < m; i++)
	{
		const uint32 pr = u->pidx[i];
		const uint32 code = dm->codes_out[i];
		const bool	a_ok = av->all_valid || ((av->valid[pr >> 6] >> (pr & 63)) & 1);
		const bool	e_ok = dd->dim_kexpr != NULL ? (((dd->kexpr_valid[code >> 6] >> (code & 63)) & 1) != 0) : (code < n);
		int64		aval;
		uint32		hash;
		uint32		slot;

		if (!a_ok || !e_ok)
		{
			match_out[i] = 0;
			continue;
		}
		aval = attr_int_at(av, pr);
		hash = (uint32) (mix64((uint64) aval) ^ mix64(code));
		slot = hash & UDM_PAIR_HT_MASK;
		for (;;)
		{
			UnDictPairSlot *ent = &dd->pair_ht[slot];

			if (!ent->used)
			{
				if (dd->pair_used < UDM_PAIR_HT_MAXLOAD)
				{
					const uint32 uid = nuniq++;

					*ent = (UnDictPairSlot) {.attr_val = (uint64) aval,.dict_code = code,.dim_row = uid,.multi = 0,.used = 2};
					dd->pair_used++;
					uniq_attr[uid] = aval;
					uniq_code[uid] = code;
					uniq_slot[uid] = slot;
					miss_row[nmiss] = (uint16) i;
					miss_uid[nmiss++] = (uint16) uid;
				}
				else
				{
					uint32		os = hash & (SIFT_VEC_LEN * 2 - 1);

					if (!ovf_init)
					{
						memset(ovf_ht, 0, sizeof(ovf_ht));
						ovf_init = true;
					}
					while (ovf_ht[os] != 0)
					{
						const uint32 uid = ovf_ht[os] - 1;

						if (uniq_attr[uid] == aval && uniq_code[uid] == code)
							break;
						os = (os + 1) & (SIFT_VEC_LEN * 2 - 1);
					}
					if (ovf_ht[os] == 0)
					{
						const uint32 uid = nuniq++;

						uniq_attr[uid] = aval;
						uniq_code[uid] = code;
						uniq_slot[uid] = UDM_PAIR_HT_CAP;
						ovf_ht[os] = (uint16) (uid + 1);
					}
					miss_row[nmiss] = (uint16) i;
					miss_uid[nmiss++] = (uint16) (ovf_ht[os] - 1);
				}
				break;
			}
			if (ent->attr_val == (uint64) aval && ent->dict_code == code)
			{
				if (ent->used == 2)
				{
					miss_row[nmiss] = (uint16) i;
					miss_uid[nmiss++] = (uint16) ent->dim_row;
				}
				else
				{
					match_out[i] = ent->dim_row;
					has_multi |= ent->multi != 0;
				}
				break;
			}
			slot = (slot + 1) & UDM_PAIR_HT_MASK;
		}
	}
	if (nuniq > 0)
	{
		int64		ma[SIFT_VEC_LEN] pg_attribute_aligned(SIFT_VEC_ALIGN);
		SiftStrView ms[SIFT_VEC_LEN] pg_attribute_aligned(SIFT_VEC_ALIGN);
		char		mk[SIFT_VEC_LEN * 32 + SIFT_VEC_PAD] pg_attribute_aligned(SIFT_VEC_ALIGN);
		uint64		active[SIFT_VEC_WORDS];
		uint32		mmatch[SIFT_VEC_LEN];
		SiftVec		va = {.type = SVEC_I64,.data = ma,.len = (uint16) nuniq,.all_valid = true,.dense = true};
		SiftVec		ve;
		SiftStarProbe pr = {.n = (uint16) nuniq,.active = active};

		memset(active, 0, sizeof(active));
		for (uint32 j = 0; j < nuniq; j++)
		{
			active[j >> 6] |= UINT64CONST(1) << (j & 63);
			ma[j] = uniq_attr[j];
			if (dd->dim_kexpr == NULL)
				ms[j] = dm->dict_sv[uniq_code[j]];
			else
			{
				void	   *dst = dd->dim_ktype == SVEC_STRVIEW ? (void *) ms : (void *) mk;

				memcpy((char *) dst + (size_t) j * dd->dim_kwidth, (const char *) dd->kexpr_data + (size_t) uniq_code[j] * dd->dim_kwidth, dd->dim_kwidth);
			}
		}
		if (dd->dim_kexpr == NULL)
			ve = (SiftVec) {.type = SVEC_STRVIEW,.data = ms,.len = (uint16) nuniq,.all_valid = true,.dense = true};
		else
			ve = (SiftVec) {.type = dd->dim_ktype,.data = dd->dim_ktype == SVEC_STRVIEW ? (void *) ms : (void *) mk,.len = (uint16) nuniq,
				.all_valid = true,.dense = true,.typid = dd->dim_ktype == SVEC_DATUM ? dd->dim_kexpr->restype : InvalidOid,
				.typlen = dd->dim_ktyplen,.typbyval = dd->dim_ktypbyval};
		pr.key[dd->attr_key_idx] = &va;
		pr.key[dd->elem_key_idx] = &ve;
		u->stats->dim_probes += nuniq;
		sift_star_probe(dim, &pr, mmatch);
		for (uint32 j = 0; j < nuniq; j++)
		{
			const uint32 row = mmatch[j];
			const uint8 multi = (!dim->unique_keys && row != 0 && dim->next[row - 1] != 0) ? 1 : 0;

			has_multi |= multi != 0;
			if (uniq_slot[j] < UDM_PAIR_HT_CAP)
			{
				dd->pair_ht[uniq_slot[j]].dim_row = row;
				dd->pair_ht[uniq_slot[j]].multi = multi;
				dd->pair_ht[uniq_slot[j]].used = 1;
			}
		}
		for (uint32 j = 0; j < nmiss; j++)
			match_out[miss_row[j]] = mmatch[miss_uid[j]];
	}
	return has_multi;
}

static void
gather_needed_fact(UnRun *u, const UnDictMap *dm, const SiftVec *fact, uint32 m)
{
	SiftBatchSel *bs = u->em.obs;

	bs->n_raw = bs->n_active = (uint16) m;
	bs->all_active = true;
	bs->has_sel = false;
	memset(bs->mask, 0, sizeof(bs->mask));
	for (uint32 w = 0; w < m / 64; w++)
		bs->mask[w] = ~UINT64CONST(0);
	if (m % 64 != 0)
		bs->mask[m / 64] = (UINT64CONST(1) << (m % 64)) - 1;
	for (int i = 0; i < u->em.ncols; i++)
	{
		if (!dm->fact_need[i])
			continue;
		sift_vec_gather(u->em.out[i], u->em.out_valid[i], u->em.out_data[i], &fact[i], u->em.pidx, m);
		sift_vec_gather_nan(u->em.out[i], u->em.out_nan[i], &fact[i], u->em.pidx, m);
		if (u->em.nan_refused[i])
			sift_agg_refuse_nan(u->em.out[i], bs);
	}
}

bool
sift_f2_unnest_dict_emit_pairs(UnRun *u, const SiftVec *fact, const SiftVec *elems, uint32 m)
{
	UnDictMap  *dm = u->dict_map;
	SiftBatchSel *bs = &u->obs;
	uint32		pre_mask = u->parent_match_mask;
	const uint32 *pre_match[SIFT_STAR_MAX_DIMS];
	bool		any_multi = false;
	bool		elem0_all_valid = true;

	if (dm == NULL || !dm->batch_active || elems == NULL || elems[0].type != SVEC_DICT32)
		return false;
	resolve_todo(u, dm, m, &elem0_all_valid);
	gather_needed_fact(u, dm, fact, m);
	if (u->eused[0] && dm->need_elem0_sv)
	{
		if (elems[0].dict != NULL)
			bind_elem0_dict(u, dm, &elems[0], m, elem0_all_valid);
		else
			gather_elem0_sv(u, dm, m);
	}
	for (int c = 1; c < u->nel; c++)
		if (u->eused[c])
			sift_vec_gather(u->em.out[u->ncols + c], u->em.out_valid[u->ncols + c], u->em.out_data[u->ncols + c], &elems[c], u->eidx, m);
	for (int k = 0; k < u->ntests; k++)
		if (u->flag_used[k])
			sift_vec_gather(u->em.out[flag_slot(u, k)], u->em.out_valid[flag_slot(u, k)], u->em.out_data[flag_slot(u, k)], &u->flagv[k], u->pidx, m);
	for (int k = 0; k < u->spec->nderive; k++)
		if (dm->drv[k].active)
		{
			const UnDictDrv *dr = &dm->drv[k];

			gather_dict_vec(&u->em.outv[dr->slot], u->em.out_valid[dr->slot], u->em.out_data[dr->slot], dr->vtype, dr->typlen, dr->typbyval,
							dr->pg->restype, dr->data, dr->valid, dm->codes_out, m);
			u->em.out[dr->slot] = &u->em.outv[dr->slot];
		}
	if (dm->any_drv)
	{
		for (int k = 0; k < u->spec->nderive; k++)
			if (!dm->drv[k].active)
			{
				if (u->spec->derive[k].kind == SVD_PG_EXPR)
					sift_un_emit_pg_pairs(&u->em, k);
				else
					sift_un_emit_arith_pairs(&u->em, k, m);
			}
	}
	else if (u->spec->nderive > 0)
		sift_un_emit_derive_pairs(&u->em, m);
	if (u->row_slot >= 0)
		sift_un_emit_row_numbers(&u->em, m);
	if (bs->n_active == 0)
		return true;
	if (dm->direct_sink && u->pipe->sink != NULL && pre_mask == 0 && dm->dim_mask == 0)
	{
		SiftAggPipe *p = u->pipe;
		const int	nvec = sift_agg_spec_nvec(u->spec);

		for (int k = 0; k < u->spec->nkeys; k++)
			p->keyvec[k] = u->em.out[p->key_slot[k]];
		for (int v = 0; v < nvec; v++)
			p->argvec[v] = p->arg_slot[v] >= 0 ? u->em.out[p->arg_slot[v]] : NULL;
		p->rows_out += bs->n_active;
		p->sink(p->sink_arg, bs, p->keyvec, p->argvec);
		return true;
	}
	for (uint32 pm = pre_mask; pm != 0; pm &= pm - 1)
	{
		const int	d = __builtin_ctz(pm);
		const uint32 *src = u->parent_match[d];
		uint32	   *dst = u->parent_match_out[d];

		for (uint32 i = 0; i < m; i++)
			dst[i] = src[u->pidx[i]];
		pre_match[d] = dst;
	}
	for (uint32 bm = dm->dim_mask; bm != 0; bm &= bm - 1)
	{
		const int	d = __builtin_ctz(bm);
		UnDictDim  *dd = &dm->dims[d];
		bool		has_multi = false;

		if (dd->dim_1key)
		{
			for (uint32 i = 0; i < m; i++)
			{
				const uint32 code = dm->codes_out[i];

				dd->match_buf[i] = dd->dim_row[code];
				has_multi |= dd->dim_multi[code] != 0;
			}
		}
		else
			has_multi = resolve_2key_matches(u, dm, fact, d, m, dd->match_buf);
		if (has_multi)
		{
			if (!dd->dim_1key && !dm->fact_need[dd->attr_slot])
			{
				const int	as = dd->attr_slot;

				sift_vec_gather(u->em.out[as], u->em.out_valid[as], u->em.out_data[as], &fact[as], u->em.pidx, m);
				sift_vec_gather_nan(u->em.out[as], u->em.out_nan[as], &fact[as], u->em.pidx, m);
			}
			any_multi = true;
		}
		else
		{
			pre_mask |= UINT32_C(1) << d;
			pre_match[d] = dd->match_buf;
		}
	}
	if (any_multi && u->eused[0] && !dm->need_elem0_sv)
	{
		if (elems[0].dict != NULL)
			bind_elem0_dict(u, dm, &elems[0], m, elem0_all_valid);
		else
			gather_elem0_sv(u, dm, m);
	}
	if (pre_mask != 0)
		sift_agg_pipe_run_matched(u->pipe, u->em.out, bs, pre_mask, pre_match);
	else
		sift_agg_pipe_run(u->pipe, u->em.out, bs);
	return true;
}
