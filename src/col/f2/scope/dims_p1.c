/*
 * col/f2/scope/dims_p1.c - Phase 1 scope dimension and rollup inference for fused builds
 * (build_fused.c), sharing ranking, canonical dictionary, and cell-budget finalization with dims.c.
 */
/* check-memory: allow-allocs bounded by build dictionary memory budget */
#include "postgres.h"

#include "mb/pg_wchar.h"
#include "storage/buffile.h"
#include "storage/fileset.h"
#include "utils/memutils.h"

#include "col/api/predicate.h"
#include "col/f2/build/p1_summary.h"
#include "col/f2/f2.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/dims_int.h"

StaticAssertDecl(SIFT_P1_INT_CARD_CAP == SIFT_F2S_DIM_MAX_CARD,
				 "Phase 1 integer cardinality cap matches scope dim max cardinality");

typedef struct RollupCand
{
	uint8		a;
	uint8		b;
	uint32		prod;
	int			score;
} RollupCand;

static int
str_item_lex(const void *a, const void *b)
{
	const SiftDimStrItem *x = a, *y = b;
	const uint32 n = Min(x->len, y->len);
	const int	c = n > 0 ? memcmp(x->s, y->s, n) : 0;

	return c != 0 ? c : (x->len > y->len) - (x->len < y->len);
}

static int
str_item_freq_desc(const void *a, const void *b)
{
	const SiftDimStrItem *x = a, *y = b;

	return x->freq != y->freq ? (x->freq > y->freq ? -1 : 1) : str_item_lex(a, b);
}

static int
dim_cand_cmp(const void *a, const void *b)
{
	const SiftDimCand *x = a, *y = b;

	if (x->card != y->card)
		return x->card < y->card ? -1 : 1;
	return x->desc.kind != y->desc.kind ? (x->desc.kind < y->desc.kind ? -1 : 1)
		: (x->desc.leaf > y->desc.leaf) - (x->desc.leaf < y->desc.leaf);
}

static int
rollup_cand_cmp(const void *a, const void *b)
{
	const RollupCand *x = a, *y = b;

	if (x->score != y->score)
		return x->score > y->score ? -1 : 1;
	if (x->prod != y->prod)
		return x->prod < y->prod ? -1 : 1;
	return x->a != y->a ? (x->a < y->a ? -1 : 1) : (x->b > y->b) - (x->b < y->b);
}

static int
rollup_pair_score(uint8 ka, uint8 kb)
{
	if ((ka == SIFT_SDIM_INT && kb == SIFT_SDIM_ARR_FLAGS) || (kb == SIFT_SDIM_INT && ka == SIFT_SDIM_ARR_FLAGS))
		return 400;
	if ((ka == SIFT_SDIM_INT && kb == SIFT_SDIM_DICT) || (kb == SIFT_SDIM_INT && ka == SIFT_SDIM_DICT))
		return 300;
	if ((ka == SIFT_SDIM_INT && kb == SIFT_SDIM_KEY_EXISTS) || (kb == SIFT_SDIM_INT && ka == SIFT_SDIM_KEY_EXISTS))
		return 200;
	return ((ka == SIFT_SDIM_DICT && kb == SIFT_SDIM_ARR_FLAGS) || (kb == SIFT_SDIM_DICT && ka == SIFT_SDIM_ARR_FLAGS)) ? 150 : 100;
}

SiftDimCand
sift_f2s_dim_build_arr_flags(int leaf, SiftDimStrItem *items, uint32 nitems)
{
	SiftDimCand dc = {.desc = {.leaf = (int16) leaf,.kind = SIFT_SDIM_ARR_FLAGS}};
	const uint32 nf = Min(nitems, 3);

	qsort(items, nitems, sizeof(*items), str_item_freq_desc);
	dc.nflags = dc.desc.nflag_codes = (uint8) nf;
	dc.card = UINT32_C(1) << nf;
	for (uint32 b = 0; b < nf; b++)
	{
		memcpy(dc.flag_str[b], items[b].s, items[b].len + 1);
		dc.flag_len[b] = items[b].len;
	}
	return dc;
}

