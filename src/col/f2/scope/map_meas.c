#include "postgres.h"
#include "core/bounds.h"

#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "mb/pg_wchar.h"
#include "miscadmin.h"
#include "nodes/value.h"
#include "port/pg_bitutils.h"
#include "utils/tuplesort.h"

#include "col/f2/build/p1_summary.h"
#include "col/f2/cube/span.h"
#include "col/f2/f2.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/map_dispatch.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_leaf.h"
#include "col/f2/scope/map_meas.h"
#include "core/memtrack.h"
#include "table/f2/tbl.h"

typedef struct MapCount
{
	uint64		count;
	SiftScopeMapMeasure m;
} MapCount;

int
sift_f2s_map_key_leaf(const SiftF2Store *store, int val)
{
	const SiftColDef *d = &store->schema->cols[val];

	if (d->parent < 0 || store->schema->cols[d->parent].parent >= 0 ||
		d->kind != SIFT_COLK_SCALAR || (d->flags & SIFT_COLD_LOSSY) ||
		(d->type != SIFT_COLT_FLOAT4 && d->type != SIFT_COLT_FLOAT8 && (d->type < SIFT_COLT_INT2 || d->type > SIFT_COLT_INT8)))
		return -1;
	for (int k = 0; k < store->ncols; k++)
		if (store->schema->cols[k].parent == d->parent && sift_f2_def_map_key(&store->schema->cols[k]))
			return k;
	return -1;
}

bool
sift_f2s_maps_possible(const SiftF2Store *store, const SiftF2ScopeCfg *cfg)
{
	if (store->spec.parent == NULL || cfg->shape.nmeas == SIFT_SCOPE_MEAS_CAP)
		return false;
	for (int v = 0; v < store->ncols; v++)
		if (sift_f2s_map_key_leaf(store, v) >= 0 && sift_f2s_map_selected(store, cfg, v))
			return true;
	return false;
}

bool
sift_f2s_map_reads(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int leaf)
{
	if (store->spec.parent == NULL || cfg->shape.nmeas == SIFT_SCOPE_MEAS_CAP)
		return false;
	for (int v = 0; v < store->ncols; v++)
	{
		const int	key = sift_f2s_map_key_leaf(store, v);

		if (key >= 0 && (leaf == v || leaf == key || leaf == store->schema->cols[v].parent) && sift_f2s_map_selected(store, cfg, v))
			return true;
	}
	return false;
}

/* Binds the map measures of cfg from entry FROM on, after the ones bound already */
void
sift_f2s_maps_bind_from(SiftF2ScopeCfg *cfg, const SiftF2Store *store, int from)
{
	for (int i = from; i < cfg->map_meas->n; i++)
	{
		const SiftScopeMapMeasure *m = &cfg->map_meas->entry[i];

		const SiftColStore type = store->schema->cols[m->val_leaf].store;

		cfg->meas_leaf[m->slot] = m->val_leaf;
		if (type == SIFT_COLS_F4 || type == SIFT_COLS_F8)
			sift_mm_set(&cfg->shape.float_meas, m->slot);
		if (m->has_bins)
		{
			sift_mm_set(&cfg->shape.bin_meas, m->slot);
			cfg->bin_cut[m->slot][0] = m->bin_cut[0];
			cfg->bin_cut[m->slot][1] = m->bin_cut[1];
		}
		cfg->shape.nmeas++;
	}
}

static void
bind_maps(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMapMeasures *maps)
{
	cfg->map_meas = maps;
	sift_f2s_maps_bind_from(cfg, store, 0);
	cfg->dset_filter_meas = sift_dset_filter_pick(maps, cfg->list_meas);
	if (cfg->shape.ndsets > 0 && cfg->dset_filter_meas >= 0)
		cfg->shape.ndsets = 2;
}

