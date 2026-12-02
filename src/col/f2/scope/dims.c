/*
 * col/f2/scope/dims.c - low-cardinality scope dimensions (INT, DICT, KEY_EXISTS, ARR_FLAGS)
 * and multi-column rollups: discovery, canonical dictionary seeding, granule/slab decoding,
 * and SiftF2ScopeLayout export.
 */
/* check-memory: allow-allocs bounded to <= SIFT_F2S_DIM_MAX_CARD strings per dim and one granule */
#include "postgres.h"

#include "mb/pg_wchar.h"
#include "utils/memutils.h"

#include "col/f2/f2.h"
#include "col/f2/scope/dims.h"
#include "col/f2/store/jsonb_path.h"
#include "core/cmp.h"
#include "table/f2/tbl.h"

typedef struct StrItem
{
	char	   *s;
	uint32		len;
	uint64		freq;
} StrItem;

typedef struct DimCand
{
	SiftScopeDimDesc desc;
	uint32		card;
	uint8		nflags;
	char		flag_str[3][SIFT_F2S_DIM_STR_MAX + 1];
	uint32		flag_len[3];
} DimCand;

typedef struct RollupCand
{
	uint8		a;
	uint8		b;
	uint32		prod;
	int			score;
} RollupCand;

static bool
key_order_leaf(const SiftF2Store *store, int leaf)
{
	for (int k = 0; k < store->nkey; k++)
		if (store->key_cols[k] == leaf)
			return true;
	return false;
}

static int
str_item_lex(const void *a, const void *b)
{
	const StrItem *x = a, *y = b;
	const uint32 n = Min(x->len, y->len);
	const int	c = n > 0 ? memcmp(x->s, y->s, n) : 0;

	return c != 0 ? c : (x->len > y->len) - (x->len < y->len);
}

static int
str_item_freq_desc(const void *a, const void *b)
{
	const StrItem *x = a, *y = b;

	return x->freq != y->freq ? (x->freq > y->freq ? -1 : 1) : str_item_lex(a, b);
}

static int
dim_cand_cmp(const void *a, const void *b)
{
	const DimCand *x = a, *y = b;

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

static bool
leaf_exact_all(SiftF2ScopeParts *p, int leaf)
{
	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		const int	phys = sift_f2s_slot_phys(p, s, leaf);

		if (phys < 0 || (s->map != NULL && s->map->mode[leaf] != SIFT_CMAP_DIRECT) || !sift_f2s_slot_leaf_exact(p, s, phys))
			return false;
	}
	return true;
}

static bool
int_dim_card(SiftF2ScopeParts *p, int leaf, uint32 *card_out)
{
	int64		zmin = PG_INT64_MAX, zmax = PG_INT64_MIN;
	uint64		nrows = 0, nnull = 0;
	bool		any_range = false;
	int			sample_s[2] = {-1, -1}, nsamp = 0;
	uint32		sample_g[2] = {0, 0};

	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		const SiftGranuleDesc *gdir = sift_f2s_slot_gdir(p, s);

		for (uint32 g = 0; g < s->ng; g++)
		{
			const SiftZone z = sift_f2s_slot_zone(p, s, leaf, g);

			nrows += gdir[g].nrows;
			nnull += z.nnull;
			if (sift_zone_has_int_range(&z))
			{
				if (!any_range || z.min < zmin)
					zmin = z.min;
				if (!any_range || z.max > zmax)
					zmax = z.max;
				any_range = true;
			}
			if (nsamp == 0)
				sample_s[0] = i, sample_g[0] = g, nsamp = 1;
			sample_s[1] = i, sample_g[1] = g;
		}
	}
	if (nrows == 0 || nnull == nrows)
		return false;
	if (any_range && zmax >= zmin && (uint64) zmax - (uint64) zmin < SIFT_F2S_DIM_MAX_CARD)
	{
		*card_out = (uint32) ((uint64) zmax - (uint64) zmin + 1) + (nnull > 0 ? 1 : 0);
		return true;
	}
	if (sample_s[1] >= 0 && (sample_s[1] != sample_s[0] || sample_g[1] != sample_g[0]))
		nsamp = 2;
	{
		int64		seen[SIFT_F2S_DIM_MAX_CARD];
		uint32		ndist = 0;
		uint64		nonnull = 0;
		MemoryContext tmp = AllocSetContextCreate(CurrentMemoryContext, "sift scope dim sample", ALLOCSET_SMALL_SIZES);
		MemoryContext old = MemoryContextSwitchTo(tmp);
		bool		ok = true;

		for (int k = 0; ok && k < nsamp; k++)
		{
			SiftF2ScopeSlot *s = &p->s[sample_s[k]];
			SiftPart   *part = sift_f2s_slot_part(p, s);
			const int	phys = sift_f2s_slot_phys(p, s, leaf);
			bool	   *want = palloc0(part->hdr.ncols);
			SiftGranuleDesc gd;
			char	   *rec;
			SiftGranuleView v;
			int64	   *vals;
			bool	   *nl;

			if (phys < 0)
			{
				ok = false;
				break;
			}
			want[phys] = true;
			rec = sift_f2s_slot_granule_cols(p, s, sample_g[k], want, &gd);
			v = sift_granule_open_part(p->rel, part, rec, gd.data_len, &gd);
			vals = palloc(Max(gd.nrows, 1) * sizeof(int64));
			nl = palloc(Max(gd.nrows, 1) * sizeof(bool));
			sift_granule_ints(&v, phys, vals, nl);
			for (uint32 r = 0; r < gd.nrows && ok; r++)
			{
				bool		found = false;

				if (nl[r])
					continue;
				nonnull++;
				for (uint32 j = 0; j < ndist && !found; j++)
					found = seen[j] == vals[r];
				if (!found)
				{
					if (ndist >= SIFT_F2S_DIM_MAX_CARD)
						ok = false;
					else
						seen[ndist++] = vals[r];
				}
			}
			MemoryContextReset(tmp);
		}
		MemoryContextSwitchTo(old);
		MemoryContextDelete(tmp);
		if (!ok || ndist == 0 || (nonnull >= 32 && ndist * 4 > nonnull))
			return false;
		*card_out = ndist + (nnull > 0 ? 1 : 0);
		return true;
	}
}