SiftDimCand
sift_f2s_dim_build_dict_cand(int leaf, const SiftDimStrItem *items, uint32 nitems)
{
	SiftDimCand dc = {.desc = {.leaf = (int16) leaf,.kind = SIFT_SDIM_DICT},.card = nitems + 1,.ndict = nitems};

	if (nitems > 0)
		dc.dict = memcpy(palloc(nitems * sizeof(*items)), items, nitems * sizeof(*items));
	return dc;
}

Size
sift_f2s_dim_dict_budget(const SiftF2ScopeCfg *cfg)
{
	if (cfg == NULL)
		return SIFT_F2S_DIM_DICT_MEM_MAX;
	return (Size) Max(Min(sift_f2s_build_mem(cfg) / 16, SIFT_F2S_DIM_DICT_MEM_MAX),
					  (uint64) SIFT_F2S_DIM_DICT_MEM_MIN);
}

void
sift_f2s_dim_vec_init(SiftDimStrVec *v, uint32 max_items, Size max_bytes)
{
	memset(v, 0, sizeof(*v));
	v->max_items = max_items;
	v->max_bytes = max_bytes;
}

bool
sift_f2s_dim_vec_add(SiftCDict *seen, SiftDimStrVec *v, const char *s, uint32 len, uint64 freq, bool allow_overflow)
{
	int64		c = -1;

	if (len > SIFT_F2S_DIM_STR_MAX)
		return allow_overflow;
	if (seen != NULL)
		c = sift_cdict_find(seen, s, len);
	for (uint32 i = 0; seen == NULL && c < 0 && i < v->n; i++)
		if (v->items[i].len == len && (len == 0 || memcmp(v->items[i].s, s, len) == 0))
			c = i;
	if (c >= 0)
	{
		v->items[c].freq += freq;
		return true;
	}
	if (v->n >= v->max_items || (v->max_bytes > 0 && v->bytes + len + 1 > v->max_bytes) ||
		(len > 0 && pg_encoding_verifymbstr(PG_UTF8, s, (int) len) != (int) len))
		return allow_overflow;
	if (v->n == v->cap)
	{
		const uint32 next = v->cap == 0 ? Min(32, v->max_items) : Min(v->cap * 2, v->max_items);

		v->items = v->items == NULL ? palloc(next * sizeof(*v->items)) : repalloc(v->items, next * sizeof(*v->items));
		v->cap = next;
	}
	if (seen != NULL)
		(void) sift_cdict_intern(seen, s, len);
	v->items[v->n].s = palloc(len + 1);
	if (len > 0)
		memcpy(v->items[v->n].s, s, len);
	v->items[v->n].s[len] = '\0';
	v->items[v->n].len = len;
	v->items[v->n].freq = freq;
	v->bytes += len + 1;
	v->n++;
	return true;
}

void
sift_f2s_dim_plan_pack(const SiftScopeDimPlan *plan, uint32 *lens_out, char *data_out)
{
	Size		off = 0;

	for (uint32 k = 0; k < plan->ndict; k++)
	{
		lens_out[k] = plan->dict_len[k];
		if (plan->dict_len[k] > 0)
			memcpy(data_out + off, plan->dict_str[k], plan->dict_len[k]);
		off += plan->dict_len[k];
	}
}

void
sift_f2s_dim_plan_unpack(uint32 n, const uint32 *lens, char *data, SiftScopeDimPlan *plan)
{
	plan->ndict = n;
	plan->dict_str = n > 0 ? palloc(n * sizeof(char *)) : NULL;
	plan->dict_len = n > 0 ? palloc(n * sizeof(uint32)) : NULL;
	for (uint32 k = 0, off = 0; k < n; off += lens[k++])
	{
		plan->dict_len[k] = lens[k];
		plan->dict_str[k] = data + off;
	}
}