bool
sift_f2s_bind_maps(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMapMeasures *maps)
{
	if (maps->n == 0)
		return true;
	if (maps->entry[0].slot != cfg->shape.nmeas)
		return false;
	for (int i = 0; i < maps->n; i++)
	{
		const SiftScopeMapMeasure *m = &maps->entry[i];

		if (m->val_leaf >= store->ncols || sift_f2s_map_key_leaf(store, m->val_leaf) != m->key_leaf ||
			!sift_f2s_kept(store, cfg->spec, m->val_leaf))
			return false;
	}
	bind_maps(cfg, store, maps);
	return true;
}

bool
sift_f2s_map_cuts_match(const SiftF2ScopeCfg *cfg, const SiftScopeMapMeasures *maps)
{
	for (int i = 0; i < maps->n; i++)
	{
		const SiftScopeMapMeasure *m = &maps->entry[i];
		const double *cut = sift_f2s_measure_cuts(cfg, m->val_leaf);

		if (m->has_bins != (cut != NULL) || (cut != NULL && (m->bin_cut[0] != cut[0] || m->bin_cut[1] != cut[1])))
			return false;
	}
	return true;
}

bool
sift_f2s_maps_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta)
{
	return sift_f2s_bind_maps(cfg, store, &meta->map_meas);
}

bool
sift_f2s_maps_match(const SiftF2ScopeCfg *cfg, const List *maps)
{
	const int	base = sift_f2s_base_measures(cfg);

	foreach_ptr(List, bind, maps)
	{
		const int	slot = intVal(linitial(bind));
		const SiftScopeMapMeasure *m;

		if (slot < base || slot >= cfg->shape.nmeas || cfg->map_meas == NULL || slot - base >= cfg->map_meas->n)
			return false;
		m = &cfg->map_meas->entry[slot - base];
		if (!m->key[0] || m->val_leaf + 1 != intVal(lsecond(bind)) || strcmp(m->key, strVal(lthird(bind))) != 0)
			return false;
	}
	return true;
}

void
sift_f2s_maps_sort_put(void *arg, const SiftScopeMapMeasure *m, uint64 count)
{
	union
	{
		int32		align;
		char		bytes[VARHDRSZ + sizeof(*m) + sizeof(count)];
	} row;

	SIFT_SCOPE_NOTE_MAP_SORT_PUT();
	SET_VARSIZE(row.bytes, sizeof(row.bytes));
	memcpy(VARDATA(row.bytes), m, sizeof(*m));
	memcpy(VARDATA(row.bytes) + sizeof(*m), &count, sizeof(count));
	tuplesort_putdatum(arg, PointerGetDatum(row.bytes), false);
}

static void
put_sentinel(SiftF2sMapSink sink, void *arg, int v, int key)
{
	const SiftScopeMapMeasure bad = {.slot = UINT16_MAX,.val_leaf = (uint16) v,.key_leaf = (uint16) key};

	sink(arg, &bad, 0);
}

static bool
put_key(SiftF2sMapSink sink, void *arg, const SiftScopeMapMeasure *m, const char *key, uint32 len, uint64 count)
{
	SiftScopeMapMeasure entry = *m;

	if (len == 0 || len >= sizeof(entry.key) || pg_encoding_verifymbstr(PG_UTF8, key, len) != len)
		return false;
	memcpy(entry.key, key, len);
	sink(arg, &entry, count);
	return true;
}

static bool
put_candidate(SiftF2sMapSink sink, void *arg, const SiftScopeMapMeasure *m, const SiftPartDict *dict, uint32 code, uint64 count)
{
	return put_key(sink, arg, m, dict->bytes + dict->off[code], dict->off[code + 1] - dict->off[code], count);
}

typedef bool (*MapKeyVisit) (void *arg, const char *str, uint32 len);
typedef bool (*MapGranuleVisit) (SiftF2ScopeParts *p, SiftPart *part, uint32 g, const bool *want,
								 int parent, int key, void *arg);