static bool
str_add(StrItem *items, uint32 *n, uint32 cap, const char *s, uint32 len, uint64 freq, bool allow_overflow)
{
	if (len > SIFT_F2S_DIM_STR_MAX || (len > 0 && pg_encoding_verifymbstr(PG_UTF8, s, (int) len) != (int) len))
		return allow_overflow;
	for (uint32 i = 0; i < *n; i++)
		if (items[i].len == len && (len == 0 || memcmp(items[i].s, s, len) == 0))
		{
			items[i].freq += freq;
			return true;
		}
	if (*n >= cap)
		return allow_overflow;
	items[*n].s = palloc(len + 1);
	if (len > 0)
		memcpy(items[*n].s, s, len);
	items[*n].s[len] = '\0';
	items[*n].len = len;
	items[*n].freq = freq;
	(*n)++;
	return true;
}

/* Collect distinct strings for a plain/shredded text leaf or array-of-objects text child leaf */
static bool
str_dim_collect(SiftF2ScopeParts *p, int leaf, bool is_child, StrItem *items, uint32 *nitems, uint32 cap)
{
	const int	parent = is_child ? p->store->schema->cols[leaf].parent : -1;
	uint32		sampled_grans = 0;

	*nitems = 0;
	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		SiftPart   *part = sift_f2s_slot_part(p, s);
		const int	phys = sift_f2s_slot_phys(p, s, leaf);
		const SiftPartDict *dict;

		if (phys < 0)
			return false;
		dict = sift_part_dict_load(p->rel, part, phys, SIFT_DICT_KIND_STR);
		if (dict != NULL && !is_child)
		{
			if (dict->n > cap)
				return false;
			for (uint32 c = 0; c < dict->n; c++)
			{
				const char *str = dict->bytes + dict->off[c];
				const uint32 len = dict->off[c + 1] - dict->off[c];

				if (!str_add(items, nitems, cap, str, len, 1, false))
					return false;
			}
		}
		else
		{
			const int	pphys = is_child ? sift_f2s_slot_phys(p, s, parent) : -1;
			MemoryContext tmp = AllocSetContextCreate(CurrentMemoryContext, "sift scope str dim sample", ALLOCSET_SMALL_SIZES);
			MemoryContext old = MemoryContextSwitchTo(tmp);
			bool		ok = true;

			for (uint32 g = 0; ok && g < s->ng && (!is_child || sampled_grans < 8); g++, sampled_grans++)
			{
				bool	   *want = palloc0(part->hdr.ncols);
				SiftGranuleDesc gd;
				char	   *rec;
				SiftGranuleView v;
				uint32		nc;

				want[phys] = true;
				if (pphys >= 0)
					want[pphys] = true;
				rec = sift_f2s_slot_granule_cols(p, s, g, want, &gd);
				v = sift_granule_open_part(p->rel, part, rec, gd.data_len, &gd);
				nc = gd.nrows;
				if (pphys >= 0)
				{
					int64	   *lens = palloc(Max(gd.nrows, 1) * sizeof(int64));
					bool	   *lnl = palloc(Max(gd.nrows, 1) * sizeof(bool));

					sift_granule_ints(&v, pphys, lens, lnl);
					nc = 0;
					for (uint32 r = 0; r < gd.nrows; r++)
						if (!lnl[r] && lens[r] > 0)
							nc += (uint32) lens[r];
				}
				if (nc > 0)
				{
					SiftStrCell *cells = palloc(nc * sizeof(*cells));

					sift_granule_strs(&v, phys, cells);
					MemoryContextSwitchTo(old);
					for (uint32 r = 0; r < nc && ok; r++)
						if (!cells[r].isnull && !str_add(items, nitems, cap, cells[r].p, cells[r].len, 1, is_child))
							ok = false;
					MemoryContextSwitchTo(tmp);
				}
				MemoryContextReset(tmp);
			}
			MemoryContextSwitchTo(old);
			MemoryContextDelete(tmp);
			if (!ok)
				return false;
		}
	}
	return *nitems > 0;
}

