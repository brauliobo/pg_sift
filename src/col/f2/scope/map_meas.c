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

static void
bind_maps(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMapMeasures *maps)
{
	cfg->map_meas = maps;
	for (int i = 0; i < maps->n; i++)
	{
		const SiftScopeMapMeasure *m = &maps->entry[i];

		const SiftColStore type = store->schema->cols[m->val_leaf].store;

		cfg->meas_leaf[m->slot] = m->val_leaf;
		if (type == SIFT_COLS_F4 || type == SIFT_COLS_F8)
			cfg->shape.float_meas |= 1U << m->slot;
		if (m->has_bins)
		{
			cfg->shape.bin_meas |= 1U << m->slot;
			cfg->bin_cut[m->slot][0] = m->bin_cut[0];
			cfg->bin_cut[m->slot][1] = m->bin_cut[1];
		}
		cfg->shape.nmeas++;
	}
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

static int
phys_direct(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf)
{
	const int	phys = sift_f2s_slot_phys(p, s, leaf);

	return s->map == NULL || s->map->mode[leaf] == SIFT_CMAP_DIRECT ? phys : -1;
}

void
sift_f2s_maps_sort_put(void *arg, const SiftScopeMapMeasure *m, uint64 count)
{
	union
	{
		int32		align;
		char		bytes[VARHDRSZ + sizeof(*m) + sizeof(count)];
	} row;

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
put_candidate(SiftF2sMapSink sink, void *arg, const SiftScopeMapMeasure *m, const SiftPartDict *dict, uint32 code, uint64 count)
{
	const char *key = dict->bytes + dict->off[code];
	const uint32 len = dict->off[code + 1] - dict->off[code];
	SiftScopeMapMeasure entry = *m;

	if (len == 0 || len >= sizeof(entry.key) || pg_encoding_verifymbstr(PG_UTF8, key, len) != len)
		return false;
	memcpy(entry.key, key, len);
	sink(arg, &entry, count);
	return true;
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

static bool
put_cells(Relation rel, const SiftPreaggPart *pp, int cube, SiftF2sMapSink sink, void *arg, const SiftScopeMapMeasure *m, const SiftPartDict *dict, bool *inexact)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[cube];
	bool		covered = false;

	for (uint32 g = 0; g < pp->hdr.ngranules; g++)
	{
		SiftPreaggGran gran;

		CHECK_FOR_INTERRUPTS();
		sift_preagg_gran_read(rel, pp, cube, g, &gran);
		covered |= gran.ncells != 0;
		for (uint32 i = 0; i < gran.ncells; i++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran.cells, i);

			if (grp->row_count > 0 && grp->dim_null_mask == 0 && grp->keys[0] >= 0 && grp->keys[0] < dict->n)
			{
				if (!put_candidate(sink, arg, m, dict, grp->keys[0], grp->row_count))
					*inexact = true;
			}
			else if (grp->row_count > 0)
				*inexact = true;
		}
		pfree(gran.cells);
	}
	return covered;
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
		uint64		count;
		bool		inexact = false;

		if (k < 0 || !sift_f2s_map_selected(p->store, p->sc, v) || vp < 0)
			continue;
		if (pp_phys < 0 || !sift_f2s_slot_leaf_exact(p, s, pp_phys) ||
			!sift_f2s_slot_leaf_exact(p, s, k) || !sift_f2s_slot_leaf_exact(p, s, vp))
			inexact = true;
		dict = sift_part_dict_load(p->rel, part, k, SIFT_DICT_KIND_STR);
		if (dict == NULL)
		{
			for (uint32 g = 0; !inexact && g < s->ng; g++)
				if (sift_f2s_slot_zone(p, s, key, g).nnull < sift_f2s_slot_gdesc(p, s, g)->nrows)
					inexact = true;
			if (inexact)
				put_sentinel(sink, arg, v, key);
			continue;
		}
		cube = element_cube(pp, k);
		count = cube >= 0 && put_cells(p->rel, pp, cube, sink, arg, &m, dict, &inexact) ? 0 : 1;
		for (uint32 code = 0; code < dict->n; code++)
			if (!put_candidate(sink, arg, &m, dict, code, count))
				inexact = true;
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

static int
parent_leaf(const SiftF2ScopeParts *p, const SiftScopeMapMeasure *m)
{
	return p->store->schema->cols[m->val_leaf].parent;
}

static bool
map_phys(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasure *m, int *parent, int *key, int *val)
{
	*parent = phys_direct(p, s, parent_leaf(p, m));
	*key = phys_direct(p, s, m->key_leaf);
	*val = phys_direct(p, s, m->val_leaf);
	return *parent >= 0 && *key >= 0 && *val >= 0;
}

void
sift_f2s_maps_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 map_mask, bool *want)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;

	for (int i = 0; maps != NULL && i < maps->n; i++)
	{
		int			parent, key, val;

		if (!(map_mask >> maps->entry[i].slot & 1))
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

static bool
maps_have_key(const SiftScopeMapMeasures *maps, uint16 val_leaf, const char *s, uint32 len)
{
	if (len == 0)
		return false;
	for (int i = 0; i < maps->n; i++)
	{
		const SiftScopeMapMeasure *m = &maps->entry[i];

		if (m->val_leaf == val_leaf && strlen(m->key) == len && memcmp(m->key, s, len) == 0)
			return true;
	}
	return false;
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
	return false;
}
static bool
map_granule_keys_in(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasures *maps,
					const SiftScopeMapMeasure *rep, int parent, int key, SiftScopeMapMeasures *append)
{
	SiftPart   *part = sift_f2s_slot_part(p, s);
	bool	   *want = palloc0(part->hdr.ncols);
	bool		ok = true;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift map complete granule");

	want[parent] = want[key] = true;
	for (uint32 g = 0; g < s->ng && ok; g++)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);
		uint32		n;
		SiftStrCell *keys = sift_f2s_granule_elems(p->rel, part, g, want, parent, key, &n);

		for (uint32 e = 0; e < n && ok; e++)
			ok = !keys[e].isnull && map_key(maps, rep, keys[e].p, keys[e].len, append);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
	}
	MemoryContextDelete(cx);
	return ok;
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
		return map_granule_keys_in(p, s, maps, rep, parent, key, append);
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

		if (!((p->map_meas >> m->slot) & 1))
			continue;
		for (int j = 0; j < i && first; j++)
			if (((p->map_meas >> maps->entry[j].slot) & 1) && maps->entry[j].val_leaf == m->val_leaf)
				first = false;
		if (first && (!m->complete || !map_part_leaf_complete(p, s, maps, m, NULL)))
			return false;
	}
	return true;
}