static bool
map_granule_loop(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int parent, int key, const char *cx_name,
				 MapGranuleVisit visit, void *arg)
{
	SiftPart   *part = sift_f2s_slot_part(p, s);
	bool	   *want = palloc0(part->hdr.ncols);
	bool		ok = true;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, cx_name);

	want[parent] = want[key] = true;
	for (uint32 off = 0; off < s->ng && ok; off++)
	{
		const uint32 g = s->phys_first + off;
		MemoryContext old = MemoryContextSwitchTo(cx);

		CHECK_FOR_INTERRUPTS();
		ok = visit(p, part, g, want, parent, key, arg);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
	}
	MemoryContextDelete(cx);
	pfree(want);
	return ok;
}

typedef struct MapKeyVisitArg
{
	MapKeyVisit visit;
	void	   *arg;
} MapKeyVisitArg;

static bool
visit_granule_keys(SiftF2ScopeParts *p, SiftPart *part, uint32 g, const bool *want, int parent, int key, void *arg)
{
	MapKeyVisitArg *a = arg;
	uint32		n;
	SiftStrCell *keys = sift_f2s_granule_elems(p->rel, part, g, want, parent, key, &n);

	for (uint32 e = 0; e < n; e++)
		if (keys[e].isnull || !a->visit(a->arg, keys[e].p, keys[e].len))
			return false;
	return true;
}

/* Visits the key of every element of the part of s, as long as visit returns true; false on a NULL key or when visit refuses one */
static bool
map_granule_keys(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int parent, int key, MapKeyVisit visit, void *arg)
{
	MapKeyVisitArg a = {.visit = visit,.arg = arg};

	return map_granule_loop(p, s, parent, key, "sift map complete granule", visit_granule_keys, &a);
}

typedef struct MapCountVisit
{
	int			n;
	char		key[SIFT_SCOPE_MEAS_CAP][SIFT_SCOPE_MAP_KEY_BYTES];
	uint64		count[SIFT_SCOPE_MEAS_CAP];
} MapCountVisit;

/* Counts the distinct keys of a part; a part with more of them than a summary has measure slots leaves the measure incomplete */
static bool
count_key(void *arg, const char *str, uint32 len)
{
	MapCountVisit *c = arg;
	int			i = 0;

	while (i < c->n && !(strlen(c->key[i]) == len && memcmp(c->key[i], str, len) == 0))
		i++;
	if (i == c->n)
	{
		if (c->n == SIFT_SCOPE_MEAS_CAP || len == 0 || len >= SIFT_SCOPE_MAP_KEY_BYTES || pg_encoding_verifymbstr(PG_UTF8, str, len) != len)
			return false;
		memcpy(c->key[c->n++], str, len);
	}
	c->count[i]++;
	return true;
}

static bool
count_part_keys(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int parent, int key, SiftF2sMapSink sink, void *arg, const SiftScopeMapMeasure *m)
{
	MapCountVisit *c = palloc0_object(MapCountVisit);
	bool		ok = map_granule_keys(p, s, parent, key, count_key, c);

	for (int i = 0; ok && i < c->n; i++)
		ok = put_key(sink, arg, m, c->key[i], strlen(c->key[i]), c->count[i]);
	pfree(c);
	return ok;
}