void
sift_f2s_dim_plan_write_fs(FileSet *fs, const char *name, const SiftScopeDimPlan *plan)
{
	BufFile    *f = BufFileCreateFileSet(fs, name);

	BufFileWrite(f, plan->dict_len, sizeof(uint32) * plan->ndict);
	for (uint32 k = 0; k < plan->ndict; k++)
		if (plan->dict_len[k] > 0)
			BufFileWrite(f, plan->dict_str[k], plan->dict_len[k]);
	BufFileClose(f);
}

void
sift_f2s_dim_plan_read_fs(FileSet *fs, const char *name, uint32 n, Size dbytes, SiftScopeDimPlan *plan)
{
	BufFile    *f = BufFileOpenFileSet(fs, name, O_RDONLY, false);
	uint32	   *lens = palloc(sizeof(uint32) * n);
	char	   *data = palloc(Max(dbytes, 1));

	BufFileReadExact(f, lens, sizeof(uint32) * n);
	if (dbytes > 0)
		BufFileReadExact(f, data, dbytes);
	BufFileClose(f);
	sift_f2s_dim_plan_unpack(n, lens, data, plan);
	pfree(lens);
}

static bool
shared_dict(SiftDimCand *cands, uint32 ncands, SiftDimStrVec *all_dict)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift scope shared dict", ALLOCSET_SMALL_SIZES);
	SiftCDict  *seen = sift_cdict_create(cx);
	bool		ok = true;

	for (uint32 d = 0; d < ncands && ok; d++)
	{
		if (cands[d].desc.kind == SIFT_SDIM_DICT)
			for (uint32 k = 0; k < cands[d].ndict && ok; k++)
				ok = sift_f2s_dim_vec_add(seen, all_dict, cands[d].dict[k].s, cands[d].dict[k].len, 1, false);
		else if (cands[d].desc.kind == SIFT_SDIM_ARR_FLAGS)
			for (uint8 b = 0; b < cands[d].nflags && ok; b++)
				ok = sift_f2s_dim_vec_add(seen, all_dict, cands[d].flag_str[b], cands[d].flag_len[b], 1, false);
	}
	MemoryContextDelete(cx);
	return ok;
}