static bool
key_exists_selective(SiftF2ScopeParts *p, int leaf)
{
	bool		any_present = false, any_absent = false;

	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		const SiftGranuleDesc *gdir = sift_f2s_slot_gdir(p, s);

		for (uint32 g = 0; g < s->ng; g++)
		{
			const SiftZone z = sift_f2s_slot_zone(p, s, leaf, g);

			if (gdir[g].nrows == 0)
				continue;
			any_present |= !(z.flags & SIFT_ZONE_KEY_ALL_ABSENT);
			any_absent |= !(z.flags & SIFT_ZONE_KEY_ALL_PRESENT);
			if (any_present && any_absent)
				return true;
		}
	}
	return any_present && any_absent;
}

static int64
plan_dict_find(const SiftScopeDimPlan *plan, const char *s, uint32 len)
{
	uint32		lo = 0;
	uint32		hi = plan->ndict;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;
		const uint32 n = Min(plan->dict_len[mid], len);
		int			c = n > 0 ? memcmp(plan->dict_str[mid], s, n) : 0;

		if (c == 0)
			c = (plan->dict_len[mid] > len) - (plan->dict_len[mid] < len);
		if (c == 0)
			return (int64) mid;
		if (c < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return -1;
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

#define DIM_RAW_CAP (SIFT_SCOPE_DIMS_CAP * 2)

static void
add_cand(DimCand *cands, uint32 *ncands, DimCand dc)
{
	if (*ncands < DIM_RAW_CAP)
		cands[(*ncands)++] = dc;
}

static DimCand
build_arr_flags_cand(int leaf, StrItem *items, uint32 nitems, StrItem *all_dict, uint32 *nall_dict, uint32 dict_cap)
{
	DimCand		dc = {.desc = {.leaf = (int16) leaf,.kind = SIFT_SDIM_ARR_FLAGS}};
	const uint32 nf = Min(nitems, 3);

	qsort(items, nitems, sizeof(*items), str_item_freq_desc);
	dc.nflags = dc.desc.nflag_codes = (uint8) nf;
	dc.card = UINT32_C(1) << nf;
	for (uint32 b = 0; b < nf; b++)
	{
		memcpy(dc.flag_str[b], items[b].s, items[b].len + 1);
		dc.flag_len[b] = items[b].len;
		(void) str_add(all_dict, nall_dict, dict_cap, items[b].s, items[b].len, 1, true);
	}
	return dc;
}

void
sift_f2s_dims_infer(SiftF2ScopeParts *p, SiftF2ScopeCfg *cfg, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan)
{
	const SiftF2Store *store = p->store;
	DimCand		raw[DIM_RAW_CAP];
	uint32		nraw = 0;
	DimCand		cands[SIFT_SCOPE_DIMS_CAP];
	uint32		ncands = 0,
				total_cells = 0;
	StrItem		all_dict[DIM_RAW_CAP * SIFT_F2S_DIM_MAX_CARD];
	uint32		nall_dict = 0;
	RollupCand	rcands[SIFT_SCOPE_DIMS_CAP * SIFT_SCOPE_DIMS_CAP];
	uint32		nrcands = 0;
	int			deferred_kex[DIM_RAW_CAP];
	int			ndef_kex = 0;

	memset(plan, 0, sizeof(*plan));
	cfg->shape.ndims = 0;
	cfg->shape.nrollups = 0;
	memset(cfg->dim_desc, 0, sizeof(cfg->dim_desc));
	memset(spec->dim_desc, 0, sizeof(spec->dim_desc));
	if (p->n == 0)
	{
		spec->shape = cfg->shape;
		return;
	}
	for (int i = 0; i < store->ncols && nraw < DIM_RAW_CAP; i++)
	{
		const SiftColDef *d = &store->schema->cols[i];
		const bool	is_jkey = d->parent < 0 && d->kind == SIFT_COLK_SCALAR && d->path[0] != '\0' &&
			store->spec.key_leaf != NULL && store->spec.key_leaf[i];

		if (i == cfg->member_leaf || i == cfg->time_leaf || i == p->excl_leaf || key_order_leaf(store, i) ||
			!sift_f2s_kept(store, cfg->spec, i) || (d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE | SIFT_COLD_LOSSY)) ||
			d->lanes > 1 || d->lane != 0 || sift_col_def_is_present(d))
			continue;

		/* 1. Plain BOOL */
		if (sift_f2s_plain_leaf(d) && d->type == SIFT_COLT_BOOL && sift_f2s_leaf_direct(p, i))
		{
			add_cand(raw, &nraw, (DimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_INT},.card = 3});
			continue;
		}
		/* 2. Low-cardinality plain INT2/INT4/INT8 */
		if (sift_f2s_plain_leaf(d) && d->store == SIFT_COLS_INT &&
			(d->type == SIFT_COLT_INT2 || d->type == SIFT_COLT_INT4 || d->type == SIFT_COLT_INT8) &&
			sift_f2s_leaf_direct(p, i))
		{
			uint32		card = 0;

			if (int_dim_card(p, i, &card))
				add_cand(raw, &nraw, (DimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_INT},.card = card});
			continue;
		}
		/* 3. Plain TEXT or top-level shredded JSONB scalar TEXT */
		if (d->parent < 0 && d->kind == SIFT_COLK_SCALAR && d->store == SIFT_COLS_STR && d->type == SIFT_COLT_TEXT)
		{
			StrItem		items[SIFT_F2S_DIM_MAX_CARD];
			uint32		nitems = 0;
			const bool	exact = d->path[0] == '\0' ? sift_f2s_leaf_direct(p, i) : leaf_exact_all(p, i);
			const bool	sel_kex = is_jkey && key_exists_selective(p, i);

			if (exact && str_dim_collect(p, i, false, items, &nitems, SIFT_F2S_DIM_MAX_CARD) &&
				(!is_jkey || nitems >= 2 || !sel_kex))
			{
				for (uint32 k = 0; k < nitems; k++)
					(void) str_add(all_dict, &nall_dict, lengthof(all_dict), items[k].s, items[k].len, 1, true);
				add_cand(raw, &nraw, (DimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_DICT},.card = nitems + 1});
				if (sel_kex && ndef_kex < DIM_RAW_CAP)
					deferred_kex[ndef_kex++] = i;
			}
			else if (sel_kex)
				add_cand(raw, &nraw, (DimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_KEY_EXISTS},.card = 2});
			continue;
		}
		/* 4. Non-text top-level JSONB key leaf: selective key existence */
		if (is_jkey && key_exists_selective(p, i))
		{
			add_cand(raw, &nraw, (DimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_KEY_EXISTS},.card = 2});
			continue;
		}
		/* 5. Shredded JSONB array-of-objects child TEXT leaf -> 3-bit ARR_FLAGS */
		if (d->parent >= 0 && store->schema->cols[d->parent].kind == SIFT_COLK_GROUP &&
			d->kind == SIFT_COLK_SCALAR && d->store == SIFT_COLS_STR && d->type == SIFT_COLT_TEXT &&
			!sift_f2_def_map_key(d) && leaf_exact_all(p, d->parent) && leaf_exact_all(p, i))
		{
			StrItem		items[SIFT_F2S_DIM_MAX_CARD];
			uint32		nitems = 0;

			if (str_dim_collect(p, i, true, items, &nitems, SIFT_F2S_DIM_MAX_CARD))
				add_cand(raw, &nraw, build_arr_flags_cand(i, items, nitems, all_dict, &nall_dict, lengthof(all_dict)));
		}
	}
	for (int k = 0; k < ndef_kex && nraw < DIM_RAW_CAP; k++)
		add_cand(raw, &nraw, (DimCand) {.desc = {.leaf = (int16) deferred_kex[k],.kind = SIFT_SDIM_KEY_EXISTS},.card = 2});

	/* Prefer lowest-cardinality dims first within the per-cube dim cell budget */
	if (nraw > 1)
		qsort(raw, nraw, sizeof(*raw), dim_cand_cmp);
	for (uint32 i = 0; i < nraw && ncands < SIFT_SCOPE_DIMS_CAP; i++)
		if (total_cells + raw[i].card <= SIFT_F2S_DIM_CELL_BUDGET)
			cands[ncands++] = raw[i], total_cells += raw[i].card;

	/* Build deterministic sorted canonical dictionary */
	if (nall_dict > 0)
	{
		qsort(all_dict, nall_dict, sizeof(*all_dict), str_item_lex);
		plan->dict_str = palloc(nall_dict * sizeof(char *));
		plan->dict_len = palloc(nall_dict * sizeof(uint32));
		plan->ndict = 0;
		for (uint32 k = 0; k < nall_dict; k++)
		{
			if (plan->ndict > 0 && plan->dict_len[plan->ndict - 1] == all_dict[k].len &&
				memcmp(plan->dict_str[plan->ndict - 1], all_dict[k].s, all_dict[k].len) == 0)
				continue;
			plan->dict_str[plan->ndict] = all_dict[k].s;
			plan->dict_len[plan->ndict] = all_dict[k].len;
			plan->ndict++;
		}
	}

	/* Finalize dim descriptors & resolve ARR_FLAGS canonical codes */
	cfg->shape.ndims = (uint16) ncands;
	for (uint32 d = 0; d < ncands; d++)
	{
		if (cands[d].desc.kind == SIFT_SDIM_ARR_FLAGS)
			for (uint8 b = 0; b < cands[d].nflags; b++)
			{
				const int64 code = plan_dict_find(plan, cands[d].flag_str[b], cands[d].flag_len[b]);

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

			if (prod <= SIFT_F2S_ROLLUP_MAX_PROD)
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
	spec->shape = cfg->shape;
}

void
sift_f2s_dims_seed(SiftScopeBuild *b, const SiftScopeDimPlan *plan)
{
	if (plan != NULL && plan->ndict > 0)
		sift_scope_build_seed_strs(b, (const char *const *) plan->dict_str, plan->dict_len, plan->ndict);
}

void
sift_f2s_dims_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta)
{
	cfg->shape.ndims = 0;
	cfg->shape.nrollups = 0;
	memset(cfg->dim_desc, 0, sizeof(cfg->dim_desc));
	memset(cfg->shape.rollup, 0, sizeof(cfg->shape.rollup));
	if (meta->ndims_meta == 0)
		return;
	for (uint16 d = 0; d < meta->ndims_meta && d < SIFT_SCOPE_DIMS_CAP; d++)
	{
		if (meta->dim_desc[d].leaf < 0 || meta->dim_desc[d].leaf >= store->ncols)
		{
			cfg->shape.ndims = 0;
			return;
		}
		cfg->dim_leaf[d] = meta->dim_desc[d].leaf;
		cfg->dim_desc[d] = meta->dim_desc[d];
	}
	cfg->shape.ndims = Min(meta->ndims_meta, SIFT_SCOPE_DIMS_CAP);
	cfg->shape.nrollups = Min(meta->nrollups_meta, SIFT_SCOPE_ROLLUPS_CAP);
	for (uint8 r = 0; r < cfg->shape.nrollups; r++)
		cfg->shape.rollup[r] = meta->rollup_def[r];
}