static int
element_cube(const SiftPreaggPart *pp, int leaf)
{
	for (int k = 0; pp != NULL && k < pp->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &pp->cube[k];

		if ((cd->flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS && cd->ndims == 1 &&
			cd->dim_kind[0] == SIFT_PDIM_DICT32 && cd->dim_leaf[0] == leaf)
			return k;
	}
	return -1;
}

typedef struct DictCountArg
{
	uint32		dict_n;
	uint64	   *counts;
	bool	   *inexact;
} DictCountArg;

static bool
count_granule_dict_codes(SiftF2ScopeParts *p, SiftPart *part, uint32 g, const bool *want,
						 int parent, int key, void *arg)
{
	DictCountArg *a = arg;
	SiftGranuleDesc gd;
	char	   *rec = sift_part_read_granule_cols(p->rel, part, g, want, &gd);
	SiftGranuleView gv = sift_granule_open_part(p->rel, part, rec, gd.data_len, &gd);
	/* check-memory: allow bounded by one granule (gd.nrows <= SIFT_GRANULE_ROWS) */
	int64	   *len = palloc(Max(gd.nrows, 1) * sizeof(int64));
	/* check-memory: allow bounded by one granule (gd.nrows <= SIFT_GRANULE_ROWS) */
	bool	   *ln = palloc(Max(gd.nrows, 1) * sizeof(bool));
	uint32		n = 0;
	uint32	   *codes;
	bool	   *knull;
	SiftGranuleDict d;

	sift_granule_ints(&gv, parent, len, ln);
	for (uint32 r = 0; r < gd.nrows; r++)
		n += ln[r] ? 0U : (uint32) len[r];
	if (n == 0)
		return true;
	codes = palloc(n * sizeof(*codes));
	knull = palloc(n * sizeof(*knull));
	if (!sift_granule_str_codes(&gv, key, codes, knull, &d) || !d.part)
		return false;
	for (uint32 e = 0; e < n; e++)
		if (!knull[e] && codes[e] < a->dict_n)
			a->counts[codes[e]]++;
		else
			*a->inexact = true;
	return true;
}

static bool
count_part_dict_keys(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int parent, int key,
					 const SiftPartDict *dict, uint64 *counts, bool *inexact)
{
	DictCountArg a = {.dict_n = dict->n,.counts = counts,.inexact = inexact};

	return map_granule_loop(p, s, parent, key, "sift map count granule", count_granule_dict_codes, &a);
}

void
sift_f2s_maps_count(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftF2sMapSink sink, void *arg)
{
	SiftPart   *part = sift_f2s_slot_part(p, s);
	const SiftPreaggPart *pp = sift_preagg_part_open(p->rel, part);

	for (int v = 0; v < p->store->ncols; v++)
	{
		const int	key = sift_f2s_map_key_leaf(p->store, v);
		const int	parent = key >= 0 ? p->store->schema->cols[v].parent : -1;
		const SiftScopeMapMeasure m = {.val_leaf = v,.key_leaf = key};
		const int	k = key >= 0 ? phys_direct(p, s, key) : -1;
		const int	vp = key >= 0 ? phys_direct(p, s, v) : -1;
		const int	pp_phys = key >= 0 ? phys_direct(p, s, parent) : -1;
		const SiftPartDict *dict;
		int			cube;
		bool		covered = false;
		uint64	   *counts = NULL;
		bool		inexact = false;

		if (k < 0 || !sift_f2s_map_selected(p->store, p->sc, v) || vp < 0)
			continue;
		if (pp_phys < 0 || !sift_f2s_slot_leaf_exact(p, s, pp_phys) ||
			!sift_f2s_slot_leaf_exact(p, s, k) || !sift_f2s_slot_leaf_exact(p, s, vp))
			inexact = true;
		dict = sift_part_dict_load(p->rel, part, k, SIFT_DICT_KIND_STR);
		if (dict == NULL)
		{
			if (inexact || !count_part_keys(p, s, pp_phys, k, sink, arg, &m))
				put_sentinel(sink, arg, v, key);
			continue;
		}
		/* check-memory: allow bounded by one part string dictionary (dict->n) */
		counts = dict->n > 0 ? palloc0((Size) dict->n * sizeof(*counts)) : NULL;
		cube = element_cube(pp, k);
		if (cube >= 0)
			covered = sift_f2s_map_accum_cells(p->rel, pp, cube, dict->n, counts, &inexact);
		if (!covered && !inexact && dict->n > 0 && dict->n <= SIFT_SCOPE_MEAS_CAP)
		{
			for (uint32 code = 0; code < dict->n; code++)
				counts[code] = 1;
			covered = true;
		}
		if (!covered && dict->n > 0 && pp_phys >= 0)
			covered = count_part_dict_keys(p, s, pp_phys, k, dict, counts, &inexact);
		if (!covered && dict->n > 0)
			inexact = true;
		for (uint32 code = 0; code < dict->n; code++)
			if (!put_candidate(sink, arg, &m, dict, code, covered ? counts[code] : 1))
				inexact = true;
		if (counts != NULL)
			pfree(counts);
		if (inexact)
			put_sentinel(sink, arg, v, key);
	}
}

static int
rank_cmp(const MapCount *a, const MapCount *b)
{
	if (a->count != b->count)
		return a->count > b->count ? -1 : 1;
	if (a->m.val_leaf != b->m.val_leaf)
		return a->m.val_leaf < b->m.val_leaf ? -1 : 1;
	return strcmp(a->m.key, b->m.key);
}

static void
rank_add(MapCount *top, int *n, int cap, const MapCount *candidate)
{
	int			i = 0;

	while (i < *n && rank_cmp(candidate, &top[i]) >= 0)
		i++;
	if (i == cap)
		return;
	*n = Min(*n + 1, cap);
	memmove(&top[i + 1], &top[i], (*n - i - 1) * sizeof(*top));
	top[i] = *candidate;
}

typedef struct MapLeafState
{
	uint16		val_leaf;
	uint32		distinct;
	bool		inexact;
} MapLeafState;

static MapLeafState *
leaf_state_for(MapLeafState *st, int *nst, int cap, uint16 val_leaf, bool *ovf)
{
	for (int i = 0; i < *nst; i++)
		if (st[i].val_leaf == val_leaf)
			return &st[i];
	if (*nst >= cap)
	{
		*ovf = true;
		return NULL;
	}
	st[*nst] = (MapLeafState) {.val_leaf = val_leaf};
	return &st[(*nst)++];
}

static int
rank_candidates(Tuplesortstate *sort, MapCount *top, int cap, MapLeafState *st, int *nst, bool *st_ovf)
{
	MapCount	cur = {0};
	Datum		d;
	bool		isnull, have = false;
	int			n = 0;

	*nst = 0;
	*st_ovf = false;
	tuplesort_performsort(sort);
	while (tuplesort_getdatum(sort, true, false, &d, &isnull, NULL))
	{
		const char *bytes = VARDATA_ANY(DatumGetPointer(d));
		MapCount	next;

		memcpy(&next.m, bytes, sizeof(next.m));
		memcpy(&next.count, bytes + sizeof(next.m), sizeof(next.count));
		if (next.m.slot == UINT16_MAX)
		{
			MapLeafState *ls = leaf_state_for(st, nst, SIFT_SCOPE_MEAS_CAP, next.m.val_leaf, st_ovf);

			if (ls != NULL)
				ls->inexact = true;
			continue;
		}
		if (have && (next.m.val_leaf != cur.m.val_leaf || strcmp(next.m.key, cur.m.key) != 0))
		{
			MapLeafState *ls = leaf_state_for(st, nst, SIFT_SCOPE_MEAS_CAP, cur.m.val_leaf, st_ovf);

			if (ls != NULL)
				ls->distinct++;
			rank_add(top, &n, cap, &cur);
			cur.count = 0;
		}
		cur.count += next.count;
		cur.m = next.m;
		have = true;
	}
	if (have)
	{
		MapLeafState *ls = leaf_state_for(st, nst, SIFT_SCOPE_MEAS_CAP, cur.m.val_leaf, st_ovf);

		if (ls != NULL)
			ls->distinct++;
		rank_add(top, &n, cap, &cur);
	}
	return n;
}

Tuplesortstate *
sift_f2s_maps_sort(const SiftF2ScopeCfg *cfg)
{
	return tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, sift_f2s_build_mem(cfg) / 8 / 1024, NULL, TUPLESORT_NONE);
}