bool
sift_f2s_dims_finalize(SiftDimCand *raw, uint32 nraw, SiftF2ScopeCfg *cfg, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan)
{
	SiftDimCand cands[SIFT_SCOPE_DIMS_CAP];
	uint32		ncands = 0,
				total_cells = 0;
	SiftDimStrVec all_dict;
	RollupCand	rcands[SIFT_SCOPE_DIMS_CAP * SIFT_SCOPE_DIMS_CAP];
	uint32		nrcands = 0;

	/* Prefer lowest-cardinality dims first within the per-cube dim cell budget */
	if (!cfg->explicit_dims && nraw > 1)
		qsort(raw, nraw, sizeof(*raw), dim_cand_cmp);
	for (uint32 i = 0; i < nraw && ncands < SIFT_SCOPE_DIMS_CAP; i++)
		if (raw[i].desc.wide_dict || total_cells + raw[i].card <= SIFT_F2S_DIM_CELL_BUDGET)
		{
			cands[ncands++] = raw[i];
			if (!raw[i].desc.wide_dict)
				total_cells += raw[i].card;
		}

	/* Collect strings for selected dims bounded by the build dictionary memory budget */
	sift_f2s_dim_vec_init(&all_dict, SIFT_SCOPE_DIMS_CAP * SIFT_SCOPE_DIM_GROUPS, sift_f2s_dim_dict_budget(cfg));
	if (!shared_dict(cands, ncands, &all_dict))
	{
		if (all_dict.items != NULL)
			pfree(all_dict.items);
		return false;
	}

	/* Build deterministic sorted canonical dictionary */
	if (all_dict.n > 0)
	{
		qsort(all_dict.items, all_dict.n, sizeof(*all_dict.items), str_item_lex);
		plan->dict_str = palloc(all_dict.n * sizeof(char *));
		plan->dict_len = palloc(all_dict.n * sizeof(uint32));
		plan->ndict = 0;
		for (uint32 k = 0; k < all_dict.n; k++)
		{
			if (plan->ndict > 0 && plan->dict_len[plan->ndict - 1] == all_dict.items[k].len &&
				memcmp(plan->dict_str[plan->ndict - 1], all_dict.items[k].s, all_dict.items[k].len) == 0)
				continue;
			plan->dict_str[plan->ndict] = all_dict.items[k].s;
			plan->dict_len[plan->ndict] = all_dict.items[k].len;
			plan->ndict++;
		}
	}
	if (all_dict.items != NULL)
		pfree(all_dict.items);

	/* Finalize dim descriptors & resolve ARR_FLAGS canonical codes */
	cfg->shape.ndims = (uint16) ncands;
	for (uint32 d = 0; d < ncands; d++)
	{
		if (cands[d].desc.kind == SIFT_SDIM_ARR_FLAGS)
			for (uint8 b = 0; b < cands[d].nflags; b++)
			{
				const int64 code = sift_f2s_plan_dict_find(plan, cands[d].flag_str[b], cands[d].flag_len[b]);

				SIFT_INVARIANT(code >= 0, "scope dims: flag string missing from canonical dict");
				cands[d].desc.flag_codes[b] = (uint32) code;
			}
		cfg->dim_leaf[d] = cands[d].desc.leaf;
		cfg->dim_desc[d] = cands[d].desc;
		spec->dim_desc[d] = cands[d].desc;
	}

	/* Select up to SIFT_F2S_AUTO_ROLLUPS_CAP pairs within the cumulative cell budget */
	for (uint32 a = 0; a < ncands; a++)
		for (uint32 b = a + 1; b < ncands; b++)
		{
			const uint64 prod = (uint64) cands[a].card * cands[b].card;

			if (!cands[a].desc.wide_dict && !cands[b].desc.wide_dict && prod <= SIFT_F2S_ROLLUP_MAX_PROD)
				rcands[nrcands++] = (RollupCand) {.a = (uint8) a,.b = (uint8) b,.prod = (uint32) prod,.score = rollup_pair_score(cands[a].desc.kind, cands[b].desc.kind)};
		}
	if (nrcands > 0)
	{
		uint32		nr = 0;

		qsort(rcands, nrcands, sizeof(*rcands), rollup_cand_cmp);
		for (uint32 r = 0; r < nrcands && nr < SIFT_F2S_AUTO_ROLLUPS_CAP; r++)
			if (total_cells + rcands[r].prod <= SIFT_F2S_CUBE_CELL_BUDGET)
			{
				cfg->shape.rollup[nr++] = (SiftScopeRollupDef) {.nd = 2,.dim = {rcands[r].a, rcands[r].b, 0}};
				total_cells += rcands[r].prod;
			}
		cfg->shape.nrollups = (uint8) nr;
	}
	cfg->shape.dim_bins = sift_mm_any(cfg->shape.bin_meas) && (cfg->shape.ndims > 0 || cfg->shape.nrollups > 0);
	sift_f2s_spec_shape(spec, cfg);
	return true;
}

static bool
key_order_leaf(const SiftF2Store *store, int leaf)
{
	for (int k = 0; k < store->nkey; k++)
		if (store->key_cols[k] == leaf)
			return true;
	return false;
}

static bool
int_dim_card_p1(const SiftBuildSharedCodecs *codecs, int leaf, uint32 *card_out)
{
	const SiftP1ScopeCol *sc = &codecs->scope_cols[leaf];
	const uint64 nrows = codecs->total_rows;
	const uint64 nonnull = Min(codecs->non_null[leaf], nrows);
	const uint64 nnull = nrows - nonnull;

	if (nrows == 0 || nonnull == 0)
		return false;
	if (sc->has_int_range && sc->int_max >= sc->int_min &&
		(uint64) sc->int_max - (uint64) sc->int_min < SIFT_F2S_DIM_MAX_CARD)
	{
		*card_out = (uint32) ((uint64) sc->int_max - (uint64) sc->int_min + 1) + (nnull > 0 ? 1 : 0);
		return true;
	}
	if (!sc->int_overflow && sc->int_ndist > 0 && !(nonnull >= 32 && (uint64) sc->int_ndist * 4 > nonnull))
	{
		*card_out = (uint32) sc->int_ndist + (nnull > 0 ? 1 : 0);
		return true;
	}
	return false;
}