bool
sift_f2s_maps_append(SiftF2ScopeParts *p, SiftScopeMapMeasures *maps)
{
	sift_phase_visit(sift_resource_id(scope_refresh_incremental, f2s_maps_append_visits, count));
	for (int s = p->n - 1; s >= 0 && p->s[s].base >= p->meta->hdr.total_granules; s--)
		for (int i = 0; i < maps->n; i++)
		{
			SiftScopeMapMeasure *m = &maps->entry[i];
			bool		first = true;

			for (int j = 0; j < i && first; j++)
				first = maps->entry[j].val_leaf != m->val_leaf;
			if (first && m->complete && !map_part_leaf_complete(p, &p->s[s], maps, m, maps))
				return false;
		}
	return true;
}

int32
sift_scope_dict_code(uint32 n, const uint32 *off, const char *bytes, const char *key)
{
	const uint32 len = strlen(key);
	uint32		lo = 0, hi = n;

	while (lo < hi)
	{
		const uint32 mid = (lo + hi) / 2;
		const uint32 size = off[mid + 1] - off[mid];
		int			cmp = memcmp(bytes + off[mid], key, Min(size, len));

		if (cmp == 0)
			cmp = (size > len) - (size < len);
		if (cmp == 0)
			return (int32) mid;
		if (cmp < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return -1;
}

static void
decode_values(const SiftGranuleView *v, SiftMapProjection *proj, uint32 slots, uint32 n, uint32 float_meas)
{
	while (slots != 0)
	{
		const int	slot = pg_rightmost_one_pos32(slots);
		const int	val = proj[slot].val;
		int64	   *values = palloc(n * sizeof(int64));
		bool	   *nulls = palloc(n * sizeof(bool));

		if (float_meas >> slot & 1)
			sift_granule_f8(v, val, (double *) values, nulls);
		else
			sift_granule_ints(v, val, values, nulls);
		for (uint32 rest = slots; rest != 0; rest &= rest - 1)
		{
			const int	j = pg_rightmost_one_pos32(rest);

			if (proj[j].val == val)
			{
				proj[j].values = values;
				proj[j].nulls = nulls;
				slots &= ~(1U << j);
			}
		}
	}
}

static void
project_rows(const SiftScopeRows *r, const uint16 *at, const uint32 *eoff, const SiftStrCell *keys, const uint32 *code,
			 const bool *key_null, const MapDispatch *dispatch, const SiftMapProjection *proj, uint32 slots)
{
#ifdef SIFT_TESTING
	uint64		probes = 0;
	uint32		elements = 0;
#endif
	for (uint32 i = 0; i < r->n; i++)
	{
		const uint32 row = at == NULL ? i : at[i];

#ifdef SIFT_TESTING
		elements += eoff[row + 1] - eoff[row];
#endif
		for (uint32 e = eoff[row]; e < eoff[row + 1]; e++)
		{
			if (code != NULL ? key_null[e] : keys[e].isnull)
				continue;
			const uint32 bucket = code != NULL ? map_bucket(code[e]) : string_bucket(keys[e].p, keys[e].len);
			uint32		candidates = dispatch->bucket[bucket] & slots;

#ifdef SIFT_TESTING
			probes++;
#endif
			for (; candidates != 0; candidates &= candidates - 1)
			{
				const SiftMapProjection *m = &proj[pg_rightmost_one_pos32(candidates)];
				const bool	match = code != NULL ? code[e] == (uint32) m->code :
					keys[e].len == m->key_len && memcmp(keys[e].p, m->m->key, keys[e].len) == 0;

#ifdef SIFT_TESTING
				probes++;
#endif
				if (match && !m->nulls[e])
				{
					m->out[i] = m->values[e];
					m->out_null[i] = false;
				}
			}
		}
	}
#ifdef SIFT_TESTING
	elog(DEBUG1, "sift scope map probes %s %d %u " UINT64_FORMAT, code != NULL ? "codes" : "bytes", pg_popcount32(slots), elements, probes);
#endif
}

static void
decode_group(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, int parent, int key, SiftMapProjection *proj, uint32 slots,
			 const uint16 *at, const SiftScopeRows *r)
{
	const uint32 nr = v->hdr->nrows;
	int64	   *len = palloc(nr * sizeof(int64));
	bool	   *len_null = palloc(nr * sizeof(bool));
	uint32	   *eoff = palloc((nr + 1) * sizeof(uint32));
	SiftStrCell *keys = NULL;
	uint32	   *code;
	bool	   *key_null;
	SiftGranuleDict d;
	MapDispatch local = {0};
	const MapDispatch *dispatch;
	uint32		n;

	sift_granule_ints(v, parent, len, len_null);
	eoff[0] = 0;
	for (uint32 row = 0; row < nr; row++)
		eoff[row + 1] = eoff[row] + (len_null[row] ? 0 : len[row]);
	n = eoff[nr];
	if (n == 0)
		return;
	code = palloc(n * sizeof(uint32));
	key_null = palloc(n * sizeof(bool));
	if (!sift_granule_str_codes(v, key, code, key_null, &d))
	{
		code = NULL;
		keys = palloc(n * sizeof(*keys));
		sift_granule_strs(v, key, keys);
		dispatch = sift_f2s_map_strings(p);
	}
	else if (d.part)
		dispatch = s->map_codes;
	else
	{
		sift_f2s_map_local_codes(&local, &d, proj, slots);
		dispatch = &local;
	}
	decode_values(v, proj, slots, n, p->sc->shape.float_meas);
	project_rows(r, at, eoff, keys, code, key_null, dispatch, proj, slots);
}

void
sift_f2s_maps_decode(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, uint32 map_mask, SiftScopeRows *r)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;
	uint32		done = 0;

	for (int i = 0; maps != NULL && i < maps->n; i++)
	{
		const int	group = parent_leaf(p, &maps->entry[i]);
		SiftMapProjection proj[SIFT_SCOPE_MEAS_CAP];
		uint32		slots = 0;
		int			parent = -1, key = -1;

		if ((done >> i & 1) || !(map_mask >> maps->entry[i].slot & 1))
			continue;
		for (int j = i; j < maps->n; j++)
		{
			const SiftScopeMapMeasure *m = &maps->entry[j];
			int64	   *out;
			uint8	   *nulls;
			int			g, k, val;
			int32		code = -1;

			if (parent_leaf(p, m) != group || !(map_mask >> m->slot & 1))
				continue;
			done |= 1U << j;
			r->meas[m->slot] = out = palloc0(Max(r->n, 1) * sizeof(*out));
			r->meas_null[m->slot] = nulls = palloc(Max(r->n, 1));
			memset(nulls, 1, r->n);
			if (!m->key[0] || !map_phys(p, s, m, &g, &k, &val))
				continue;
			if ((v->hdr->chunks[k + 1].enc & (SIFT_ENC_MASK | SIFT_ENC_PART_DICT)) == (SIFT_CENC_DICT_CODE | SIFT_ENC_PART_DICT))
			{
				code = sift_f2s_map_part_code(p, s, m, k);
				if (code < 0)
					continue;
			}
			parent = g;
			key = k;
			slots |= 1U << m->slot;
			proj[m->slot] = (SiftMapProjection) {.m = m,.val = val,.code = code,.key_len = strlen(m->key),.out = out,.out_null = nulls};
		}
		if (slots != 0)
			decode_group(p, s, v, parent, key, proj, slots, at, r);
	}
}

static bool
slab_tag_exact(uint8 tag)
{
	return tag == 0 || tag == SIFT_COLTAG_JNULL;
}

static bool
map_slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, const SiftScopeMapMeasure *m, const SiftScopeSpan *span)
{
	const int	parent = parent_leaf(p, m);
	const int	tl = p->sc->time_leaf;

	if (!sift_rowbuf_is_group(rb, parent))
		return false;
	for (int r = 0; r < rb->n; r++)
	{
		if (!span->all && tl >= 0 && (rb->isnull[tl][r] || !sift_scope_span_has(span, sift_scope_scale_time(rb->i[tl][r], p->sc->time_unit), false)))
			continue;
		if (!slab_tag_exact(rb->tag[parent][r]))
			return false;
		for (uint32 e = rb->estart[parent][r]; e < rb->estart[parent][r + 1]; e++)
			if (!slab_tag_exact(rb->tag[m->key_leaf][e]) || !slab_tag_exact(rb->tag[m->val_leaf][e]))
				return false;
	}
	return true;
}