static void
finish_maps_pick(MapCount *top, int n, const MapLeafState *st, int nst, bool st_ovf,
				 const SiftF2Store *store, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps)
{
	sift_phase_visit(sift_resource_id(scope_refresh_incremental, finish_maps_pick_visits, count));
	for (int i = 0; i < n; i++)
	{
		uint32		picked = 0;
		const MapLeafState *ls = NULL;

		for (int j = 0; j < n; j++)
			if (top[j].m.val_leaf == top[i].m.val_leaf)
				picked++;
		for (int s = 0; s < nst && ls == NULL; s++)
			if (st[s].val_leaf == top[i].m.val_leaf)
				ls = &st[s];
		top[i].m.slot = cfg->shape.nmeas + i;
		top[i].m.complete = (!st_ovf && ls != NULL && !ls->inexact && ls->distinct == picked) ? 1 : 0;
		const double *cut = sift_f2s_measure_cuts(cfg, top[i].m.val_leaf);

		top[i].m.has_bins = cut != NULL;
		if (cut != NULL)
			memcpy(top[i].m.bin_cut, cut, sizeof(top[i].m.bin_cut));
		maps->entry[maps->n++] = top[i].m;
	}
	if (cfg->owner != NULL && cfg->spec != NULL && !sift_f2s_lists_possible(store, cfg))
		for (int i = 0; i < n && cfg->shape.nmeas + maps->n < SIFT_SCOPE_MEAS_CAP; i++)
		{
			SiftScopeMapMeasure spare = maps->entry[i];

			for (int j = 0; j < i; j++)
				if (maps->entry[j].val_leaf == spare.val_leaf)
					spare.complete = false;
			if (!spare.complete)
				continue;
			spare.slot = cfg->shape.nmeas + maps->n;
			memset(spare.key, 0, sizeof(spare.key));
			maps->entry[maps->n++] = spare;
		}
	maps->built_n = maps->n;
	bind_maps(cfg, store, maps);
}