static bool
str_dim_collect_p1(const SiftP1ScopeCol *sc, SiftDimStrVec *vec)
{
	if (sc->dict_overflow || sc->dict_n == 0 || sc->dict_n > vec->max_items)
		return false;
	for (uint32 k = 0; k < sc->dict_n; k++)
		if (!sift_f2s_dim_vec_add(NULL, vec, sc->dict_str[k], sc->dict_len[k], sc->dict_freq[k], false))
			return false;
	return vec->n > 0;
}

static bool
flag_better(const char *sa, uint32 la, uint64 fa, const char *sb, uint32 lb, uint64 fb)
{
	const uint32 n = Min(la, lb);
	int			c;

	if (fa != fb)
		return fa > fb;
	c = n > 0 ? memcmp(sa, sb, n) : 0;
	return c != 0 ? c < 0 : la < lb;
}

static uint32
arr_flags_top3_p1(const SiftP1ScopeCol *sc, SiftDimStrItem top[3])
{
	const char *best_s[3] = {NULL, NULL, NULL};
	uint32		best_l[3] = {0, 0, 0};
	uint64		best_f[3] = {0, 0, 0};
	uint32		ntop = 0;

	for (uint32 k = 0; k < sc->dict_n; k++)
	{
		const char *s = sc->dict_str[k];
		const uint32 len = sc->dict_len[k];
		const uint64 freq = sc->dict_freq[k];
		uint32		pos = 0;

		if (freq == 0 || len > SIFT_F2S_DIM_STR_MAX ||
			(len > 0 && pg_encoding_verifymbstr(PG_UTF8, s, (int) len) != (int) len))
			continue;
		while (pos < ntop && !flag_better(s, len, freq, best_s[pos], best_l[pos], best_f[pos]))
			pos++;
		if (pos >= 3)
			continue;
		if (ntop < 3)
			ntop++;
		for (uint32 j = ntop - 1; j > pos; j--)
		{
			best_s[j] = best_s[j - 1];
			best_l[j] = best_l[j - 1];
			best_f[j] = best_f[j - 1];
		}
		best_s[pos] = s;
		best_l[pos] = len;
		best_f[pos] = freq;
	}
	for (uint32 i = 0; i < ntop; i++)
	{
		top[i].s = palloc(best_l[i] + 1);
		if (best_l[i] > 0)
			memcpy(top[i].s, best_s[i], best_l[i]);
		top[i].s[best_l[i]] = '\0';
		top[i].len = best_l[i];
		top[i].freq = best_f[i];
	}
	return ntop;
}

static void
add_p1_cand(SiftDimCand *raw, uint32 *nraw, SiftDimCand dc)
{
	if (*nraw < SIFT_DIM_RAW_CAP)
		raw[(*nraw)++] = dc;
}

