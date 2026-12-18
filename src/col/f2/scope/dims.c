/* check-memory: allow-allocs bounded strings per dim and one granule */
#include "postgres.h"
#include "core/bounds.h"

#include "mb/pg_wchar.h"
#include "utils/memutils.h"

#include "col/api/predicate.h"
#include "col/f2/f2.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/dims_int.h"
#include "col/f2/store/jsonb_path.h"
#include "col/f2/view.h"
#include "core/cmp.h"
#include "table/f2/tbl.h"

static bool
key_order_leaf(const SiftF2Store *store, int leaf)
{
	for (int k = 0; k < store->nkey; k++)
		if (store->key_cols[k] == leaf)
			return true;
	return false;
}

bool
sift_f2s_dim_leaf_exact_all(SiftF2ScopeParts *p, int leaf)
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
int_dim_card(SiftScopeCursor *scan, int leaf, uint32 *card_out)
{
	const SiftScopeLeafStats *st = &scan->stats[leaf];
	const uint64 nnull = st->shape.nnull;
	const int	nsamp = scan->input->granules > 1 ? 2 : 1;

	sift_phase_visit(sift_resource_id(scope_build_project, int_dim_card_visits, count));
	if (nnull == st->shape.nrows)
		return false;
	if (st->range && (uint64) st->max - (uint64) st->min < SIFT_F2S_DIM_MAX_CARD)
	{
		*card_out = (uint32) ((uint64) st->max - (uint64) st->min + 1) + (nnull > 0 ? 1 : 0);
		return true;
	}
	{
		int64		seen[SIFT_F2S_DIM_MAX_CARD];
		uint32		ndist = 0;
		uint64		nonnull = 0;
		MemoryContext tmp = AllocSetContextCreate(CurrentMemoryContext, "sift scope dim sample", ALLOCSET_SMALL_SIZES);
		MemoryContext old = MemoryContextSwitchTo(tmp);
		bool		ok = true;

		for (int k = 0; ok && k < nsamp; k++)
		{
			SiftF2ScopeParts *p = sift_f2s_cursor_part(scan, k == 0 ? 0 : scan->input->nparts - 1);
			SiftF2ScopeSlot *s = p->s;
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
#ifdef SIFT_TESTING
			scan->samples++;
#endif
			rec = sift_f2s_slot_granule_cols(p, s, s->phys_first + (k == 0 ? 0 : s->ng - 1), want, &gd);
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
dim_str_add(SiftCDict *seen, SiftDimStrItem *items, uint32 *n, uint32 cap, const char *s, uint32 len, uint64 freq, bool allow_overflow)
{
	int64		c = -1;

	if (len > SIFT_F2S_DIM_STR_MAX)
		return allow_overflow;
	if (seen != NULL)
		c = sift_cdict_find(seen, s, len);
	for (uint32 i = 0; seen == NULL && c < 0 && i < *n; i++)
		if (items[i].len == len && memcmp(items[i].s, s, len) == 0)
			c = i;
	if (c >= 0)
	{
		items[c].freq += freq;
		return true;
	}
	if (*n >= cap || (len > 0 && pg_encoding_verifymbstr(PG_UTF8, s, (int) len) != (int) len))
		return allow_overflow;
	if (seen != NULL)
		(void) sift_cdict_intern(seen, s, len);
	items[*n].s = palloc(len + 1);
	if (len > 0)
		memcpy(items[*n].s, s, len);
	items[*n].s[len] = '\0';
	items[*n].len = len;
	items[*n].freq = freq;
	(*n)++;
	return true;
}

bool
sift_f2s_dims_dict_add(SiftCDict *seen, SiftDimStrItem *items, uint32 *n, const char *s, uint32 len)
{
	return dim_str_add(seen, items, n, SIFT_F2S_DIM_DICT_BUDGET, s, len, 1, false);
}

bool
sift_f2s_dim_str_add(SiftDimStrItem *items, uint32 *n, uint32 cap, const char *s, uint32 len, uint64 freq, bool allow_overflow)
{
	return dim_str_add(NULL, items, n, cap, s, len, freq, allow_overflow);
}

static bool
str_dim_scan(SiftScopeCursor *scan, SiftF2ScopeParts *resident, int leaf, bool is_child, SiftDimStrItem *items, uint32 *nitems, uint32 cap,
			 SiftCDict *seen)
{
	const SiftF2Store *store = scan != NULL ? scan->store : resident->store;
	const uint32 nparts = scan != NULL ? scan->input->nparts : resident->n;
	const int	parent = is_child ? store->schema->cols[leaf].parent : -1;
	uint32		sampled_grans = 0;
	if (resident == NULL)
		*nitems = 0;
	for (uint32 i = 0; i < nparts; i++)
	{
		SiftF2ScopeParts *p = scan != NULL ? sift_f2s_cursor_part(scan, i) : resident;
		SiftF2ScopeSlot *s = scan != NULL ? p->s : &p->s[i];

		if (resident != NULL && s->base < resident->meta->hdr.total_granules)
			continue;
		SiftPart   *part = sift_f2s_slot_part(p, s);
		const int	phys = sift_f2s_slot_phys(p, s, leaf);
		const SiftPartDict *dict;

		if (phys < 0)
			return false;
		if (resident != NULL)
			sift_phase_visit(sift_resource_id(scope_refresh_incremental, str_dim_scan_visits, count));
		dict = sift_part_dict_load(p->rel, part, phys, SIFT_DICT_KIND_STR);
		if (dict != NULL && !is_child)
		{
			if (dict->n > cap)
			{
				*nitems = cap;
				return false;
			}
			for (uint32 c = 0; c < dict->n; c++)
			{
				const char *str = dict->bytes + dict->off[c];
				const uint32 len = dict->off[c + 1] - dict->off[c];

				if (!dim_str_add(seen, items, nitems, cap, str, len, 1, false))
					return false;
			}
		}
		else
		{
			const int	pphys = is_child ? sift_f2s_slot_phys(p, s, parent) : -1;
			MemoryContext tmp = AllocSetContextCreate(CurrentMemoryContext, "sift scope str dim sample", ALLOCSET_SMALL_SIZES);
			MemoryContext old = MemoryContextSwitchTo(tmp);
			bool		ok = true;

			for (uint32 off = 0; ok && off < s->ng && (!is_child || sampled_grans < 8); off++, sampled_grans++)
			{
				const uint32 g = s->phys_first + off;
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
						if (!cells[r].isnull && !dim_str_add(seen, items, nitems, cap, cells[r].p, cells[r].len, 1, is_child))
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
	return !is_child || *nitems > 0;
}

static bool
str_dim_collect(SiftScopeCursor *scan, SiftF2ScopeParts *resident, int leaf, bool is_child, SiftDimStrItem *items, uint32 *nitems, uint32 cap)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift scope dim distinct", ALLOCSET_SMALL_SIZES);
	const bool	ok = str_dim_scan(scan, resident, leaf, is_child, items, nitems, cap, sift_cdict_create(cx));

	MemoryContextDelete(cx);
	return ok;
}

bool
sift_f2s_dim_key_exists_selective(SiftF2ScopeParts *p, int leaf)
{
	bool		any_present = false, any_absent = false;

	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		const SiftGranuleDesc *gdir = sift_f2s_slot_gdir(p, s);

		for (uint32 off = 0; off < s->ng; off++)
		{
			const uint32 g = s->phys_first + off;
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

int64
sift_f2s_plan_dict_find(const SiftScopeDimPlan *plan, const char *s, uint32 len)
{
	uint32		lo = 0;
	uint32		hi = plan->ndict;

	if (plan->lookup != NULL)
		return sift_cdict_find(plan->lookup, s, len);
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

static void
add_cand(SiftDimCand *cands, uint32 *ncands, SiftDimCand dc)
{
	if (*ncands < SIFT_DIM_RAW_CAP)
		cands[(*ncands)++] = dc;
}

static bool
int_dim(const SiftColDef *d)
{
	return sift_f2s_plain_leaf(d) && d->store == SIFT_COLS_INT && d->type >= SIFT_COLT_INT2 && d->type <= SIFT_COLT_INT8;
}

static bool
text_dim(const SiftColDef *d)
{
	return d->parent < 0 && d->kind == SIFT_COLK_SCALAR && d->store == SIFT_COLS_STR && d->type == SIFT_COLT_TEXT;
}

static bool
key_dim(const SiftF2Store *store, const SiftColDef *d)
{
	return d->parent < 0 && d->kind == SIFT_COLK_SCALAR && d->path[0] != '\0' &&
		store->spec.key_leaf != NULL && store->spec.key_leaf[d->id];
}

static bool
dim_eligible(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftColDef *d)
{
	return sift_f2s_kept(store, cfg->spec, d->id) && !(d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE | SIFT_COLD_LOSSY)) &&
		d->lanes <= 1 && d->lane == 0 && !sift_col_def_is_present(d);
}

bool
sift_f2s_dim_zones(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int leaf)
{
	const SiftColDef *d = &store->schema->cols[leaf];

	if (!dim_eligible(store, cfg, d))
		return false;
	if (cfg->explicit_dims)
		return int_dim(d) && list_member_int(cfg->dims, leaf);
	return leaf != cfg->member_leaf && leaf != cfg->time_leaf && !key_order_leaf(store, leaf) &&
		(int_dim(d) || key_dim(store, d));
}

static void
unsupported_dims(void)
{
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope dims exceed the cube capacity or include an unsupported column"),
					errhint("Choose fewer low-cardinality dimensions or use dims = 'auto'.")));
}

void
sift_f2s_dims_infer(SiftScopeCursor *scan, SiftF2ScopeCfg *cfg, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan)
{
	const SiftF2Store *store = scan->store;
	SiftDimCand raw[SIFT_DIM_RAW_CAP];
	uint32		nraw = 0;
	int			deferred_kex[SIFT_DIM_RAW_CAP];
	int			ndef_kex = 0;
	bool		wide_used = false;
	bool		wide_omitted = false;

	memset(plan, 0, sizeof(*plan));
	cfg->shape.ndims = 0;
	cfg->shape.nrollups = 0;
	memset(cfg->shape.rollup, 0, sizeof(cfg->shape.rollup));
	memset(cfg->dim_desc, 0, sizeof(cfg->dim_desc));
	memset(spec->dim_desc, 0, sizeof(spec->dim_desc));
	foreach_int(leaf, cfg->dims)
	{
		const SiftColDef *d = &store->schema->cols[leaf];

		if (!dim_eligible(store, cfg, d) ||
			!((sift_f2s_plain_leaf(d) && d->type == SIFT_COLT_BOOL) || int_dim(d) || text_dim(d) || key_dim(store, d)))
			unsupported_dims();
	}
	if (scan->input->nparts == 0)
	{
		sift_f2s_spec_shape(spec, cfg);
		return;
	}
	for (int dno = 0; dno < (cfg->explicit_dims ? list_length(cfg->dims) : store->ncols) && nraw < SIFT_DIM_RAW_CAP; dno++)
	{
		const int	i = cfg->explicit_dims ? list_nth_int(cfg->dims, dno) : dno;
		const SiftColDef *d = &store->schema->cols[i];
		const bool	is_jkey = !cfg->explicit_dims && key_dim(store, d);

		if ((!cfg->explicit_dims && (i == cfg->member_leaf || i == cfg->time_leaf || ((spec->flags & SIFT_SMETA_DUAL_EXCL) && i == spec->null_filter_leaf) || key_order_leaf(store, i))) ||
			!dim_eligible(store, cfg, d))
			continue;

		if (sift_f2s_plain_leaf(d) && d->type == SIFT_COLT_BOOL && (!sift_f2s_is_table(store) || !scan->stats[i].inexact))
		{
			add_cand(raw, &nraw, (SiftDimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_INT},.card = 3});
			continue;
		}
		if (int_dim(d) && (!sift_f2s_is_table(store) || !scan->stats[i].inexact))
		{
			uint32		card = 0;

			if (int_dim_card(scan, i, &card))
				add_cand(raw, &nraw, (SiftDimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_INT},.card = card});
			continue;
		}
		if (text_dim(d))
		{
			SiftDimStrItem items[SIFT_F2S_DIM_DICT_BUDGET];
			uint32		nitems = 0;
			const bool	plain = sift_f2s_plain_leaf(d);
			const bool	allow_wide = cfg->explicit_dims && plain && !wide_used;
			const uint32 cap = allow_wide ? SIFT_F2S_DIM_DICT_BUDGET : SIFT_F2S_DIM_MAX_CARD;
			const bool	exact = plain ? (!sift_f2s_is_table(store) || !scan->stats[i].inexact) : !scan->stats[i].inexact;
			const bool	sel_kex = is_jkey && scan->stats[i].present && scan->stats[i].absent;

			if (exact && str_dim_collect(scan, NULL, i, false, items, &nitems, cap) &&
				(nitems > 0 || (cfg->explicit_dims && plain)) && (!is_jkey || nitems >= 2 || !sel_kex))
			{
				SiftDimCand cand = sift_f2s_dim_build_dict_cand(i, items, nitems);

				cand.desc.wide_dict = nitems > SIFT_F2S_DIM_MAX_CARD;
				wide_used |= cand.desc.wide_dict;
				add_cand(raw, &nraw, cand);
				if (sel_kex && ndef_kex < SIFT_DIM_RAW_CAP)
					deferred_kex[ndef_kex++] = i;
			}
			else if (allow_wide && nitems == cap)
				wide_used = wide_omitted = true;
			else if (sel_kex)
				add_cand(raw, &nraw, (SiftDimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_KEY_EXISTS},.card = 2});
			continue;
		}
		if (is_jkey && scan->stats[i].present && scan->stats[i].absent)
		{
			add_cand(raw, &nraw, (SiftDimCand) {.desc = {.leaf = (int16) i,.kind = SIFT_SDIM_KEY_EXISTS},.card = 2});
			continue;
		}
		if (d->parent >= 0 && store->schema->cols[d->parent].kind == SIFT_COLK_GROUP &&
			d->kind == SIFT_COLK_SCALAR && d->store == SIFT_COLS_STR && d->type == SIFT_COLT_TEXT &&
			!sift_f2_def_map_key(d) && !scan->stats[d->parent].inexact && !scan->stats[i].inexact)
		{
			SiftDimStrItem items[SIFT_F2S_DIM_MAX_CARD];
			uint32		nitems = 0;

			if (str_dim_collect(scan, NULL, i, true, items, &nitems, SIFT_F2S_DIM_MAX_CARD))
				add_cand(raw, &nraw, sift_f2s_dim_build_arr_flags(i, items, nitems));
		}
	}
	for (int k = 0; k < ndef_kex && nraw < SIFT_DIM_RAW_CAP; k++)
		add_cand(raw, &nraw, (SiftDimCand) {.desc = {.leaf = (int16) deferred_kex[k],.kind = SIFT_SDIM_KEY_EXISTS},.card = 2});
	wide_omitted |= sift_f2s_dims_finalize(raw, nraw, cfg, spec, plan);
	if (cfg->explicit_dims && cfg->shape.ndims + wide_omitted != list_length(cfg->dims))
		unsupported_dims();
}

static bool
seed_old_dict(const SiftScopeMeta *old, uint32 nold, SiftDimStrItem *items, uint32 *nitems, SiftCDict *seen)
{
	bool		ok = true;

	sift_phase_visit(sift_resource_id(scope_refresh_part_local, seed_old_dict_visits, count));
	for (uint32 c = 0; c < nold && ok; c++)
	{
		char	   *owned = NULL;
		uint32		len;
		const char *s = sift_scope_dict_get(old, c, &len, &owned);

		ok = sift_f2s_dims_dict_add(seen, items, nitems, s, len) && *nitems == c + 1;
		if (owned != NULL)
			pfree(owned);
	}
	return ok;
}

bool
sift_f2s_dims_append(SiftF2ScopeParts *p, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan)
{
	const SiftScopeMeta *old = p->meta;
	SiftDimStrItem items[SIFT_F2S_DIM_DICT_BUDGET];
	uint32		nitems = 0;
	const uint32 nold = sift_scope_dict_count(old);
	MemoryContext cx = NULL;
	SiftCDict  *seen = NULL;

	sift_phase_visit(sift_resource_id(scope_refresh_incremental, f2s_dims_append_visits, count));
	for (int d = 0; d < spec->shape.ndims; d++)
	{
		const SiftScopeDimDesc *desc = &spec->dim_desc[d];

		if (desc->kind != SIFT_SDIM_DICT) continue;
		if (cx == NULL)
		{
			cx = AllocSetContextCreate(CurrentMemoryContext, "sift scope dim append", ALLOCSET_SMALL_SIZES);
			seen = sift_cdict_create(cx);
			if (!seed_old_dict(old, nold, items, &nitems, seen)) { MemoryContextDelete(cx); return false; }
		}
		if (!str_dim_scan(NULL, p, desc->leaf, false, items, &nitems, SIFT_F2S_DIM_DICT_BUDGET, seen)) { MemoryContextDelete(cx); return false; }
	}
	if (cx == NULL) return true;
	plan->dict_str = palloc_array(char *, nitems);
	plan->dict_len = palloc_array(uint32, nitems);
	for (uint32 c = 0; c < nitems; c++) { plan->dict_str[c] = items[c].s; plan->dict_len[c] = items[c].len; }
	plan->ndict = nitems;
	plan->lookup = seen;
	p->dim_plan = plan;
	if (plan->ndict > nold) { spec->append_dict = (const char *const *) plan->dict_str + nold; spec->append_dict_len = plan->dict_len + nold; spec->append_dict_n = plan->ndict - nold; }
	return true;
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
	cfg->shape.dim_bins = cfg->shape.bin_meas != 0 && (cfg->shape.ndims > 0 || cfg->shape.nrollups > 0);
}

static int
doc_present_leaf(const SiftF2Store *store, int leaf)
{
	const int	attno = store->schema->cols[leaf].attno;

	for (int i = store->att_first[attno]; i < store->ncols && store->schema->cols[i].attno == attno; i++)
		if (sift_col_def_is_present(&store->schema->cols[i]))
			return i;
	return -1;
}

bool
sift_f2s_dim_reads(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int leaf)
{
	const SiftColDef *d = &store->schema->cols[leaf];

	if (!sift_f2s_kept(store, cfg->spec, leaf) || (d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE | SIFT_COLD_LOSSY)) ||
		d->lanes > 1 || d->lane != 0)
		return false;
	if (sift_col_def_is_present(d))
		return store->spec.key_leaf != NULL;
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
		else if (desc->kind == SIFT_SDIM_KEY_EXISTS)
		{
			const int	pleaf = doc_present_leaf(p->store, desc->leaf);
			const int	pphys = pleaf >= 0 ? sift_f2s_slot_phys(p, s, pleaf) : -1;

			if (pphys >= 0)
				want[pphys] = true;
		}
	}
}