uint32
sift_f2s_maps_slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, uint32 want, const SiftScopeSpan *span)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;
	uint32		exact = want;

	for (int i = 0; want != 0 && maps != NULL && i < maps->n; i++)
		if ((want >> maps->entry[i].slot) & 1 && !map_slab_exact(p, rb, &maps->entry[i], span))
			exact &= ~(UINT32_C(1) << maps->entry[i].slot);
	return exact;
}

static bool
slab_tag_clean(const SiftRowBuf *rb, int leaf, uint32 idx)
{
	return rb->tag == NULL || rb->tag[leaf] == NULL || rb->tag[leaf][idx] == 0;
}

bool
sift_f2s_maps_slab_complete(const SiftF2ScopeParts *p, const SiftRowBuf *rb, const SiftScopeSpan *span)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;
	const int	tl = p->sc->time_leaf;

	for (int i = 0; maps != NULL && i < maps->n; i++)
	{
		const SiftScopeMapMeasure *m = &maps->entry[i];
		const int	parent = parent_leaf(p, m);
		bool		first = true;

		if (!((p->map_meas >> m->slot) & 1))
			continue;
		for (int j = 0; j < i && first; j++)
			if (((p->map_meas >> maps->entry[j].slot) & 1) && maps->entry[j].val_leaf == m->val_leaf)
				first = false;
		if (!first)
			continue;
		if (!m->complete || !sift_rowbuf_is_group(rb, parent))
			return false;
		for (int r = 0; r < rb->n; r++)
		{
			if (!span->all && tl >= 0 && (rb->isnull[tl][r] || !sift_scope_span_has(span, sift_scope_scale_time(rb->i[tl][r], p->sc->time_unit), false)))
				continue;
			if (!slab_tag_clean(rb, parent, (uint32) r))
				return false;
			for (uint32 e = rb->estart[parent][r]; e < rb->estart[parent][r + 1]; e++)
			{
				if (!slab_tag_clean(rb, m->key_leaf, e) || !slab_tag_clean(rb, m->val_leaf, e) ||
					rb->isnull[m->key_leaf][e] || rb->isnull[m->val_leaf][e])
					return false;
				if (!maps_have_key(maps, m->val_leaf, rb->s[m->key_leaf][e], rb->slen[m->key_leaf][e]))
					return false;
			}
		}
	}
	return true;
}

void
sift_f2s_map_slab(const SiftF2ScopeParts *p, const SiftRowBuf *rb, int row, int m, int64 *value, uint8 *isnull)
{
	const SiftScopeMapMeasure *map = &p->sc->map_meas->entry[m - sift_f2s_base_measures(p->sc)];
	const uint32 *eoff = rb->estart[parent_leaf(p, map)];
	const int	key = map->key_leaf, val = map->val_leaf;
	const uint32 len = strlen(map->key);

	*value = 0;
	*isnull = true;
	if (len == 0)
		return;
	for (uint32 e = eoff[row]; e < eoff[row + 1]; e++)
		if (!rb->isnull[key][e] && rb->slen[key][e] == len && memcmp(rb->s[key][e], map->key, len) == 0)
		{
			if (rb->isnull[val][e])
				return;
			if (p->sc->shape.float_meas >> m & 1)
				memcpy(value, &rb->f[val][e], sizeof(*value));
			else
				*value = rb->i[val][e];
			*isnull = false;
			return;
		}
}