bool
sift_f2s_dims_from_p1(const SiftF2Store *store, const SiftBuildSharedCodecs *codecs,
					  SiftF2ScopeCfg *cfg, int excl_leaf, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan)
{
	SiftDimCand raw[SIFT_DIM_RAW_CAP];
	uint32		nraw = 0;
	int			deferred_kex[SIFT_DIM_RAW_CAP];
	int			ndef_kex = 0;

	memset(plan, 0, sizeof(*plan));
	cfg->shape.ndims = 0;
	cfg->shape.nrollups = 0;
	memset(cfg->shape.rollup, 0, sizeof(cfg->shape.rollup));
	memset(cfg->dim_desc, 0, sizeof(cfg->dim_desc));
	memset(spec->dim_desc, 0, sizeof(spec->dim_desc));
	if (cfg->explicit_dims || codecs == NULL || codecs->scope_cols == NULL || codecs->ncols != store->ncols)
		return false;
	if (codecs->total_rows == 0)
	{
		sift_f2s_spec_shape(spec, cfg);
		return true;
	}
	for (int i = 0; i < store->ncols && nraw < SIFT_DIM_RAW_CAP; i++)
	{
		const SiftColDef *d = &store->schema->cols[i];
		const SiftP1ScopeCol *sc = &codecs->scope_cols[i];
		const bool	is_jkey = d->parent < 0 && d->kind == SIFT_COLK_SCALAR && d->path[0] != '\0' &&
			store->spec.key_leaf != NULL && store->spec.key_leaf[i];

		if (i == cfg->member_leaf || i == cfg->time_leaf || i == excl_leaf || key_order_leaf(store, i) ||
			!sift_f2s_kept(store, cfg->spec, i) || (d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE | SIFT_COLD_LOSSY)) ||
			d->lanes > 1 || d->lane != 0 || sift_col_def_is_present(d))
			continue;

		/* 1. Plain BOOL */
		if (sift_f2s_plain_leaf(d) && d->type == SIFT_COLT_BOOL)
		{
			add_p1_cand(raw, &nraw, (SiftDimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_INT},.card = 3});
			continue;
		}
		/* 2. Low-cardinality plain INT2/INT4/INT8 */
		if (sift_f2s_plain_leaf(d) && d->store == SIFT_COLS_INT &&
			(d->type == SIFT_COLT_INT2 || d->type == SIFT_COLT_INT4 || d->type == SIFT_COLT_INT8))
		{
			uint32		card = 0;

			if (int_dim_card_p1(codecs, i, &card))
				add_p1_cand(raw, &nraw, (SiftDimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_INT},.card = card});
			continue;
		}
		/* 3. Plain TEXT or top-level shredded JSONB scalar TEXT */
		if (d->parent < 0 && d->kind == SIFT_COLK_SCALAR && d->store == SIFT_COLS_STR && d->type == SIFT_COLT_TEXT)
		{
			SiftDimStrVec vec;
			const bool	exact = d->path[0] == '\0' ? true : !sc->has_exc;
			const bool	sel_kex = is_jkey && sc->any_key_present && sc->any_key_absent;

			sift_f2s_dim_vec_init(&vec, SIFT_F2S_DIM_MAX_CARD, 0);
			if (exact && str_dim_collect_p1(sc, &vec) && (!is_jkey || vec.n >= 2 || !sel_kex))
			{
				add_p1_cand(raw, &nraw, sift_f2s_dim_build_dict_cand(i, vec.items, vec.n));
				if (sel_kex && ndef_kex < SIFT_DIM_RAW_CAP)
					deferred_kex[ndef_kex++] = i;
			}
			else if (sel_kex)
				add_p1_cand(raw, &nraw, (SiftDimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_KEY_EXISTS},.card = 2});
			if (vec.items != NULL)
				pfree(vec.items);
			continue;
		}
		/* 4. Non-text top-level JSONB key leaf: selective key existence */
		if (is_jkey && sc->any_key_present && sc->any_key_absent)
		{
			add_p1_cand(raw, &nraw, (SiftDimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_KEY_EXISTS},.card = 2});
			continue;
		}
		/* 5. Shredded JSONB array-of-objects child TEXT leaf -> 3-bit ARR_FLAGS */
		if (d->parent >= 0 && store->schema->cols[d->parent].kind == SIFT_COLK_GROUP &&
			d->kind == SIFT_COLK_SCALAR && d->store == SIFT_COLS_STR && d->type == SIFT_COLT_TEXT &&
			!sift_f2_def_map_key(d) && !codecs->scope_cols[d->parent].has_exc && !sc->has_exc)
		{
			SiftDimStrItem top[3];
			uint32		ntop = arr_flags_top3_p1(sc, top);

			if (ntop > 0)
				add_p1_cand(raw, &nraw, sift_f2s_dim_build_arr_flags(i, top, ntop));
		}
	}
	for (int k = 0; k < ndef_kex && nraw < SIFT_DIM_RAW_CAP; k++)
		add_p1_cand(raw, &nraw, (SiftDimCand) {.desc = {.leaf = (int16) deferred_kex[k],.kind = SIFT_SDIM_KEY_EXISTS},.card = 2});
	return sift_f2s_dims_finalize(raw, nraw, cfg, spec, plan);
}