/* The stored canonical dictionary in code order, hashed: decoding resolves every local code against it without reading the summary again */
static SiftScopeDimPlan *
canon_plan_of(const SiftScopeMeta *meta, MemoryContext cx)
{
	MemoryContext prev = MemoryContextSwitchTo(cx);
	SiftScopeDimPlan *plan = palloc0_object(SiftScopeDimPlan);
	const uint32 n = sift_scope_dict_count(meta);

	sift_phase_visit(sift_resource_id(scope_refresh_incremental, canon_plan_of_visits, count));
	plan->lookup = sift_cdict_create(cx);
	plan->dict_str = palloc_array(char *, Max(n, 1));
	plan->dict_len = palloc_array(uint32, Max(n, 1));
	for (uint32 c = 0; c < n; c++)
	{
		char	   *owned = NULL;
		const char *s = sift_scope_dict_get(meta, c, &plan->dict_len[c], &owned);

		SIFT_INVARIANT(sift_cdict_intern(plan->lookup, s, plan->dict_len[c]) == c, "scope object: repeated dictionary string");
		plan->dict_str[c] = owned != NULL ? owned : pnstrdup(s, plan->dict_len[c]);
	}
	plan->ndict = n;
	MemoryContextSwitchTo(prev);
	return plan;
}