void
sift_f2s_maps_pick(Tuplesortstate *sort, const SiftF2Store *store, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps)
{
	MapCount	top[SIFT_SCOPE_MEAS_CAP];
	MapLeafState st[SIFT_SCOPE_MEAS_CAP];
	int			nst = 0;
	bool		st_ovf = false;
	int			n = rank_candidates(sort, top, SIFT_SCOPE_MEAS_CAP - cfg->shape.nmeas, st, &nst, &st_ovf);

	tuplesort_end(sort);
	finish_maps_pick(top, n, st, nst, st_ovf, store, cfg, maps);
}

bool
sift_f2s_maps_from_p1(const SiftF2Store *store, const SiftBuildSharedCodecs *codecs, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps)
{
	MapCount	top[SIFT_SCOPE_MEAS_CAP];
	MapLeafState st[SIFT_SCOPE_MEAS_CAP];
	int			nst = 0;
	int			n = 0;
	int			cap;
	bool		st_ovf = false;

	memset(maps, 0, sizeof(*maps));
	if (!sift_f2s_maps_possible(store, cfg))
		return true;
	if (codecs == NULL || codecs->scope_cols == NULL || codecs->ncols != store->ncols)
		return false;
	cap = SIFT_SCOPE_MEAS_CAP - cfg->shape.nmeas;
	for (int v = 0; v < store->ncols; v++)
	{
		const int	key = sift_f2s_map_key_leaf(store, v);
		const int	parent = key >= 0 ? store->schema->cols[v].parent : -1;
		const SiftP1ScopeCol *kc;
		MapLeafState *ls;

		if (key < 0 || !sift_f2s_map_selected(store, cfg, v))
			continue;
		kc = &codecs->scope_cols[key];
		if (kc->dict_overflow)
			return false;
		ls = leaf_state_for(st, &nst, SIFT_SCOPE_MEAS_CAP, (uint16) v, &st_ovf);
		if (ls != NULL && (codecs->scope_cols[v].has_exc || kc->has_exc ||
						   (parent >= 0 && codecs->scope_cols[parent].has_exc)))
			ls->inexact = true;
		if (codecs->dicts[key] == NULL)
			continue;
		for (uint32 code = 0; code < kc->dict_n; code++)
		{
			const char *kstr = kc->dict_str[code];
			const uint32 klen = kc->dict_len[code];
			const uint64 freq = kc->dict_freq[code];
			MapCount	cand = {0};

			if (freq == 0)
				continue;
			if (klen == 0 || klen >= sizeof(cand.m.key) || pg_encoding_verifymbstr(PG_UTF8, kstr, (int) klen) != (int) klen)
			{
				if (ls != NULL)
					ls->inexact = true;
				continue;
			}
			if (ls != NULL)
				ls->distinct++;
			cand.count = freq;
			cand.m.val_leaf = (uint16) v;
			cand.m.key_leaf = (uint16) key;
			memcpy(cand.m.key, kstr, klen);
			rank_add(top, &n, cap, &cand);
		}
	}
	finish_maps_pick(top, n, st, nst, st_ovf, store, cfg, maps);
	return true;
}