bool
sift_f2s_dim_reads(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int leaf)
{
	const SiftColDef *d = &store->schema->cols[leaf];

	if (!sift_f2s_kept(store, cfg->spec, leaf) || (d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE | SIFT_COLD_LOSSY)) ||
		d->lanes > 1 || d->lane != 0 || sift_col_def_is_present(d))
		return false;
	if (sift_f2s_plain_leaf(d) && (d->type == SIFT_COLT_BOOL || d->type == SIFT_COLT_TEXT ||
								   (d->store == SIFT_COLS_INT && d->type >= SIFT_COLT_INT2 && d->type <= SIFT_COLT_INT8)))
		return true;
	if (d->parent < 0 && d->kind == SIFT_COLK_SCALAR && d->path[0] != '\0' &&
		(d->store == SIFT_COLS_STR || (store->spec.key_leaf != NULL && store->spec.key_leaf[leaf])))
		return true;
	return d->kind == SIFT_COLK_GROUP ||
		(d->parent >= 0 && store->schema->cols[d->parent].kind == SIFT_COLK_GROUP &&
		 d->kind == SIFT_COLK_SCALAR && d->store == SIFT_COLS_STR && d->type == SIFT_COLT_TEXT);
}

void
sift_f2s_dims_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 dim_mask, bool *want)
{
	const SiftF2ScopeCfg *sc = p->sc;

	for (int d = 0; d < sc->shape.ndims; d++)
	{
		const SiftScopeDimDesc *desc = &sc->dim_desc[d];
		int			phys;

		if (!((dim_mask >> d) & 1))
			continue;
		phys = sift_f2s_slot_phys(p, s, desc->leaf);
		if (phys >= 0)
			want[phys] = true;
		if (desc->kind == SIFT_SDIM_ARR_FLAGS)
		{
			const int	parent = p->store->schema->cols[desc->leaf].parent;
			const int	pphys = parent >= 0 ? sift_f2s_slot_phys(p, s, parent) : -1;

			if (pphys >= 0)
				want[pphys] = true;
		}
	}
}

