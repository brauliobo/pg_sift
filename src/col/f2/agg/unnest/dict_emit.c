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
	{
		const int64 gran = sift_f2_pull_stats(u->pull)->granules_read;

		if (gran != dm->last_gran || dm->dict != dm->last_dict)
		{
			udm_prepare_granule(u, dm, dm->dict);
			dm->last_gran = gran;
			dm->last_dict = dm->dict;
		}
	}
}

void
sift_f2_unnest_dict_materialize_str(const SiftF2ElemStream *es, SiftVec *ev, MemoryContext cx)
{
	const SiftGranuleDict *dict = es->child_dict[0];
	const uint32 *codes = (const uint32 *) es->child_data[0];
	const uint64 *valid0 = es->child_valid[0];
	const uint32 n = es->n_elems;
	SiftStrView *dict_sv;
	SiftStrView *out;

	if (ev->type != SVEC_DICT32 || dict == NULL)
		return;
	dict_sv = MemoryContextAllocAligned(cx, Max(dict->n, 1) * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	for (uint32 c = 0; c < dict->n; c++)
		dict_sv[c] = sift_vstr_make(dict->bytes + dict->off[c], dict->off[c + 1] - dict->off[c]);
	out = MemoryContextAllocAligned(cx, Max((Size) n * sizeof(SiftStrView), 1) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	for (uint32 e = 0; e < n; e++)
		if (udm_bit_at(valid0, e))
			out[e] = dict_sv[codes[e]];
	ev->type = SVEC_STRVIEW;
	ev->data = out;
	ev->dict = NULL;
}

const uint64 *
sift_f2_unnest_dict_elem_keep(UnRun *u, const SiftF2ExtBatch *b, const SiftVec *ev)
{
	UnDictMap  *dm = u->dict_map;
	const SiftF2ElemStream *es = b->elem;
	const SiftGranuleDict *dict;
	const uint32 *codes;
	const uint64 *valid0;
	const int64 gran = sift_f2_pull_stats(u->pull)->granules_read;
	const uint32 words = (es->n_elems + 63) / 64 + 1;

	if (dm == NULL || u->eev == NULL || es->child_type[0] != SVEC_DICT32 || es->child_dict[0] == NULL ||
		sift_agg_elem_eval_cols(u->eev) != 1)
		return NULL;
	dict = es->child_dict[0];
	codes = (const uint32 *) es->child_data[0];
	valid0 = es->child_valid[0];
	if (gran != dm->keep_gran || dict != dm->last_dict || dm->dict_keep == NULL)
	{
		const uint32 nent = dict->n + 1;
		SiftStrView *sv = MemoryContextAllocAligned(u->bcx, Max((Size) nent * sizeof(SiftStrView), 1) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
		uint64	   *sv_valid = MemoryContextAllocZero(u->bcx, ((nent + 63) / 64 + 1) * sizeof(uint64));
		SiftVec		dv = {.type = SVEC_STRVIEW,.data = sv,.valid = sv_valid,.len = (uint16) Min(nent, UINT16_MAX),.all_valid = false,.dense = true};
		MemoryContext old = MemoryContextSwitchTo(dm->gcx);

		if (gran != dm->last_gran || dict != dm->last_dict)
		{
			udm_prepare_granule(u, dm, dict);
			dm->last_gran = gran;
			dm->last_dict = dict;
		}
		dm->dict_keep = MemoryContextAllocZero(dm->gcx, ((nent + 63) / 64 + 1) * sizeof(uint64));
		MemoryContextSwitchTo(old);
		for (uint32 c = 0; c < dict->n; c++)
		{
			sv[c] = dm->dict_sv[c];
			sv_valid[c >> 6] |= UINT64CONST(1) << (c & 63);
		}
		sift_agg_elem_eval(u->eev, &dv, 0, nent, NULL, dm->dict_keep);
		dm->keep_gran = gran;
	}
	if (words > dm->batch_keep_cap)
	{
		dm->batch_keep = MemoryContextAllocZero(dm->cx, words * sizeof(uint64));
		dm->batch_keep_cap = words;
	}
	else
		memset(dm->batch_keep, 0, words * sizeof(uint64));
	for (uint32 e = 0; e < es->n_elems; e++)
	{
		const uint32 code = udm_bit_at(valid0, e) ? codes[e] : dict->n;

		if ((dm->dict_keep[code >> 6] >> (code & 63)) & 1)
			dm->batch_keep[e >> 6] |= UINT64CONST(1) << (e & 63);
	}
	return dm->batch_keep;
}

static uint32
resolve_todo(UnRun *u, UnDictMap *dm, uint32 m)
{
	const uint32 n = dm->dict->n;
	uint32		ntodo = 0;

	for (uint32 i = 0; i < m; i++)
	{
		const uint32 e = u->eidx[i];
		const uint32 code = (e != SIFT_GATHER_NONE && udm_bit_at(dm->valid0, e)) ? dm->codes[e] : n;

		dm->codes_out[i] = code;
		if (!dm->seen[code])
		{
			dm->seen[code] = 1;
			dm->todo[ntodo++] = code;
		}
	}
	if (ntodo == 0)
		return 0;
	for (int k = 0; k < u->spec->nderive; k++)
		if (dm->drv[k].active)
			udm_eval_expr_on_todo(dm->gcx, dm->drv[k].pg, dm->drv[k].vtype, dm->drv[k].typlen, dm->drv[k].typbyval,
								  dm->dict_sv, n, dm->todo, ntodo, dm->drv[k].data, dm->drv[k].valid, &u->pgout[k]);
	if (dm->dim_active)
	{
		if (dm->dim_kexpr != NULL)
			udm_eval_expr_on_todo(dm->gcx, dm->dim_kexpr, dm->dim_ktype, dm->dim_ktyplen, dm->dim_ktypbyval,
								  dm->dict_sv, n, dm->todo, ntodo, dm->kexpr_data, dm->kexpr_valid, &dm->dim_kout);
		if (dm->dim_1key)
			udm_probe_1key_todo(u, dm, dm->todo, ntodo);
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
	SiftStrView *dst = (SiftStrView *) u->out_data[slot0];
	uint64	   *valid = u->out_valid[slot0];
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
	*u->out[slot0] = (SiftVec) {.data = dst,.valid = valid,.len = (uint16) m,.all_valid = all_valid,.dense = true,.type = SVEC_STRVIEW};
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

static bool
resolve_2key_matches(UnRun *u, UnDictMap *dm, uint32 m, uint32 *match_out)
{
	const SiftStarDim *dim = u->pipe->dim[0];
	const SiftVec *av = u->out[dm->attr_slot];
	const uint32 n = dm->dict->n;
	uint16		miss_idx[SIFT_VEC_LEN];
	int64		miss_attr[SIFT_VEC_LEN];
	uint32		miss_code[SIFT_VEC_LEN];
	uint32		miss_slot[SIFT_VEC_LEN];
	uint32		nmiss = 0;
	bool		has_multi = false;

	Assert(m <= SIFT_VEC_LEN);
	for (uint32 i = 0; i < m; i++)
	{
		const uint32 code = dm->codes_out[i];
		const bool	a_ok = av->all_valid || ((av->valid[i >> 6] >> (i & 63)) & 1);
		const bool	e_ok = dm->dim_kexpr != NULL ? (((dm->kexpr_valid[code >> 6] >> (code & 63)) & 1) != 0) : (code < n);
		int64		aval;
		uint32		slot;

		if (!a_ok || !e_ok)
		{
			match_out[i] = 0;
			continue;
		}
		aval = attr_int_at(av, i);
		slot = (uint32) (mix64((uint64) aval) ^ mix64(code)) & UDM_PAIR_HT_MASK;
		for (;;)
		{
			const UnDictPairSlot *ent = &dm->pair_ht[slot];

			if (!ent->used)
			{
				Assert(nmiss < SIFT_VEC_LEN);
				miss_idx[nmiss] = (uint16) i;
				miss_attr[nmiss] = aval;
				miss_code[nmiss] = code;
				miss_slot[nmiss++] = slot;
				break;
			}
			if (ent->attr_val == (uint64) aval && ent->dict_code == code)
			{
				match_out[i] = ent->dim_row;
				has_multi |= ent->multi != 0;
				break;
			}
			slot = (slot + 1) & UDM_PAIR_HT_MASK;
			if (dm->pair_used >= UDM_PAIR_HT_MAXLOAD)
			{
				Assert(nmiss < SIFT_VEC_LEN);
				miss_idx[nmiss] = (uint16) i;
				miss_attr[nmiss] = aval;
				miss_code[nmiss] = code;
				miss_slot[nmiss++] = UDM_PAIR_HT_CAP;
				break;
			}
		}
	}
	if (nmiss > 0)
	{
		int64		ma[SIFT_VEC_LEN] pg_attribute_aligned(SIFT_VEC_ALIGN);
		SiftStrView ms[SIFT_VEC_LEN] pg_attribute_aligned(SIFT_VEC_ALIGN);
		char		mk[SIFT_VEC_LEN * 32 + SIFT_VEC_PAD] pg_attribute_aligned(SIFT_VEC_ALIGN);
		uint64		active[SIFT_VEC_WORDS];
		uint32		mmatch[SIFT_VEC_LEN];
		SiftVec		va = {.type = SVEC_I64,.data = ma,.len = (uint16) nmiss,.all_valid = true,.dense = true};
		SiftVec		ve;
		SiftStarProbe pr = {.n = (uint16) nmiss,.active = active};

		memset(active, 0, sizeof(active));
		for (uint32 j = 0; j < nmiss; j++)
		{
			active[j >> 6] |= UINT64CONST(1) << (j & 63);
			ma[j] = miss_attr[j];
			if (dm->dim_kexpr == NULL)
				ms[j] = dm->dict_sv[miss_code[j]];
			else
			{
				void	   *dst = dm->dim_ktype == SVEC_STRVIEW ? (void *) ms : (void *) mk;

				memcpy((char *) dst + (size_t) j * dm->dim_kwidth, (const char *) dm->kexpr_data + (size_t) miss_code[j] * dm->dim_kwidth, dm->dim_kwidth);
			}
		}
		if (dm->dim_kexpr == NULL)
			ve = (SiftVec) {.type = SVEC_STRVIEW,.data = ms,.len = (uint16) nmiss,.all_valid = true,.dense = true};
		else
			ve = (SiftVec) {.type = dm->dim_ktype,.data = dm->dim_ktype == SVEC_STRVIEW ? (void *) ms : (void *) mk,.len = (uint16) nmiss,
				.all_valid = true,.dense = true,.typid = dm->dim_ktype == SVEC_DATUM ? dm->dim_kexpr->restype : InvalidOid,
				.typlen = dm->dim_ktyplen,.typbyval = dm->dim_ktypbyval};
		pr.key[dm->attr_key_idx] = &va;
		pr.key[dm->elem_key_idx] = &ve;
		sift_star_probe(dim, &pr, mmatch);
		for (uint32 j = 0; j < nmiss; j++)
		{
			const uint32 row = mmatch[j];
			const uint8 multi = (!dim->unique_keys && row != 0 && dim->next[row - 1] != 0) ? 1 : 0;

			match_out[miss_idx[j]] = row;
			has_multi |= multi != 0;
			if (miss_slot[j] < UDM_PAIR_HT_CAP && dm->pair_used < UDM_PAIR_HT_MAXLOAD)
			{
				uint32		s = miss_slot[j];

				while (dm->pair_ht[s].used && (dm->pair_ht[s].attr_val != (uint64) miss_attr[j] || dm->pair_ht[s].dict_code != miss_code[j]))
					s = (s + 1) & UDM_PAIR_HT_MASK;
				if (!dm->pair_ht[s].used)
				{
					dm->pair_ht[s] = (UnDictPairSlot) {.attr_val = (uint64) miss_attr[j],.dict_code = miss_code[j],.dim_row = row,.multi = multi,.used = 1};
					dm->pair_used++;
				}
			}
		}
	}
	return has_multi;
}

static void
emit_dim_bypass(UnRun *u, UnDictMap *dm, uint32 m)
{
	SiftAggPipe *p = u->pipe;
	const SiftStarDim *dim = p->dim[0];
	const int	npay = u->x->dim[0].npay;
	const int	pay0 = p->pay_slot[0];

	for (int s = 0; s < p->nfact; s++)
		dm->slot_vec[s] = u->out[s];
	for (int c = 0; c < npay; c++)
	{
		const int	s = pay0 + c;
		SiftVec	   *pv = &dm->pay_vec[c];

		*pv = (SiftVec) {.data = dm->pay_data[c],.valid = dm->pay_valid[c],.len = (uint16) m,.all_valid = false,.dense = true,.type = p->type[s]};
		if (p->type[s] == SVEC_STRVIEW)
			sift_star_gather_str(dim, c, dm->match_buf, (uint16) m, (SiftStrView *) dm->pay_data[c], dm->pay_valid[c]);
		else if (p->type[s] == SVEC_DATUM && dim->shape.pcls[c] == SSC_STR)
			sift_star_gather_datum(dim, c, dm->match_buf, (uint16) m, (uint64 *) dm->pay_data[c], dm->pay_valid[c]);
		else
			sift_star_gather_bits(dim, c, dm->match_buf, (uint16) m, (uint64 *) dm->pay_data[c], dm->pay_valid[c]);
		if (p->type[s] == SVEC_DATUM)
		{
			pv->typid = u->x->dim[0].ptype[c];
			pv->typlen = p->typlen[s];
			pv->typbyval = p->typbyval[s];
		}
		dm->slot_vec[s] = pv;
	}
	if (p->resid != NULL && sift_agg_resid_has(p->resid, SIFT_AGG_RESID_JOIN))
	{
		const SiftVec *rv[SIFT_AGG_RESID_COLS];
		uint16		n_act = 0;

		for (int i = 0; i < u->x->nrcol; i++)
			rv[i] = dm->slot_vec[p->rslot[i]];
		sift_agg_resid_filter(p->resid, SIFT_AGG_RESID_JOIN, rv, &u->obs);
		for (uint32 w = 0; w < (u->obs.n_raw + 63) / 64; w++)
			n_act += (uint16) sift_pc64(u->obs.mask[w]);
		u->obs.n_active = n_act;
		u->obs.all_active = n_act == u->obs.n_raw;
		if (n_act == 0)
			return;
	}
	for (int j = 0; j < dm->njoined; j++)
	{
		UnDictJoinExpr *uj = &dm->joined[j];
		const SiftVec *in[SIFT_AGG_MAX_COLS];

		for (int v = 0; v < uj->nin; v++)
			in[v] = dm->slot_vec[p->rslot[uj->rcol[v]]];
		sift_agg_pgexpr_derive(uj->pg, in, &u->obs, &uj->out);
		dm->slot_vec[p->pay_slot[SIFT_AGG_JOINED_DIM] + j] = &uj->out.vec;
	}
	for (int i = 0; i < u->spec->nkeys; i++)
		dm->keyvec[i] = dm->slot_vec[p->key_slot[i]];
	for (int j = 0; j < sift_agg_spec_nvec(u->spec); j++)
		dm->argvec[j] = p->arg_slot[j] < 0 ? NULL : dm->slot_vec[p->arg_slot[j]];
	if (p->sink != NULL)
		p->sink(p->sink_arg, &u->obs, dm->keyvec, dm->argvec);
	else
		sift_agg_group_update(p->group, &u->obs, dm->keyvec, dm->argvec);
	p->rows_out += u->obs.n_active;
}

bool
sift_f2_unnest_dict_emit_pairs(UnRun *u, const SiftVec *fact, const SiftVec *elems, uint32 m)
{
	UnDictMap  *dm = u->dict_map;
	SiftBatchSel *bs = &u->obs;
	bool		has_multi = false;

	if (dm == NULL || !dm->batch_active || elems == NULL || elems[0].type != SVEC_DICT32)
		return false;
	resolve_todo(u, dm, m);
	for (int i = 0; i < u->ncols; i++)
		sift_vec_gather(u->out[i], u->out_valid[i], u->out_data[i], &fact[i], u->pidx, m);
	if (u->eused[0] && dm->need_elem0_sv)
		gather_elem0_sv(u, dm, m);
	for (int c = 1; c < u->nel; c++)
		if (u->eused[c])
			sift_vec_gather(u->out[u->ncols + c], u->out_valid[u->ncols + c], u->out_data[u->ncols + c], &elems[c], u->eidx, m);
	for (int k = 0; k < u->ntests; k++)
		if (u->flag_used[k])
			sift_vec_gather(u->out[flag_slot(u, k)], u->out_valid[flag_slot(u, k)], u->out_data[flag_slot(u, k)], &u->flagv[k], u->pidx, m);
	memset(bs->mask, 0, sizeof(bs->mask));
	for (uint32 i = 0; i < m; i++)
		bs->mask[i >> 6] |= UINT64CONST(1) << (i & 63);
	bs->n_raw = bs->n_active = (uint16) m;
	bs->all_active = true;
	bs->has_sel = false;
	for (int k = 0; k < u->spec->nderive; k++)
		if (dm->drv[k].active)
		{
			const UnDictDrv *dr = &dm->drv[k];

			gather_dict_vec(&u->outv[dr->slot], u->out_valid[dr->slot], u->out_data[dr->slot], dr->vtype, dr->typlen, dr->typbyval,
							dr->pg->restype, dr->data, dr->valid, dm->codes_out, m);
			u->out[dr->slot] = &u->outv[dr->slot];
		}
	if (dm->any_drv)
	{
		for (int k = 0; k < u->spec->nderive; k++)
			if (!dm->drv[k].active)
			{
				if (u->spec->derive[k].kind == SVD_PG_EXPR)
				{
					const SiftVec *in[SIFT_AGG_MAX_COLS];

					for (int c = 0; c < u->pg[k]->nin; c++)
						in[c] = u->out[u->pgslot[k][c]];
					sift_agg_pgexpr_derive(u->pg[k], in, bs, &u->pgout[k]);
					u->out[u->ncols + u->nel + k] = &u->pgout[k].vec;
				}
				else
					sift_f2_unnest_arith_pairs(u, k, m);
			}
	}
	else if (u->spec->nderive > 0)
		sift_f2_unnest_derive_pairs(u, m);
	if (u->row_slot >= 0)
		sift_f2_unnest_row_numbers(u, m);
	if (!dm->dim_active)
	{
		if (bs->n_active > 0)
			sift_agg_pipe_run(u->pipe, u->out, bs);
		return true;
	}
	if (dm->dim_1key)
	{
		for (uint32 i = 0; i < m; i++)
		{
			const uint32 code = dm->codes_out[i];

			dm->match_buf[i] = dm->dim_row[code];
			has_multi |= dm->dim_multi[code] != 0;
		}
	}
	else
		has_multi = resolve_2key_matches(u, dm, m, dm->match_buf);
	if (has_multi)
	{
		if (u->eused[0] && !dm->need_elem0_sv)
			gather_elem0_sv(u, dm, m);
		if (bs->n_active > 0)
			sift_agg_pipe_run(u->pipe, u->out, bs);
		return true;
	}
	emit_dim_bypass(u, dm, m);
	return true;
}