void
sift_f2s_maps_infer(SiftScopeCursor *scan, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps)
{
	Tuplesortstate *sort;

	if (!sift_f2s_maps_possible(scan->store, cfg))
		return;
	sort = sift_f2s_maps_sort(cfg);
	for (uint32 i = 0; i < scan->input->nparts; i++)
	{
		SiftF2ScopeParts *p = sift_f2s_cursor_part(scan, i);
		MemoryContext old = MemoryContextSwitchTo(scan->cx);

		sift_f2s_maps_count(p, p->s, sift_f2s_maps_sort_put, sort);
		MemoryContextSwitchTo(old);
	}
	sift_f2s_maps_pick(sort, scan->store, cfg, maps);
}

void
sift_f2s_maps_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftMeasMask map_mask, bool *want)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;

	for (int i = 0; maps != NULL && i < maps->n; i++)
	{
		int			parent, key, val;

		if (!sift_mm_test(map_mask, maps->entry[i].slot))
			continue;
		if (map_phys(p, s, &maps->entry[i], &parent, &key, &val))
			want[parent] = want[key] = want[val] = true;
	}
}

bool
sift_f2s_map_part_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasure *m)
{
	int			parent, key, val;

	return map_phys(p, s, m, &parent, &key, &val) &&
		sift_f2s_slot_leaf_exact(p, s, parent) && sift_f2s_slot_leaf_exact(p, s, key) && sift_f2s_slot_leaf_exact(p, s, val);
}

SiftStrCell *
sift_f2s_granule_elems(Relation rel, SiftPart *part, uint32 g, const bool *want, int parent, int child, uint32 *n_out)
{
	SiftGranuleDesc gd;
	char	   *rec = sift_part_read_granule_cols(rel, part, g, want, &gd);
	SiftGranuleView v = sift_granule_open_part(rel, part, rec, gd.data_len, &gd);
	/* check-memory: allow bounded by one granule (gd.nrows <= SIFT_GRANULE_ROWS) */
	int64	   *len = palloc(Max(gd.nrows, 1) * sizeof(int64));
	/* check-memory: allow bounded by one granule (gd.nrows <= SIFT_GRANULE_ROWS) */
	bool	   *ln = palloc(Max(gd.nrows, 1) * sizeof(bool));
	uint32		n = 0;
	SiftStrCell *cells;

	sift_granule_ints(&v, parent, len, ln);
	for (uint32 r = 0; r < gd.nrows; r++)
		n += ln[r] ? 0U : (uint32) len[r];
	cells = palloc(Max(n, 1) * sizeof(*cells));
	if (n > 0)
		sift_granule_strs(&v, child, cells);
	*n_out = n;
	return cells;
}
static bool
grow_key(SiftScopeMapMeasures *maps, const SiftScopeMapMeasure *rep, const char *str, uint32 len)
{
	const uint16 slot = maps->entry[maps->n - 1].slot + 1;
	SiftScopeMapMeasure *m = &maps->entry[maps->n];

	if (slot >= SIFT_SCOPE_MEAS_CAP)
		return false;
	*m = *rep;
	m->slot = slot;
	memset(m->key, 0, sizeof(m->key));
	memcpy(m->key, str, len);
	memcpy(maps->slot_cut[slot], m->bin_cut, sizeof(m->bin_cut));
	maps->n++;
	return true;
}