static int64
lookup_canon_str(const SiftF2ScopeParts *p, const char *s, uint32 len)
{
	if (p->dim_plan != NULL)
		return plan_dict_find(p->dim_plan, s, len);
	if (p->meta != NULL)
		return sift_scope_dict_find(p->meta, s, len);
	return -1;
}

static const char *
get_flag_str(const SiftF2ScopeParts *p, uint32 code, uint32 *len, char **owned)
{
	*owned = NULL;
	if (p->dim_plan != NULL && code < p->dim_plan->ndict)
	{
		*len = p->dim_plan->dict_len[code];
		return p->dim_plan->dict_str[code];
	}
	if (p->meta != NULL)
		return sift_scope_dict_get(p->meta, code, len, owned);
	*len = 0;
	return NULL;
}

static int64 *
decode_int_dim(const SiftGranuleView *v, int phys, const uint16 *at, uint32 nsel)
{
	const uint32 nr = v->hdr->nrows;
	int64	   *all = palloc(Max(nr, 1) * sizeof(int64));
	bool	   *nl = palloc(Max(nr, 1) * sizeof(bool));

	sift_granule_ints(v, phys, all, nl);
	if (at == NULL)
	{
		for (uint32 i = 0; i < nr; i++)
			all[i] = nl[i] ? SIFT_SCOPE_DIM_NULL : all[i];
		return all;
	}
	{
		int64	   *out = palloc(Max(nsel, 1) * sizeof(int64));

		for (uint32 i = 0; i < nsel; i++)
			out[i] = nl[at[i]] ? SIFT_SCOPE_DIM_NULL : all[at[i]];
		return out;
	}
}

