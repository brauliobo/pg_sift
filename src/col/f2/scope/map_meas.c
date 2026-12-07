#include "postgres.h"

#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "mb/pg_wchar.h"
#include "miscadmin.h"
#include "nodes/value.h"
#include "utils/tuplesort.h"

#include "col/f2/build/p1_summary.h"
#include "col/f2/cube/span.h"
#include "col/f2/f2.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/map_meas.h"
#include "core/memtrack.h"
#include "table/f2/tbl.h"

typedef struct MapCount
{
	uint64		count;
	SiftScopeMapMeasure m;
} MapCount;

static int
map_key_leaf(const SiftF2Store *store, int val)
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
		if (map_key_leaf(store, v) >= 0 && sift_f2s_kept(store, cfg->spec, v))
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
		const int	key = map_key_leaf(store, v);

		if (key >= 0 && (leaf == v || leaf == key || leaf == store->schema->cols[v].parent) && sift_f2s_kept(store, cfg->spec, v))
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
	cfg->dset_filter_meas = sift_dset_filter_pick(maps);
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

		if (m->val_leaf >= store->ncols || map_key_leaf(store, m->val_leaf) != m->key_leaf || !sift_f2s_kept(store, cfg->spec, m->val_leaf))
			return false;
	}
	bind_maps(cfg, store, maps);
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

		if (slot < base || slot >= cfg->shape.nmeas)
			return false;
		m = &cfg->map_meas->entry[slot - base];
		if (m->val_leaf + 1 != intVal(lsecond(bind)) || strcmp(m->key, strVal(lthird(bind))) != 0)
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
put_candidate(SiftF2sMapSink sink, void *arg, const SiftScopeMapMeasure *m, const SiftPartDict *dict, uint32 code, uint64 count)
{
	const char *key = dict->bytes + dict->off[code];
	const uint32 len = dict->off[code + 1] - dict->off[code];
	SiftScopeMapMeasure entry = *m;

	if (len >= sizeof(entry.key) || pg_encoding_verifymbstr(PG_UTF8, key, len) != len)
		return;
	memcpy(entry.key, key, len);
	sink(arg, &entry, count);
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
put_cells(Relation rel, const SiftPreaggPart *pp, int cube, SiftF2sMapSink sink, void *arg, const SiftScopeMapMeasure *m, const SiftPartDict *dict)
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
				put_candidate(sink, arg, m, dict, grp->keys[0], grp->row_count);
		}
		pfree(gran.cells);
	}
	return covered;
}

void
sift_f2s_maps_count(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftF2sMapSink sink, void *arg)
{
	SiftPart   *part = sift_part_open_desc(p->rel, &s->d, (uint32) s->part_id);
	const SiftPreaggPart *pp = sift_preagg_part_open(p->rel, part);

	for (int v = 0; v < p->store->ncols; v++)
	{
		const int	key = map_key_leaf(p->store, v);
		const SiftScopeMapMeasure m = {.val_leaf = v,.key_leaf = key};
		const int	k = key >= 0 ? phys_direct(p, s, key) : -1;
		const SiftPartDict *dict;
		int			cube;
		uint64		count;

		if (k < 0 || !sift_f2s_kept(p->store, p->sc->spec, v) || phys_direct(p, s, v) < 0)
			continue;
		dict = sift_part_dict_load(p->rel, part, k, SIFT_DICT_KIND_STR);
		if (dict == NULL)
			continue;
		cube = element_cube(pp, k);
		count = cube >= 0 && put_cells(p->rel, pp, cube, sink, arg, &m, dict) ? 0 : 1;
		for (uint32 code = 0; code < dict->n; code++)
			put_candidate(sink, arg, &m, dict, code, count);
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

static int
rank_candidates(Tuplesortstate *sort, MapCount *top, int cap)
{
	MapCount	cur = {0};
	Datum		d;
	bool		isnull, have = false;
	int			n = 0;

	tuplesort_performsort(sort);
	while (tuplesort_getdatum(sort, true, false, &d, &isnull, NULL))
	{
		const char *bytes = VARDATA_ANY(DatumGetPointer(d));
		MapCount	next;

		memcpy(&next.m, bytes, sizeof(next.m));
		memcpy(&next.count, bytes + sizeof(next.m), sizeof(next.count));
		if (have && (next.m.val_leaf != cur.m.val_leaf || strcmp(next.m.key, cur.m.key) != 0))
		{
			rank_add(top, &n, cap, &cur);
			cur.count = 0;
		}
		cur.count += next.count;
		cur.m = next.m;
		have = true;
	}
	if (have)
		rank_add(top, &n, cap, &cur);
	return n;
}

Tuplesortstate *
sift_f2s_maps_sort(void)
{
	return tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 8) / 1024, NULL, TUPLESORT_NONE);
}