static bool
map_key(const SiftScopeMapMeasures *maps, const SiftScopeMapMeasure *rep, const char *str, uint32 len, SiftScopeMapMeasures *append)
{
	sift_phase_visit(sift_resource_id(scope_refresh_incremental, map_key_visits, count));
	if (maps_have_key(maps, rep->val_leaf, str, len))
		return true;
	if (append == NULL || !len || len >= sizeof(rep->key) || pg_encoding_verifymbstr(PG_UTF8, str, len) != len)
		return false;
	for (int i = 0; i < append->n; i++)
		if (append->entry[i].val_leaf == rep->val_leaf && !append->entry[i].key[0])
		{
			memcpy(append->entry[i].key, str, len);
			return true;
		}
	return grow_key(append, rep, str, len);
}
typedef struct MapAppendVisit
{
	const SiftScopeMapMeasures *maps;
	const SiftScopeMapMeasure *rep;
	SiftScopeMapMeasures *append;
} MapAppendVisit;

static bool
append_key(void *arg, const char *str, uint32 len)
{
	const MapAppendVisit *a = arg;

	return map_key(a->maps, a->rep, str, len, a->append);
}

static bool
map_part_leaf_complete(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasures *maps, const SiftScopeMapMeasure *rep, SiftScopeMapMeasures *append)
{
	int			parent, key, val;
	const SiftPartDict *d;

	if (!map_phys(p, s, rep, &parent, &key, &val) || !sift_f2s_slot_leaf_exact(p, s, parent) ||
		!sift_f2s_slot_leaf_exact(p, s, key) || !sift_f2s_slot_leaf_exact(p, s, val))
		return false;
	d = sift_part_dict_load(p->rel, sift_f2s_slot_part(p, s), key, SIFT_DICT_KIND_STR);
	if (d == NULL)
	{
		MapAppendVisit a = {.maps = maps,.rep = rep,.append = append};

		return map_granule_keys(p, s, parent, key, append_key, &a);
	}
	for (uint32 c = 0; c < d->n; c++)
		if (!map_key(maps, rep, d->bytes + d->off[c], d->off[c + 1] - d->off[c], append))
			return false;
	return true;
}

bool
sift_f2s_maps_slot_complete(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;

	if (s < p->s + p->n)
		return true;
	for (int i = 0; maps != NULL && i < maps->n; i++)
	{
		const SiftScopeMapMeasure *m = &maps->entry[i];
		bool		first = true;

		if (!sift_mm_test(p->map_meas, m->slot))
			continue;
		for (int j = 0; j < i && first; j++)
			if (sift_mm_test(p->map_meas, maps->entry[j].slot) && maps->entry[j].val_leaf == m->val_leaf)
				first = false;
		if (first && (!m->complete || !map_part_leaf_complete(p, s, maps, m, NULL)))
			return false;
	}
	return true;
}

bool
sift_f2s_maps_append(SiftF2ScopeParts *p, SiftScopeMapMeasures *maps)
{
	SiftScopeMapMeasures *append = p->meta->list_meas.n == 0 ? maps : NULL;

	sift_phase_visit(sift_resource_id(scope_refresh_incremental, f2s_maps_append_visits, count));
	for (int s = p->n - 1; s >= 0 && p->s[s].base >= p->meta->hdr.total_granules; s--)
		for (int i = 0; i < maps->n; i++)
		{
			SiftScopeMapMeasure *m = &maps->entry[i];
			bool		first = true;

			for (int j = 0; j < i && first; j++)
				first = maps->entry[j].val_leaf != m->val_leaf;
			if (first && m->complete && !map_part_leaf_complete(p, &p->s[s], maps, m, append))
				return false;
		}
	return true;
}