static int64 *
decode_dict_dim(const SiftF2ScopeParts *p, const SiftGranuleView *v, int phys, const uint16 *at, uint32 nsel)
{
	const uint32 nr = v->hdr->nrows;
	int64	   *out = palloc(Max(nsel, 1) * sizeof(int64));
	uint32	   *codes = palloc(Max(nr, 1) * sizeof(uint32));
	bool	   *nl = palloc(Max(nr, 1) * sizeof(bool));
	SiftGranuleDict gd;

	if (sift_granule_str_codes(v, phys, codes, nl, &gd))
	{
		int64	   *cmap = palloc(Max(gd.n, 1) * sizeof(int64));

		for (uint32 c = 0; c < gd.n; c++)
		{
			const int64 canon = lookup_canon_str(p, gd.bytes + gd.off[c], gd.off[c + 1] - gd.off[c]);

			cmap[c] = canon >= 0 ? canon : SIFT_SCOPE_DIM_DICT_UNSEEN;
		}
		for (uint32 i = 0; i < nsel; i++)
		{
			const uint32 row = at == NULL ? i : at[i];

			out[i] = nl[row] ? SIFT_SCOPE_DIM_DICT_NULL : cmap[codes[row]];
		}
	}
	else
	{
		SiftStrCell *cells = palloc(Max(nr, 1) * sizeof(*cells));

		sift_granule_strs(v, phys, cells);
		for (uint32 i = 0; i < nsel; i++)
		{
			const uint32 row = at == NULL ? i : at[i];
			const int64 canon = cells[row].isnull ? -1 : lookup_canon_str(p, cells[row].p, cells[row].len);

			out[i] = cells[row].isnull ? SIFT_SCOPE_DIM_DICT_NULL : (canon >= 0 ? canon : SIFT_SCOPE_DIM_DICT_UNSEEN);
		}
	}
	return out;
}