/* The bins of a map measure: the cuts the option buckets declares for its value leaf */
static void
map_bins(const SiftF2Store *store, SiftScopeMapMeasure *m)
{
	const SiftPreaggDecl *dc = store->spec.preagg_decl;

	m->has_bins = 0;
	memset(m->bin_cut, 0, sizeof(m->bin_cut));
	for (int b = 0; dc != NULL && b < dc->nbuckets; b++)
		if (dc->bleaf[b] == m->val_leaf)
		{
			m->has_bins = 1;
			m->bin_cut[0] = dc->bcut[b][0];
			m->bin_cut[1] = dc->bcut[b][1];
			return;
		}
}

bool
sift_f2s_maps_buckets_match(const SiftF2Store *store, const SiftScopeMapMeasures *maps)
{
	for (int i = 0; i < maps->n; i++)
	{
		SiftScopeMapMeasure m = maps->entry[i];

		map_bins(store, &m);
		if (m.has_bins != maps->entry[i].has_bins || (m.has_bins && memcmp(m.bin_cut, maps->entry[i].bin_cut, sizeof(m.bin_cut)) != 0))
			return false;
	}
	return true;
}

static void
finish_maps_pick(MapCount *top, int n, const SiftF2Store *store, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps)
{
	for (int i = 0; i < n; i++)
	{
		top[i].m.slot = cfg->shape.nmeas + i;
		map_bins(store, &top[i].m);
		maps->entry[maps->n++] = top[i].m;
	}
	bind_maps(cfg, store, maps);
}

void
sift_f2s_maps_pick(Tuplesortstate *sort, const SiftF2Store *store, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps)
{
	MapCount	top[SIFT_SCOPE_MEAS_CAP];
	int			n = rank_candidates(sort, top, SIFT_SCOPE_MEAS_CAP - cfg->shape.nmeas);

	tuplesort_end(sort);
	finish_maps_pick(top, n, store, cfg, maps);
}

bool
sift_f2s_maps_from_p1(const SiftF2Store *store, const SiftBuildSharedCodecs *codecs, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps)
{
	MapCount	top[SIFT_SCOPE_MEAS_CAP];
	int			n = 0;
	int			cap;

	memset(maps, 0, sizeof(*maps));
	if (!sift_f2s_maps_possible(store, cfg))
		return true;
	if (codecs == NULL || codecs->scope_cols == NULL || codecs->ncols != store->ncols)
		return false;
	cap = SIFT_SCOPE_MEAS_CAP - cfg->shape.nmeas;
	for (int v = 0; v < store->ncols; v++)
	{
		const int	key = map_key_leaf(store, v);
		const SiftP1ScopeCol *kc;

		if (key < 0 || !sift_f2s_kept(store, cfg->spec, v))
			continue;
		kc = &codecs->scope_cols[key];
		if (kc->dict_overflow)
			return false;
		if (codecs->dicts[key] == NULL)
			continue;
		for (uint32 code = 0; code < kc->dict_n; code++)
		{
			const char *kstr = kc->dict_str[code];
			const uint32 klen = kc->dict_len[code];
			const uint64 freq = kc->dict_freq[code];
			MapCount	cand = {0};

			if (freq == 0 || klen >= sizeof(cand.m.key) || pg_encoding_verifymbstr(PG_UTF8, kstr, (int) klen) != (int) klen)
				continue;
			cand.count = freq;
			cand.m.val_leaf = (uint16) v;
			cand.m.key_leaf = (uint16) key;
			if (klen > 0)
				memcpy(cand.m.key, kstr, klen);
			rank_add(top, &n, cap, &cand);
		}
	}
	finish_maps_pick(top, n, store, cfg, maps);
	return true;
}

void
sift_f2s_maps_infer(SiftF2ScopeParts *p, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps)
{
	Tuplesortstate *sort;
	MemoryContext cx;

	if (!sift_f2s_maps_possible(p->store, cfg))
		return;
	sort = sift_f2s_maps_sort();
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope map discovery");
	for (int s = 0; s < p->n; s++)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);

		sift_f2s_maps_count(p, &p->s[s], sift_f2s_maps_sort_put, sort);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
	}
	MemoryContextDelete(cx);
	sift_f2s_maps_pick(sort, p->store, cfg, maps);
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