static const SiftScopeDimPlan *
canon_plan(SiftF2ScopeParts *p)
{
	if (p->dim_plan == NULL && p->meta != NULL)
		p->dim_plan = canon_plan_of(p->meta, GetMemoryChunkContext(p));
	return p->dim_plan;
}

static int64
lookup_canon_str(SiftF2ScopeParts *p, const char *s, uint32 len)
{
	const SiftScopeDimPlan *plan = canon_plan(p);

	return plan != NULL ? sift_f2s_plan_dict_find(plan, s, len) : -1;
}

static const char *
get_flag_str(SiftF2ScopeParts *p, uint32 code, uint32 *len)
{
	const SiftScopeDimPlan *plan = canon_plan(p);

	*len = 0;
	if (plan == NULL || code >= plan->ndict)
		return NULL;
	*len = plan->dict_len[code];
	return plan->dict_str[code];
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
decode_dict_dim(SiftF2ScopeParts *p, const SiftGranuleView *v, int phys, const uint16 *at, uint32 nsel)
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
decode_key_exists_dim(const SiftGranuleView *v, int phys, int pphys, const uint16 *at, uint32 nsel)
{
	const uint32 nr = v->hdr->nrows;
	bool	   *kp = sift_f2_decode_keyp(v, phys, nr);
	bool	   *pnl = NULL;
	int64	   *out = palloc(Max(nsel, 1) * sizeof(int64));

	if (pphys >= 0)
	{
		int64	   *pvals = palloc(Max(nr, 1) * sizeof(int64));

		pnl = palloc(Max(nr, 1) * sizeof(bool));
		sift_granule_ints(v, pphys, pvals, pnl);
		pfree(pvals);
	}
	for (uint32 i = 0; i < nsel; i++)
	{
		const uint32 row = at == NULL ? i : at[i];

		out[i] = (pnl != NULL && pnl[row]) ? SIFT_SCOPE_DIM_NULL : kp[row];
	}
	if (pnl != NULL)
		pfree(pnl);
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
decode_arr_flags_dim(SiftF2ScopeParts *p, const SiftGranuleView *v, int parent_phys, int phys,
					 const SiftScopeDimDesc *desc, const uint16 *at, uint32 nsel)
{
	const uint32 nr = v->hdr->nrows;
	int64	   *out = palloc0(Max(nsel, 1) * sizeof(int64));
	int64	   *lens = palloc(Max(nr, 1) * sizeof(int64));
	bool	   *lnl = palloc(Max(nr, 1) * sizeof(bool));
	uint32	   *eoff = palloc((nr + 1) * sizeof(uint32));
	const char *fstr[3] = {NULL, NULL, NULL};
	uint32		flen[3] = {0, 0, 0}, ne;

	sift_granule_ints(v, parent_phys, lens, lnl);
	eoff[0] = 0;
	for (uint32 r = 0; r < nr; r++)
		eoff[r + 1] = eoff[r] + (lnl[r] || lens[r] <= 0 ? 0 : (uint32) lens[r]);
	ne = eoff[nr];
	if (ne == 0 || desc->nflag_codes == 0)
		return out;
	for (uint8 b = 0; b < desc->nflag_codes; b++)
		fstr[b] = get_flag_str(p, desc->flag_codes[b], &flen[b]);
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
				{
					const int	pleaf = doc_present_leaf(p->store, desc->leaf);
					const int	pphys = pleaf >= 0 ? sift_f2s_slot_phys(p, s, pleaf) : -1;

					r->dim[d] = decode_key_exists_dim(v, phys, pphys, at, nsel);
					break;
				}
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
sift_f2s_dim_slab(SiftF2ScopeParts *p, const SiftRowBuf *rb, int row, int d)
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
			{
				const int	pleaf = doc_present_leaf(p->store, leaf);

				if (pleaf >= 0 && rb->isnull[pleaf][row])
					return SIFT_SCOPE_DIM_NULL;
				return sift_key_row_present(rb->isnull[leaf][row],
											rb->tag != NULL && rb->tag[leaf] != NULL ? rb->tag[leaf][row] : 0) ? 1 : 0;
			}
		case SIFT_SDIM_ARR_FLAGS:
			{
				const int	parent = p->store->schema->cols[leaf].parent;
				const char *fstr[3] = {NULL, NULL, NULL};
				uint32		flen[3] = {0, 0, 0};
				uint8		mask = 0;

				if (parent < 0 || !sift_rowbuf_is_group(rb, parent) || desc->nflag_codes == 0)
					return 0;
				for (uint8 b = 0; b < desc->nflag_codes; b++)
					fstr[b] = get_flag_str(p, desc->flag_codes[b], &flen[b]);
				for (uint32 e = rb->estart[parent][row]; e < rb->estart[parent][row + 1]; e++)
					if (!rb->isnull[leaf][e])
						mask |= match_flag_bits(rb->s[leaf][e], rb->slen[leaf][e], fstr, flen, desc->nflag_codes);
				return (int64) mask;
			}
	}
	return SIFT_SCOPE_DIM_NULL;
}

static bool
dim_slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, const SiftScopeDimDesc *desc)
{
	const SiftColDef *col = &p->store->schema->cols[desc->leaf];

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
	return true;
}

uint32
sift_f2s_dims_slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, uint32 want)
{
	const SiftF2ScopeCfg *sc = p->sc;
	uint32		exact = want;
	for (int d = 0; d < sc->shape.ndims; d++)
		if ((want >> d) & 1 && !dim_slab_exact(p, rb, &sc->dim_desc[d]))
			exact &= ~(UINT32_C(1) << d);
	return exact;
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