bool
sift_f2s_dims_hold(SiftF2ScopeParts *p, const SiftF2ScopeCfg *cfg, const SiftScopeBuildSpec *spec)
{
	const SiftF2Store *store = p->store;

	for (uint16 d = 0; d < spec->shape.ndims; d++)
	{
		const SiftScopeDimDesc *desc = &spec->dim_desc[d];
		const SiftColDef *col;

		if (desc->leaf < 0 || desc->leaf >= store->ncols ||
			desc->leaf == cfg->member_leaf || desc->leaf == cfg->time_leaf || desc->leaf == p->excl_leaf)
			return false;
		col = &store->schema->cols[desc->leaf];
		switch ((SiftScopeDimKind) desc->kind)
		{
			case SIFT_SDIM_INT:
				if (!sift_f2s_leaf_direct(p, desc->leaf))
					return false;
				break;
			case SIFT_SDIM_DICT:
				if (col->path[0] == '\0' ? !sift_f2s_leaf_direct(p, desc->leaf) : !sift_f2s_dim_leaf_exact_all(p, desc->leaf))
					return false;
				break;
			case SIFT_SDIM_KEY_EXISTS:
				if (!sift_f2s_dim_key_exists_selective(p, desc->leaf))
					return false;
				break;
			case SIFT_SDIM_ARR_FLAGS:
				if (col->parent < 0 || !sift_f2s_dim_leaf_exact_all(p, col->parent) || !sift_f2s_dim_leaf_exact_all(p, desc->leaf))
					return false;
				break;
		}
	}
	return true;
}

void
sift_f2s_dims_layout(const SiftF2Store *store, const SiftScopeMeta *meta, SiftF2ScopeLayout *out)
{
	out->ndims = 0;
	out->nrollups = 0;
	if (meta->ndims_meta == 0)
		return;
	for (uint16 d = 0; d < meta->ndims_meta && d < SIFT_SCOPE_LAYOUT_DIMS; d++)
	{
		const SiftScopeDimDesc *desc = &meta->dim_desc[d];
		const SiftColDef *col;
		SiftScopeLayoutDim *ld = &out->dims[d];

		if (desc->leaf < 0 || desc->leaf >= store->ncols)
		{
			out->ndims = 0;
			return;
		}
		col = &store->schema->cols[desc->leaf];
		memset(ld, 0, sizeof(*ld));
		ld->col = col->attno;
		ld->path = col->path[0] != '\0' || col->parent >= 0 ? desc->leaf + 1 : 0;
		ld->kind = desc->kind;
		for (uint8 b = 0; desc->kind == SIFT_SDIM_ARR_FLAGS && b < Min(desc->nflag_codes, SIFT_SCOPE_LAYOUT_FLAGS); b++)
		{
			char	   *owned = NULL;
			uint32		len = 0;
			const char *str = sift_scope_dict_get(meta, desc->flag_codes[b], &len, &owned);

			ld->nflags = b + 1;
			if (str != NULL && len < SIFT_SCOPE_LAYOUT_FLAG_LEN)
				memcpy(ld->flags[b], str, len), ld->flags[b][len] = '\0';
			if (owned != NULL)
				pfree(owned);
		}
	}
	out->ndims = Min(meta->ndims_meta, SIFT_SCOPE_LAYOUT_DIMS);
	out->nrollups = Min(meta->nrollups_meta, SIFT_SCOPE_LAYOUT_ROLLUPS);
	for (int r = 0; r < out->nrollups; r++)
	{
		out->rollups[r].nd = meta->rollup_def[r].nd;
		memcpy(out->rollups[r].dim, meta->rollup_def[r].dim, sizeof(out->rollups[r].dim));
	}
}