static int32
dict_code(uint32 n, const uint32 *off, const char *bytes, const char *key)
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

static int32
part_code(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasure *m, int key_leaf)
{
	const uint32 bit = 1U << m->slot;

	if (!(s->map_code_known & bit))
	{
		const SiftPartDict *d = sift_part_dict_load(p->rel, sift_f2s_slot_part(p, s), key_leaf, SIFT_DICT_KIND_STR);

		s->map_code[m->slot] = d == NULL ? -1 : dict_code(d->n, d->off, d->bytes, m->key);
		s->map_code_known |= bit;
	}
	return s->map_code[m->slot];
}

typedef struct MapProjection
{
	const SiftScopeMapMeasure *m;
	int			val;
	int32		code;
	uint32		key_len;
	int64	   *out;
	uint8	   *out_null;
	const int64 *values;
	const bool *nulls;
} MapProjection;

static void
decode_values(const SiftGranuleView *v, MapProjection *proj, int nproj, uint32 n, uint32 float_meas)
{
	for (int i = 0; i < nproj; i++)
	{
		MapProjection *m = &proj[i];
		int			j = 0;

		while (j < i && proj[j].val != m->val)
			j++;
		if (j == i)
		{
			int64	   *values = palloc(n * sizeof(int64));
			bool	   *nulls = palloc(n * sizeof(bool));

			if (float_meas >> m->m->slot & 1)
				sift_granule_f8(v, m->val, (double *) values, nulls);
			else
				sift_granule_ints(v, m->val, values, nulls);
			m->values = values;
			m->nulls = nulls;
		}
		else
		{
			m->values = proj[j].values;
			m->nulls = proj[j].nulls;
		}
	}
}

static void
project_rows(const SiftScopeRows *r, const uint16 *at, const uint32 *eoff, const SiftStrCell *keys, const uint32 *code,
			 const bool *key_null, MapProjection *proj, int nproj)
{
	for (uint32 i = 0; i < r->n; i++)
	{
		const uint32 row = at == NULL ? i : at[i];

		for (uint32 e = eoff[row]; e < eoff[row + 1]; e++)
			for (int j = 0; j < nproj; j++)
			{
				MapProjection *m = &proj[j];
				const char *key = m->m->key;
				const bool	match = code != NULL ? !key_null[e] && code[e] == (uint32) m->code :
					!keys[e].isnull && keys[e].len == m->key_len && memcmp(keys[e].p, key, keys[e].len) == 0;

				if (match && !m->nulls[e])
				{
					m->out[i] = m->values[e];
					m->out_null[i] = false;
				}
			}
	}
}

static void
decode_group(const SiftF2ScopeParts *p, const SiftGranuleView *v, int parent, int key, MapProjection *proj, int nproj,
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
	}
	else if (!d.part)
		for (int j = 0; j < nproj; j++)
			proj[j].code = dict_code(d.n, d.off, d.bytes, proj[j].m->key);
	decode_values(v, proj, nproj, n, p->sc->shape.float_meas);
	project_rows(r, at, eoff, keys, code, key_null, proj, nproj);
}

void
sift_f2s_maps_decode(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, uint32 map_mask, SiftScopeRows *r)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;
	uint32		done = 0;

	for (int i = 0; maps != NULL && i < maps->n; i++)
	{
		const int	group = parent_leaf(p, &maps->entry[i]);
		MapProjection proj[SIFT_SCOPE_MEAS_CAP];
		int			nproj = 0, parent = -1, key = -1;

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
			if (!map_phys(p, s, m, &g, &k, &val))
				continue;
			if ((v->hdr->chunks[k + 1].enc & (SIFT_ENC_MASK | SIFT_ENC_PART_DICT)) == (SIFT_CENC_DICT_CODE | SIFT_ENC_PART_DICT))
			{
				code = part_code(p, s, m, k);
				if (code < 0)
					continue;
			}
			parent = g;
			key = k;
			Assert(nproj < lengthof(proj));
			proj[nproj++] = (MapProjection) {.m = m,.val = val,.code = code,.key_len = strlen(m->key),.out = out,.out_null = nulls};
		}
		if (nproj != 0)
			decode_group(p, v, parent, key, proj, nproj, at, r);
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

	for (int i = 0; want != 0 && i < maps->n; i++)
		if ((want >> maps->entry[i].slot) & 1 && !map_slab_exact(p, rb, &maps->entry[i], span))
			exact &= ~(UINT32_C(1) << maps->entry[i].slot);
	return exact;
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