static int64 *
decode_key_exists_dim(const SiftGranuleView *v, int phys, const uint16 *at, uint32 nsel)
{
	const uint32 nr = v->hdr->nrows;
	uint8	   *kp = palloc0(Max(nr, 1));
	int64	   *out = palloc(Max(nsel, 1) * sizeof(int64));
	uint64		mask[(SIFT_VEC_LEN + 63) / 64];

	for (uint32 off = 0; off < nr; off += SIFT_VEC_LEN)
	{
		const uint16 chunk = (uint16) Min((uint32) SIFT_VEC_LEN, nr - off);
		const SiftMaskState ms = sift_granule_decode_key_present(v, phys, (uint16) off, chunk, mask);

		if (ms == SIFT_MASK_ALL_ONE)
			memset(kp + off, 1, chunk);
		else if (ms != SIFT_MASK_ALL_ZERO)
			for (uint16 j = 0; j < chunk; j++)
				kp[off + j] = (mask[j >> 6] >> (j & 63)) & 1;
	}
	for (uint32 i = 0; i < nsel; i++)
		out[i] = kp[at == NULL ? i : at[i]];
	return out;
}

static uint8
match_flag_bits(const char *s, uint32 len, const char *const fstr[3], const uint32 flen[3], uint8 nf)
{
	uint8		m = 0;

	for (uint8 b = 0; b < nf; b++)
		if (fstr[b] != NULL && len == flen[b] && (len == 0 || memcmp(s, fstr[b], len) == 0))
			m |= (uint8) (1U << b);
	return m;
}

static int64 *
decode_arr_flags_dim(const SiftF2ScopeParts *p, const SiftGranuleView *v, int parent_phys, int phys,
					 const SiftScopeDimDesc *desc, const uint16 *at, uint32 nsel)
{
	const uint32 nr = v->hdr->nrows;
	int64	   *out = palloc0(Max(nsel, 1) * sizeof(int64));
	int64	   *lens = palloc(Max(nr, 1) * sizeof(int64));
	bool	   *lnl = palloc(Max(nr, 1) * sizeof(bool));
	uint32	   *eoff = palloc((nr + 1) * sizeof(uint32));
	const char *fstr[3] = {NULL, NULL, NULL};
	uint32		flen[3] = {0, 0, 0}, ne;
	char	   *fown[3] = {NULL, NULL, NULL};

	sift_granule_ints(v, parent_phys, lens, lnl);
	eoff[0] = 0;
	for (uint32 r = 0; r < nr; r++)
		eoff[r + 1] = eoff[r] + (lnl[r] || lens[r] <= 0 ? 0 : (uint32) lens[r]);
	ne = eoff[nr];
	if (ne == 0 || desc->nflag_codes == 0)
		return out;
	for (uint8 b = 0; b < desc->nflag_codes; b++)
		fstr[b] = get_flag_str(p, desc->flag_codes[b], &flen[b], &fown[b]);
	{
		uint32	   *codes = palloc(ne * sizeof(uint32));
		bool	   *cnl = palloc(ne * sizeof(bool));
		SiftGranuleDict gd;

		if (sift_granule_str_codes(v, phys, codes, cnl, &gd))
		{
			uint8	   *fbit = palloc0(Max(gd.n, 1));

			for (uint32 c = 0; c < gd.n; c++)
				fbit[c] = match_flag_bits(gd.bytes + gd.off[c], gd.off[c + 1] - gd.off[c], fstr, flen, desc->nflag_codes);
			for (uint32 i = 0; i < nsel; i++)
			{
				const uint32 row = at == NULL ? i : at[i];
				uint8		m = 0;

				for (uint32 e = eoff[row]; e < eoff[row + 1]; e++)
					if (!cnl[e])
						m |= fbit[codes[e]];
				out[i] = (int64) m;
			}
		}
		else
		{
			SiftStrCell *cells = palloc(ne * sizeof(*cells));

			sift_granule_strs(v, phys, cells);
			for (uint32 i = 0; i < nsel; i++)
			{
				const uint32 row = at == NULL ? i : at[i];
				uint8		m = 0;

				for (uint32 e = eoff[row]; e < eoff[row + 1]; e++)
					if (!cells[e].isnull)
						m |= match_flag_bits(cells[e].p, cells[e].len, fstr, flen, desc->nflag_codes);
				out[i] = (int64) m;
			}
		}
	}
	for (uint8 b = 0; b < desc->nflag_codes; b++)
		if (fown[b] != NULL)
			pfree(fown[b]);
	return out;
}

void
sift_f2s_dims_decode(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v,
					 const uint16 *at, uint32 nsel, uint32 dim_mask, SiftScopeRows *r)
{
	const SiftF2ScopeCfg *sc = p->sc;

	for (int d = 0; d < sc->shape.ndims; d++)
	{
		const SiftScopeDimDesc *desc = &sc->dim_desc[d];
		int			phys;

		if (!((dim_mask >> d) & 1) || (phys = sift_f2s_slot_phys(p, s, desc->leaf)) < 0)
			continue;
		switch ((SiftScopeDimKind) desc->kind)
		{
			case SIFT_SDIM_INT:
				r->dim[d] = decode_int_dim(v, phys, at, nsel);
				break;
			case SIFT_SDIM_DICT:
				r->dim[d] = decode_dict_dim(p, v, phys, at, nsel);
				break;
			case SIFT_SDIM_KEY_EXISTS:
				r->dim[d] = decode_key_exists_dim(v, phys, at, nsel);
				break;
			case SIFT_SDIM_ARR_FLAGS:
				{
					const int	parent = p->store->schema->cols[desc->leaf].parent;
					const int	pphys = parent >= 0 ? sift_f2s_slot_phys(p, s, parent) : -1;

					if (pphys >= 0)
						r->dim[d] = decode_arr_flags_dim(p, v, pphys, phys, desc, at, nsel);
					break;
				}
		}
	}
}

int64
sift_f2s_dim_slab(const SiftF2ScopeParts *p, const SiftRowBuf *rb, int row, int d)
{
	const SiftScopeDimDesc *desc = &p->sc->dim_desc[d];
	const int	leaf = desc->leaf;

	switch ((SiftScopeDimKind) desc->kind)
	{
		case SIFT_SDIM_INT:
			return rb->isnull[leaf][row] ? SIFT_SCOPE_DIM_NULL : rb->i[leaf][row];
		case SIFT_SDIM_DICT:
			if (rb->isnull[leaf][row])
				return SIFT_SCOPE_DIM_DICT_NULL;
			{
				const int64 c = lookup_canon_str(p, rb->s[leaf][row], rb->slen[leaf][row]);

				return c >= 0 ? c : SIFT_SCOPE_DIM_DICT_UNSEEN;
			}
		case SIFT_SDIM_KEY_EXISTS:
			return sift_key_row_present(rb->isnull[leaf][row],
										rb->tag != NULL && rb->tag[leaf] != NULL ? rb->tag[leaf][row] : 0) ? 1 : 0;
		case SIFT_SDIM_ARR_FLAGS:
			{
				const int	parent = p->store->schema->cols[leaf].parent;
				const char *fstr[3] = {NULL, NULL, NULL};
				uint32		flen[3] = {0, 0, 0};
				char	   *owned[3] = {NULL, NULL, NULL};
				uint8		mask = 0;

				if (parent < 0 || !sift_rowbuf_is_group(rb, parent) || desc->nflag_codes == 0)
					return 0;
				for (uint8 b = 0; b < desc->nflag_codes; b++)
					fstr[b] = get_flag_str(p, desc->flag_codes[b], &flen[b], &owned[b]);
				for (uint32 e = rb->estart[parent][row]; e < rb->estart[parent][row + 1]; e++)
					if (!rb->isnull[leaf][e])
						mask |= match_flag_bits(rb->s[leaf][e], rb->slen[leaf][e], fstr, flen, desc->nflag_codes);
				for (uint8 b = 0; b < desc->nflag_codes; b++)
					if (owned[b] != NULL)
						pfree(owned[b]);
				return (int64) mask;
			}
	}
	return SIFT_SCOPE_DIM_NULL;
}

bool
sift_f2s_dims_slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb)
{
	const SiftF2ScopeCfg *sc = p->sc;

	for (int d = 0; d < sc->shape.ndims; d++)
	{
		const SiftScopeDimDesc *desc = &sc->dim_desc[d];
		const SiftColDef *col = &p->store->schema->cols[desc->leaf];

		if (!((p->need.dim_mask >> d) & 1))
			continue;
		if (desc->kind == SIFT_SDIM_DICT && col->path[0] != '\0' && rb->tag != NULL && rb->tag[desc->leaf] != NULL)
		{
			for (int r = 0; r < rb->n; r++)
				if (!sift_f2_path_tag_exact(rb->tag[desc->leaf][r]))
					return false;
		}
		else if (desc->kind == SIFT_SDIM_ARR_FLAGS)
		{
			const int	parent = col->parent;

			if (parent < 0 || !sift_rowbuf_is_group(rb, parent))
				return false;
			for (int r = 0; r < rb->n; r++)
			{
				if (rb->tag != NULL && rb->tag[parent] != NULL &&
					rb->tag[parent][r] != 0 && rb->tag[parent][r] != SIFT_COLTAG_JNULL)
					return false;
				if (rb->tag != NULL && rb->tag[desc->leaf] != NULL)
					for (uint32 e = rb->estart[parent][r]; e < rb->estart[parent][r + 1]; e++)
						if (rb->tag[desc->leaf][e] != 0 && rb->tag[desc->leaf][e] != SIFT_COLTAG_JNULL)
							return false;
			}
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
