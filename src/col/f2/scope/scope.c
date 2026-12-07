/*
 * col/f2/scope/scope.c - the scope summaries of a relation of format major 2, a sift_col index or a sift_table (f2_scope.h): the shape of the cubes the leaves of the relation make, the pairs of a
 * scope read from the btree of its relation, and the summary opened for a query. The granules of the entity parts are in f2_scope_ent.c, the build and the refresh in f2_scope_build.c.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/pg_type.h"
#include "miscadmin.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"

#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/cache.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/schema.h"
#include "col/f2/part/vis.h"
#include "col/scope/scope.h"
#include "core/horizon.h"
#include "core/memtrack.h"
#include "core/page_io.h"

#include "col/f2/scope/int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"

bool
sift_f2s_plain_leaf(const SiftColDef *d)
{
	return d->parent < 0 && d->lane == 0 && d->lanes < 2 && d->kind == SIFT_COLK_SCALAR && d->path[0] == '\0' && !(d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE));
}

/* The leaves that can be the order of a ring: the time leaves (SIFT_RING_KIND_*) and the integer columns */
int
sift_f2s_ring_kind(const SiftColDef *d)
{
	if (!sift_f2s_plain_leaf(d) || d->store != SIFT_COLS_INT)
		return 0;
	switch (d->type)
	{
		case SIFT_COLT_TIMESTAMP:
		case SIFT_COLT_TIMESTAMPTZ:
			return SIFT_RING_KIND_TIMESTAMP;
		case SIFT_COLT_DATE:
			return SIFT_RING_KIND_DATE;
		case SIFT_COLT_INT2:
		case SIFT_COLT_INT4:
		case SIFT_COLT_INT8:
			return SIFT_RING_KIND_ORDINAL;
		default:
			return 0;
	}
}

static bool
path_leaf(const SiftColDef *d)
{
	return d->parent < 0 && d->lane == 0 && d->lanes < 2 && d->kind == SIFT_COLK_SCALAR && d->path[0] != '\0' &&
		!(d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE | SIFT_COLD_LOSSY)) &&
		(d->type == SIFT_COLT_FLOAT4 || d->type == SIFT_COLT_FLOAT8 || (d->type >= SIFT_COLT_INT2 && d->type <= SIFT_COLT_INT8));
}

static bool
measure_leaf(const SiftColDef *d)
{
	return path_leaf(d) || (sift_f2s_plain_leaf(d) && (d->type == SIFT_COLT_INT2 || d->type == SIFT_COLT_INT4 || d->type == SIFT_COLT_INT8 || d->type == SIFT_COLT_FLOAT4 || d->type == SIFT_COLT_FLOAT8 ||
							 (d->type == SIFT_COLT_NUMERIC && d->store == SIFT_COLS_INT)));
}

static bool
is_float(const SiftColDef *d)
{
	return d->type == SIFT_COLT_FLOAT4 || d->type == SIFT_COLT_FLOAT8;
}

static bool
key_order_leaf(const SiftF2Store *store, int leaf)
{
	for (int k = 0; k < store->nkey; k++)
		if (store->key_cols[k] == leaf)
			return true;
	return false;
}

int
sift_f2s_nscopes(const SiftF2Store *store)
{
	return sift_f2s_is_table(store) ? store->nscopes : ((const SiftColRel *) store->host_data)->nscope;
}

/* The leaf of the member key: that of the column the declaration names, in a table; the leaf of its attribute the derived leaf of the scope stands for, in an index */
static int
member_leaf_of(const SiftF2Store *store, int ord)
{
	const SiftColRel *r = store->host_data;

	return sift_f2s_is_table(store) ? store->scopes[ord].member_leaf : store->att_first[store->schema->cols[r->scope_leaf[ord]].attno];
}

static const SiftColDef *
member_def(const SiftF2Store *store, int ord)
{
	return &store->schema->cols[member_leaf_of(store, ord)];
}

static int
time_leaf_of(const SiftF2Store *store, int ord)
{
	return sift_f2s_is_table(store) ? store->scopes[ord].time_leaf : sift_scope_time_leaf(store->schema->cols, store->ncols);
}

static bool
member_ok(const SiftF2Store *store, const SiftColDef *member)
{
	if (member->store == SIFT_COLS_STR)
		return !sift_f2s_is_table(store) && sift_f2s_mem_leaf(member);
	return member->store == SIFT_COLS_INT && !(member->flags & SIFT_COLD_CODED) && member->lanes <= 1 &&
		(member->type == SIFT_COLT_INT2 || member->type == SIFT_COLT_INT4 || member->type == SIFT_COLT_INT8);
}

bool
sift_f2s_supported(Relation rel, const SiftF2Store *store, int ord)
{
	return member_ok(store, member_def(store, ord));
}

bool
sift_f2s_kept(const SiftF2Store *store, const SiftScopeSpec *sp, int leaf)
{
	if (!sift_f2s_is_table(store) || sp->cols == NIL)
		return true;
	foreach_ptr(char, name, sp->cols)
		if (strcmp(store->schema->cols[leaf].name, name) == 0)
			return true;
	return false;
}

static void
cfg_note_bins(const SiftF2Store *store, SiftF2ScopeCfg *sc, int m, int leaf)
{
	const SiftPreaggDecl *dc = store->spec.preagg_decl;

	for (int b = 0; dc != NULL && b < dc->nbuckets; b++)
		if (dc->bleaf[b] == leaf)
		{
			sc->shape.bin_meas |= UINT32_C(1) << m;
			sc->bin_cut[m][0] = dc->bcut[b][0];
			sc->bin_cut[m][1] = dc->bcut[b][1];
			return;
		}
}

void
sift_f2s_cfg(Relation rel, const SiftF2Store *store, int ord, SiftF2ScopeCfg *sc)
{
	const SiftScopeSpec *sp = sift_scope_specs(rel)->s[ord];
	const SiftColDef *member = member_def(store, ord);
	const char *kind = sift_f2s_is_table(store) ? "table" : "index";

	if (!member_ok(store, member))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\" of %s \"%s\" has a member key that is not an integer, text, varchar or uuid column", sp->key_name, kind, RelationGetRelationName(rel)),
						errhint("Declare the scope over an integer member column, or a text, varchar or uuid one of an index.")));
	*sc = (SiftF2ScopeCfg) {.ord = ord,.spec = sp,.member_leaf = member->id,.time_leaf = time_leaf_of(store, ord),.time_unit = 1,.dset_filter_meas = -1};
	if (sc->time_leaf >= 0 && store->schema->cols[sc->time_leaf].type == SIFT_COLT_DATE)
		sc->time_unit = USECS_PER_DAY;
	for (int i = 0; i < store->ncols; i++)
	{
		const SiftColDef *d = &store->schema->cols[i];

		if (i == sc->member_leaf || i == sc->time_leaf || key_order_leaf(store, i) || !sift_f2s_kept(store, sp, i))
			continue;
		if (sift_f2s_plain_leaf(d) && measure_leaf(d) && sc->shape.nmeas < SIFT_SCOPE_MEAS_CAP)
		{
			const int	m = sc->shape.nmeas++;

			sc->shape.float_meas |= is_float(d) ? (uint32) 1 << m : 0;
			sc->meas_leaf[m] = i;
			cfg_note_bins(store, sc, m, i);
		}
		else if (sift_f2s_plain_leaf(d) && d->type == SIFT_COLT_BOOL && sc->shape.ndims < SIFT_SCOPE_DIMS_CAP)
		{
			sc->dim_desc[sc->shape.ndims] = (SiftScopeDimDesc) {.leaf = (int16) i,.kind = SIFT_SDIM_INT};
			sc->dim_leaf[sc->shape.ndims++] = i;
		}
	}
	/* Keep the measure positions of summaries built before float4 paths. */
	for (int f4 = 0; f4 <= 1; f4++)
		for (int i = 0; i < store->ncols && sc->shape.nmeas < SIFT_SCOPE_MEAS_CAP; i++)
		{
			const SiftColDef *d = &store->schema->cols[i];
			const uint32 bit = UINT32_C(1) << sc->shape.nmeas;

			if (!path_leaf(d) || (d->type == SIFT_COLT_FLOAT4) != f4 || !sift_f2s_kept(store, sp, i))
				continue;
			{
				const int	m = sc->shape.nmeas++;

				sc->path_meas |= bit;
				sc->shape.float_meas |= is_float(d) ? bit : 0;
				sc->meas_leaf[m] = i;
				cfg_note_bins(store, sc, m, i);
			}
		}
	/* STOR[STOR-SCOPE-04]: cube measure min/max for every int/float leaf (24 months * keys * 40 B) */
	sc->shape.minmax = true;
	sc->shape.ndsets = 1;
}

static bool
layout_dim_reads_leaf(const SiftF2Store *store, const SiftF2ScopeLayout *l, int leaf)
{
	for (int d = 0; d < l->ndims; d++)
	{
		const SiftScopeLayoutDim *ld = &l->dims[d];
		const int	dl = ld->path > 0 ? ld->path - 1 : store->att_first[ld->col];

		if (dl == leaf)
			return true;
		if (ld->kind == SIFT_SDIM_ARR_FLAGS && dl >= 0 && dl < store->ncols &&
			store->schema->cols[dl].parent == leaf)
			return true;
	}
	return false;
}

/* The leaves a summary reads or may be asked to read: the member key, the time and the key order leaves, the leaves of the cubes (measures and flags) and those that can order a ring */
bool
sift_f2s_reads_leaf(const SiftF2Store *store, const SiftF2ScopeCfg *sc, const SiftF2ScopeLayout *layout, int leaf)
{
	const SiftColDef *d = &store->schema->cols[leaf];

	if (leaf == sc->member_leaf || leaf == sc->time_leaf || key_order_leaf(store, leaf) || (d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE)))
		return true;
	if (sift_f2s_map_reads(store, sc, leaf) || sift_f2s_list_reads(store, sc, leaf))
		return true;
	if (layout != NULL ? layout_dim_reads_leaf(store, layout, leaf) : sift_f2s_dim_reads(store, sc, leaf))
		return true;
	return sift_f2s_kept(store, sc->spec, leaf) && (measure_leaf(d) || sift_f2s_ring_kind(d) != 0 || (sift_f2s_plain_leaf(d) && d->type == SIFT_COLT_BOOL));
}

bool
sift_f2_scope_reads_any(Relation rel, const int16 *leaves, int n)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	const SiftPlanSnapshot *plan = sift_plan_cache_get(rel, CurrentMemoryContext);

	for (int ord = 0; ord < sift_f2s_nscopes(store); ord++)
	{
		SiftF2ScopeCfg sc;
		SiftF2ScopeLayout l;
		const SiftF2ScopeLayout *layout = NULL;

		if (!sift_f2s_supported(rel, store, ord))
			return true;
		sift_f2s_cfg(rel, store, ord, &sc);
		if (sift_f2_scope_ref(plan, ord) != NULL && sift_f2_scope_layout(rel, ord, &l))
			layout = &l;
		for (int i = 0; i < n; i++)
			if (sift_f2s_reads_leaf(store, &sc, layout, leaves[i]))
				return true;
	}
	return false;
}

/* The columns of a pair a summary of format major 2 is made of: a member that is an integer or a text, varchar or uuid column (the code of its store), and a key that is an integer, a date, a timestamp or a timestamptz (its own word) or a text, varchar or uuid column */
bool
sift_f2s_pair_types(Oid member, Oid key)
{
	return (sift_f2s_int_type(member) || sift_keymap_type(member)) && (sift_scope_word_type(key) || sift_keymap_type(key));
}

SiftKeyMap *
sift_f2_scope_keymap(Relation rel, int ord)
{
	Relation	heap = sift_f2s_is_table(sift_f2_store_open(rel)) ? rel : table_open(sift_scope_fact_oid(rel), AccessShareLock);
	SiftKeyMap *km = sift_f2s_key_map(heap, rel, sift_scope_specs(rel)->s[ord], false);

	if (heap != rel)
		table_close(heap, NoLock);
	return km;
}

bool
sift_f2s_ready(Relation rel, const SiftF2Store *store, int ord)
{
	Relation	pairs;
	AttrNumber	a,
				b;
	bool		ok = sift_f2s_supported(rel, store, ord);

	if (!ok || !sift_f2s_is_table(store))
		return ok;
	ok = OidIsValid(sift_scope_relation_index(rel, rel, sift_scope_specs(rel)->s[ord], &pairs, &a, &b));
	if (ok)
	{
		ok = sift_f2s_int_type(TupleDescAttr(pairs->rd_att, a - 1)->atttypid) && sift_f2s_int_type(TupleDescAttr(pairs->rd_att, b - 1)->atttypid);
		table_close(pairs, NoLock);
	}
	return ok && sift_scope_has_journal(rel, ord);
}

/* The rings of a summary are those its header names: the time leaf and up to three order leaves */
void
sift_f2s_cfg_rings_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *m)
{
	SiftScopeTopKDesc desc = {0};

	cfg->nrings = cfg->time_leaf >= 0 ? Max((int) m->ntopk_rings, 1) : 0;
	if (m->hdr.flags & SIFT_SMETA_MULTI_TOPK)
		memcpy(&desc, &m->hdr.reserved[0], sizeof(desc));
	for (int q = 1; q < cfg->nrings; q++)
	{
		cfg->ring_leaf[q - 1] = desc.extra_leaf[q - 1];
		cfg->ring_unit[q - 1] = store->schema->cols[cfg->ring_leaf[q - 1]].type == SIFT_COLT_DATE ? USECS_PER_DAY : 1;
	}
}

bool
sift_f2s_base_bins_match(const SiftF2ScopeCfg *base, const SiftScopeMeta *meta)
{
	if (!meta->has_base_bins)
		return base->shape.bin_meas == 0;
	if (meta->base_bins.bin_meas != base->shape.bin_meas)
		return false;
	for (int m = 0; m < base->shape.nmeas; m++)
		if (((base->shape.bin_meas >> m) & 1) &&
			memcmp(meta->base_bins.bin_cut[m], base->bin_cut[m], sizeof(base->bin_cut[m])) != 0)
			return false;
	return true;
}

int
sift_f2_nscopes(Relation rel)
{
	return sift_f2s_nscopes(sift_f2_store_open(rel));
}

bool
sift_f2_scoped(Relation rel)
{
	return sift_f2_nscopes(rel) > 0;
}

static SiftF2Scope *
scope_abandon(SiftF2Scope *sc, MemoryContext cx, MemoryContext old, Relation rel, Relation heap)
{
	sift_scope_meta_close(&sc->meta);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	if (heap != rel)
		table_close(heap, NoLock);
	return NULL;
}

/* The queried keys hold the same members as in the summary: the journal named members of other keys whose tags collide with theirs */
static bool
keys_unmoved(SiftF2Scope *sc, SiftF2ScopeParts *p)
{
	const SiftScopeEntity e = sift_f2s_entity(p);
	bool		unmoved = p->nfkeys > 0;

	for (uint32 i = 0; unmoved && i < p->nfkeys; i++)
	{
		const SiftScopeL2Root *r = sift_scope_l2_find(&sc->meta, p->fkeys[i], &(SiftScopeL2Root) {0});
		SiftScopeEdit ed;

		sift_scope_overlay_classify(&sc->meta, r, p->fkeys[i], &e, sc->changed, NULL, sc->nchanged, &ed);
		unmoved = ed.exact && ed.nadded == 0 && ed.nremoved == 0;
		sift_scope_edit_free(&ed);
	}
	return unmoved;
}

/* EXPLAIN (ANALYZE, SIFT): the rows the read adds of the parts the summary does not name and of the slabs they were read from (the parts read are counted as they are read) */
static void
count_added(const SiftF2ScopeParts *p)
{
	SIFT_XS_ADD(added_rows, p->added->n);
	SIFT_XS_ADD(added_slabs, p->added->nbufs + p->added->ncslabs);
}

uint64
sift_f2s_named_parts(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan, const SiftScopeMeta *m)
{
	SiftGenMap	plan_map;
	SiftGenMap	meta_map;
	bool		meta_map_init = false;
	bool		bridge_pinned = false;
	uint64		missing = 0;
	uint32		nplan = 0;
	uint32	   *plan_where;

	for (int k = 0; k < plan->npartitions; k++)
		nplan += plan->partlists[k].nparts;
	sift_f2s_gen_map_init(&plan_map, nplan);
	plan_where = palloc(sizeof(uint32) * Max(nplan, 1) * 2);
	nplan = 0;
	for (int k = 0; k < plan->npartitions; k++)
		for (int j = 0; j < plan->partlists[k].nparts; j++, nplan++)
		{
			uint32		have;

			plan_where[2 * nplan] = (uint32) k;
			plan_where[2 * nplan + 1] = (uint32) j;
			if (!sift_f2s_gen_map_find(&plan_map, plan->partlists[k].parts[j].part_gen, &have))
				sift_f2s_gen_map_put(&plan_map, plan->partlists[k].parts[j].part_gen, nplan);
		}
	for (uint32 i = 0; i < m->hdr.nparts; i++)
	{
		const SiftScopePartMapEntry *e = sift_scope_part_at(m, i, &(SiftScopePartMapEntry) {0});
		uint32		at;
		int			k,
					j;

		if (e->part_gen == 0)
			continue;
		if (!sift_f2s_gen_map_find(&plan_map, e->part_gen, &at))
		{
			SiftPartDesc bdesc;
			uint64		bpart_id;
			uint64		live_part_id;
			SiftPartDesc old_parts[SIFT_BRIDGE_MAX_OLD];
			uint64		new_gens[SIFT_BRIDGE_MAX_NEW];
			uint64		new_dv_sigs[SIFT_BRIDGE_MAX_NEW];
			uint32		nold = 0,
						nnew = 0;

			/* Pin vacuum_read before lookup so bridged extents stay unreclaimed for this reader's lifetime */
			if (!bridge_pinned)
			{
				sift_f2s_bridge_pin(p, GetMemoryChunkContext(p), p->rel);
				bridge_pinned = true;
			}
			if (!sift_f2s_bridge_lookup(p->rel, e->part_gen, &bdesc, &bpart_id, old_parts, &nold, new_gens, new_dv_sigs, &nnew))
			{
				missing = e->part_gen;
				break;
			}
			live_part_id = bpart_id;
			/* Bail safely if any replacement part is missing from the manifest (e.g. double compaction) or received a post-compaction DV change */
			for (uint32 n = 0; n < nnew; n++)
			{
				uint32		nat;
				int			nk,
							nj;
				const SiftPartDesc *np;
				uint32		slen;

				if (!sift_f2s_gen_map_find(&plan_map, new_gens[n], &nat))
				{
					missing = e->part_gen;
					break;
				}
				nk = (int) plan_where[2 * nat];
				nj = (int) plan_where[2 * nat + 1];
				np = &plan->partlists[nk].parts[nj];
				slen = np->dv_blk != InvalidBlockNumber ? sift_dv_stream_len(p->rel, np->dv_blk) : 0;
				if (sift_compact_part_dv_sig(np, slen) != new_dv_sigs[n])
				{
					missing = e->part_gen;
					break;
				}
				live_part_id = plan->partitions[nk].part_id;
			}
			if (missing != 0)
				break;
			if (nnew == 0)
			{
				bool		have_part = false;

				for (int pk = 0; pk < plan->npartitions && !have_part; pk++)
					have_part = plan->partitions[pk].part_id == live_part_id;
				if (!have_part)
				{
					missing = e->part_gen;
					break;
				}
			}
			/* Check any unnamed input parts compacted alongside e->part_gen: none may still be in plan */
			if (!meta_map_init)
			{
				sift_f2s_meta_map(m, &meta_map);
				meta_map_init = true;
			}
			for (uint32 o = 0; o < nold; o++)
			{
				uint32		oat;

				if (!sift_f2s_gen_map_find(&meta_map, old_parts[o].part_gen, &oat) &&
					sift_f2s_gen_map_find(&plan_map, old_parts[o].part_gen, &oat))
				{
					missing = e->part_gen;
					break;
				}
			}
			if (missing != 0)
				break;
			sift_f2s_bridge_mark_replacements(p, GetMemoryChunkContext(p), new_gens, nnew);
			/* Feed unnamed pre-compaction inputs into add_unnamed_parts so skipping new_gens never drops their rows */
			for (uint32 o = 0; o < nold; o++)
			{
				uint32		oat;

				if (!sift_f2s_gen_map_find(&meta_map, old_parts[o].part_gen, &oat))
					sift_f2s_bridge_mark_unnamed(p, GetMemoryChunkContext(p), &old_parts[o], live_part_id);
			}
			(void) sift_f2s_parts_add(p, &bdesc, live_part_id, e->base_granule_idx, e->ngranules);
			continue;
		}
		k = (int) plan_where[2 * at];
		j = (int) plan_where[2 * at + 1];
		(void) sift_f2s_parts_add(p, &plan->partlists[k].parts[j], plan->partitions[k].part_id, e->base_granule_idx, e->ngranules);
	}
	if (missing != 0 && bridge_pinned)
		sift_f2s_bridge_unpin(p);
	return missing;
}

uint16
sift_f2s_stored_measures(const SiftF2ScopeCfg *sc, const SiftScopeMeta *meta)
{
	if (meta->list_meas.n != 0)
		return sift_scope_list_meas_end(&meta->list_meas);
	if (meta->map_meas.n != 0)
		return meta->map_meas.entry[0].slot + meta->map_meas.n;
	for (uint32 k = 0; sc->path_meas != 0 && k < meta->hdr.nkeys; k++)
	{
		SiftScopeL2Root root;
		SiftScopeCubeAcc cube;
		uint16		nmeas;

		if (!sift_scope_key_cube(meta, sift_scope_root_at(meta, k, &root), SIFT_SCOPE_NO_MONTH, &cube))
			continue;
		nmeas = cube.shape.nmeas;
		sift_scube_free(&cube);
		return nmeas;
	}
	return sc->shape.nmeas;
}

/* live: the rows the summary lacks or counts too many for the snapshot are read from the parts (f2_scope_over.c); NULL when it cannot be served from the summary and the parts */
static SiftF2Scope *
scope_open(Relation rel, int ord, Snapshot snap, int excl_col, bool live, const int64 *keys, uint32 nkeys, SiftKeyMap *km, uint32 measures, uint32 dim_mask, const List *maps, SiftScopeSpan span, bool distinct, bool complete_maps, bool dim_bins)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	bool		retried = false;

retry_manifest:;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope reader");
	const SiftPlanSnapshot *plan = sift_plan_cache_get(rel, cx);
	const SiftManifestRead mr = {.entries = plan->partitions,.n = plan->npartitions,.version = plan->manifest_version};
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftF2Scope *sc = palloc0(sizeof(SiftF2Scope));
	SiftF2ScopeCfg *cfg = palloc(sizeof(SiftF2ScopeCfg));
	SiftF2ScopeParts *p;
	const SiftManifestScopeRef *ref = sift_f2_scope_ref(plan, ord);
	uint64		missing;
	Relation	heap = sift_f2s_is_table(store) ? rel : table_open(sift_scope_fact_oid(rel), AccessShareLock);

	if (ref == NULL)
		return scope_abandon(sc, cx, old, rel, heap);
	sift_f2_scope_open_ref(rel, ref, &sc->meta, SIFT_SMETA_OPEN_LAZY_TOPK);
	if (!sift_f2s_schema_matches(store, &sc->meta))
	{
		if (live)
			return scope_abandon(sc, cx, old, rel, heap);
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the summary of scope %d of \"%s\" is of the columns the table had before it was altered", ord, RelationGetRelationName(rel)),
						errhint("Run VACUUM on the table: it builds the summary again.")));
	}
	sift_f2s_cfg(rel, store, ord, cfg);
	if (!(sc->meta.hdr.flags & SIFT_SMETA_DSETS))
		cfg->shape.ndsets = 0;
	if (distinct && cfg->shape.ndsets == 0)
		return scope_abandon(sc, cx, old, rel, heap);
	if (!sift_f2s_maps_of(cfg, store, &sc->meta) || !sift_f2s_lists_of(cfg, store, &sc->meta))
		return scope_abandon(sc, cx, old, rel, heap);
	cfg->shape.nmeas = sift_f2s_stored_measures(cfg, &sc->meta);
	if (sc->meta.hdr.reserved[2] == 0)
	{
		cfg->dset_filter_meas = -1;
		cfg->shape.ndsets = (sc->meta.hdr.flags & SIFT_SMETA_DSETS) ? 1 : 0;
	}
	else
	{
		const int	fm = sift_scope_dset_filter_meas(&sc->meta);

		if (fm < 0 || fm >= cfg->shape.nmeas)
			return scope_abandon(sc, cx, old, rel, heap);
		cfg->dset_filter_meas = fm;
		cfg->shape.ndsets = 2;
	}
	{
		const uint32 valid_mask = cfg->shape.nmeas >= 32 ? UINT32_MAX : (UINT32_C(1) << cfg->shape.nmeas) - 1;
		const int	base = sift_f2s_base_measures(cfg);
		const uint32 base_mask = base >= 32 ? UINT32_MAX : (UINT32_C(1) << base) - 1;

		if ((measures & ~valid_mask) != 0 || !sift_f2s_maps_match(cfg, maps))
			return scope_abandon(sc, cx, old, rel, heap);
		cfg->shape.float_meas &= valid_mask;
		cfg->shape.bin_meas &= valid_mask & ~base_mask;
		for (int m = 0; m < base; m++)
			memset(cfg->bin_cut[m], 0, sizeof(cfg->bin_cut[m]));
		if (sc->meta.has_base_bins)
		{
			const uint32 base_bins = sc->meta.base_bins.bin_meas & base_mask & valid_mask;

			cfg->shape.bin_meas |= base_bins;
			for (int m = 0; m < base; m++)
				if ((base_bins >> m) & 1)
				{
					memcpy(cfg->bin_cut[m], sc->meta.base_bins.bin_cut[m], sizeof(cfg->bin_cut[m]));
					memcpy(sc->meta.map_meas.slot_cut[m], cfg->bin_cut[m], sizeof(cfg->bin_cut[m]));
				}
		}
		else if (live && dim_bins)
		{
			for (uint32 k = 0; k < sc->meta.hdr.nkeys; k++)
			{
				SiftScopeL2Root root;
				SiftScopeCubeAcc cube;
				bool		has_legacy_base;

				if (!sift_scope_key_cube_needs(&sc->meta, sift_scope_root_at(&sc->meta, k, &root), SIFT_SCOPE_NO_MONTH, false, true, &cube))
					continue;
				has_legacy_base = (cube.shape.bin_meas & base_mask) != 0;
				sift_scube_free(&cube);
				if (has_legacy_base)
					return scope_abandon(sc, cx, old, rel, heap);
				break;
			}
		}
	}
	if (complete_maps)
	{
		const int	base = sift_f2s_base_measures(cfg);
		const uint32 base_mask = base >= 32 ? UINT32_MAX : (UINT32_C(1) << base) - 1;
		const uint32 map_mask = measures & ~base_mask & ~cfg->list_slot_mask;

		if (map_mask == 0 || cfg->map_meas == NULL)
			return scope_abandon(sc, cx, old, rel, heap);
		for (int i = 0; i < cfg->map_meas->n; i++)
		{
			const SiftScopeMapMeasure *m = &cfg->map_meas->entry[i];

			if (((map_mask >> m->slot) & 1) && !m->complete)
				return scope_abandon(sc, cx, old, rel, heap);
		}
	}
	sift_f2s_cfg_rings_of(cfg, store, &sc->meta);
	sift_f2s_dims_of(cfg, store, &sc->meta);
	if (live && !dim_bins)
		cfg->shape.dim_bins = false;
	cfg->mem = sift_f2s_mem_open(heap, rel, store, cfg, false);
	p = sift_f2s_parts_new(rel, store, heap, cfg, snap, NULL, sc->meta.hdr.nparts);
	{
		const int	base = sift_f2s_base_measures(cfg);
		const uint32 base_mask = base >= 32 ? UINT32_MAX : (UINT32_C(1) << base) - 1;
		const uint32 virt_mask = measures & ~base_mask;

		p->path_meas = measures & cfg->path_meas;
		p->map_meas = virt_mask & ~cfg->list_slot_mask;
		p->list_meas = virt_mask & cfg->list_slot_mask;
		p->need_complete_maps = complete_maps;
		p->need = (SiftScopeNeedMask) {
			.meas_mask = live ? (measures & base_mask) : UINT32_MAX,
			.dim_mask = live ? dim_mask : UINT32_MAX,
			.map_mask = live ? (p->map_meas | p->list_meas) : UINT32_MAX,
			.distinct = live ? distinct : true,
			.dim_bins = live ? dim_bins : true
		};
		p->added_span = span;
	}
	p->excl_leaf = excl_col > 0 ? store->att_first[excl_col] : -1;
	p->km = km;
	missing = sift_f2s_named_parts(p, plan, &sc->meta);
	if (missing != 0 && live)
	{
		if (!retried && sift_col_meta_read(rel).manifest_version != plan->manifest_version)
		{
			retried = true;
			(void) scope_abandon(sc, cx, old, rel, heap);
			goto retry_manifest;
		}
		return scope_abandon(sc, cx, old, rel, heap);
	}
	if (missing != 0)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the summary of scope %d of \"%s\" describes part %llu, which a compaction has replaced", ord,
																					RelationGetRelationName(rel), (unsigned long long) missing),
						errhint("Run VACUUM on the table: it builds the summary again.")));
	if (live && !sift_f2s_deltas_clear(rel, store, ord, &mr))
		return scope_abandon(sc, cx, old, rel, heap);
	if (!sift_scope_serves_null_filter(&sc->meta, p->excl_leaf))
	{
		if (live)
			return scope_abandon(sc, cx, old, rel, heap);
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("the summary of scope %d of \"%s\" does not serve that NULL filter", ord, RelationGetRelationName(rel)),
						errhint("Run VACUUM on the table: it builds the summary again.")));
	}
	if (live && !sift_f2s_pair_edits(rel, ord, &sc->meta, snap, keys, nkeys, km, &sc->changed, &sc->nchanged))
		return scope_abandon(sc, cx, old, rel, heap);
	p->pair_gen = live ? ref->meta_gen : 0;
	p->meta = &sc->meta;
	p->fkeys = keys;
	p->nfkeys = nkeys;
	if (live && sc->nchanged > 0)
	{
		p->changed = sc->changed;
		p->nchanged = sc->nchanged;
		if (cfg->mem != NULL)
		{
			const int64 *words = sc->changed;
			const uint32 nwords = sc->nchanged;
			bool		all_stored;

			if (!sift_f2s_mem_translate_stored(cfg, words, nwords, &sc->changed, &sc->nchanged, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS, &all_stored))
				return scope_abandon(sc, cx, old, rel, heap);
			p->changed = sc->changed;
			p->nchanged = sc->nchanged;
			if (all_stored && sc->nchanged > 0)
				p->pm = sift_f2s_object_pairs(p);
			else if (!all_stored)
			{
				p->pm = sift_f2s_probe_pairs(heap, rel, cfg, snap, km, keys, nkeys);
				if (p->pm == NULL)
					p->pm = sift_f2s_load_pairs(heap, rel, cfg, snap, km, false);
				if (!sift_f2s_mem_translate_transient(cfg, words, nwords, &sc->changed, &sc->nchanged, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS))
					return scope_abandon(sc, cx, old, rel, heap);
				p->changed = sc->changed;
				p->nchanged = sc->nchanged;
			}
		}
		else
			p->pm = sift_f2s_object_pairs(p);
	}
	if (live && sc->nchanged > 0 && keys_unmoved(sc, p))
		sc->nchanged = p->nchanged = 0;
	if (live && !sift_f2s_overlay_open(p, plan, &sc->meta))
		return scope_abandon(sc, cx, old, rel, heap);
	if (live && p->added != NULL)
		count_added(p);
	if (!live)
		sift_f2s_stored_visibility(p, &mr);
	p->meta_dual_excl = (sc->meta.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
	p->meta_excl_covered = (p->meta_dual_excl || (sc->meta.hdr.flags & SIFT_SMETA_NULL_FILTERED)) &&
		p->excl_leaf >= 0 && p->excl_leaf == sift_scope_null_filter_leaf(&sc->meta);
	p->need_summary_excl = p->excl_leaf >= 0 && !p->meta_excl_covered;
	p->any_dirty = p->need_summary_excl;
	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *slot = &p->s[i];

		slot->dirty = slot->part_gen != 0 && (slot->d.dv_blk != InvalidBlockNumber || slot->unseen);
		p->any_dirty |= slot->dirty;
	}
	sc->rel = rel;
	sc->cx = cx;
	sc->ord = ord;
	sc->snap = snap;
	sc->max_part_gen = sc->meta.hdr.max_part_gen;
	sc->entity = sift_f2s_entity(p);
	sc->source = sift_f2s_source(p);
	sc->heap = heap;
	sc->member_leaf = cfg->member_leaf;
	sc->dset_filter_meas = cfg->dset_filter_meas;
	sc->nrings = cfg->nrings;
	if (cfg->nrings > 0)
		sc->ring_col[0] = store->schema->cols[cfg->time_leaf].attno;
	for (int q = 1; q < cfg->nrings; q++)
		sc->ring_col[q] = store->schema->cols[cfg->ring_leaf[q - 1]].attno;
	MemoryContextSwitchTo(old);
	return sc;
}

/* An opened summary; excl_col (an attribute of the relation, 0: none) is the leaf of a query that keeps the rows where it is NULL */
SiftF2Scope *
sift_f2_scope_open(Relation rel, int ord, Snapshot snap, int excl_col)
{
	return scope_open(rel, ord, snap, excl_col, false, NULL, 0, NULL, 0, UINT32_MAX, NIL, SIFT_SPAN_ALL, false, false, true);
}

/* The summary read for the snapshot of a statement whatever the parts and the slabs hold that it does not count, and the pairs of the keys it reads as the journal says they changed (NULL: it cannot be served, the join answers) */
SiftF2Scope *
sift_f2_scope_open_keys_ex(Relation rel, int ord, Snapshot snap, int excl_col, const int64 *keys, uint32 nkeys, SiftKeyMap *km, uint32 measures, uint32 dim_mask, const List *maps, SiftScopeSpan span, bool distinct, bool complete_maps, bool dim_bins)
{
	SiftF2Store *store = sift_f2_store_open(rel);

	if (snap->snapshot_type != SNAPSHOT_MVCC || sift_f2s_unreadable(rel, store, snap) || !sift_f2s_supported(rel, store, ord))
		return NULL;
	return scope_open(rel, ord, snap, excl_col, true, keys, nkeys, km, measures, dim_mask, maps, span, distinct, complete_maps, dim_bins);
}

SiftF2Scope *
sift_f2_scope_open_keys(Relation rel, int ord, Snapshot snap, int excl_col, const int64 *keys, uint32 nkeys, SiftKeyMap *km, uint32 measures, uint32 dim_mask, const List *maps, SiftScopeSpan span, bool distinct)
{
	return sift_f2_scope_open_keys_ex(rel, ord, snap, excl_col, keys, nkeys, km, measures, dim_mask, maps, span, distinct, false, false);
}

SiftScopeNeedMask
sift_f2_scope_need(const SiftF2Scope *sc)
{
	return ((const SiftF2ScopeParts *) sc->entity.arg)->need;
}

void
sift_f2_scope_close(SiftF2Scope *sc)
{
	Relation	heap = sc->heap;
	bool		own_heap = heap != sc->rel;

	sift_scope_meta_close(&sc->meta);
	MemoryContextDelete(sc->cx);
	if (own_heap)
		table_close(heap, NoLock);
}

bool
sift_f2_scope_rings(SiftF2Scope *sc)
{
	return sift_scope_meta_ensure_topk(&sc->meta);
}

int
sift_f2_scope_ring_of(const SiftF2Scope *sc, int col)
{
	for (int q = 0; q < sc->nrings; q++)
		if (sc->ring_col[q] == col)
			return q;
	return -1;
}

bool
sift_f2_scope_ring_eligible(Relation rel, int col)
{
	const SiftF2Store *store = sift_f2_store_open(rel);

	return store->att_first[col] >= 0 && sift_f2_store_attr_leaves(store, col) == 1 && sift_f2s_ring_kind(&store->schema->cols[store->att_first[col]]) != 0;
}

bool
sift_f2_scope_excl_ok(Relation rel, int ord, int col)
{
	const SiftF2Store *store = sift_f2_store_open(rel);
	const int	leaf = store->att_first[col];

	return leaf >= 0 && sift_f2_store_attr_leaves(store, col) == 1 && sift_f2s_plain_leaf(&store->schema->cols[leaf]) && store->schema->cols[leaf].store == SIFT_COLS_INT &&
		sift_f2s_kept(store, sift_scope_specs(rel)->s[ord], leaf);
}

bool
sift_f2_scope_layout(Relation rel, int ord, SiftF2ScopeLayout *out)
{
	const SiftF2Store *store = sift_f2_store_open(rel);
	SiftF2ScopeCfg sc;
	SiftScopeMeta meta;
	SiftScopeMapMeasures cached_maps;
	SiftScopeBaseBins base_bins = {0};
	bool		have_meta = false;
	bool		has_base_bins = false;
	int			base_nmeas;
	const SiftPlanSnapshot *plan;
	const SiftManifestScopeRef *ref;

	SiftF2ScopeLayout dims_layout = {0};

	if (!sift_f2s_supported(rel, store, ord))
		return false;
	sift_f2s_cfg(rel, store, ord, &sc);
	base_nmeas = sc.shape.nmeas;
	plan = sift_plan_cache_get(rel, CurrentMemoryContext);
	ref = sift_f2_scope_ref(plan, ord);
	if (ref != NULL)
	{
		uint32		schema_hash = 0;

		if (sift_plan_scope_map_get(plan, ord, ref->meta_gen, &schema_hash, &cached_maps, &dims_layout, &has_base_bins, &base_bins))
		{
			have_meta = true;
			if (!sift_f2s_is_table(store) || schema_hash == store->schema->hash)
			{
				if (sift_f2s_maps_possible(store, &sc))
					(void) sift_f2s_bind_maps(&sc, store, &cached_maps);
			}
			else
			{
				dims_layout.has_entity_month = false;
				dims_layout.ndims = 0;
				dims_layout.nrollups = 0;
				has_base_bins = false;
				memset(&base_bins, 0, sizeof(base_bins));
			}
		}
		else
		{
			sift_horizon_vacuum_read_begin(rel);
			PG_TRY();
			{
				plan = sift_plan_cache_get(rel, CurrentMemoryContext);
				ref = sift_f2_scope_ref(plan, ord);
				if (ref != NULL)
				{
					have_meta = true;
					sift_f2_scope_open_ref(rel, ref, &meta, SIFT_SMETA_OPEN_LAZY_TOPK);
					if (sift_f2s_schema_matches(store, &meta))
					{
						if (sift_f2s_maps_possible(store, &sc))
							(void) sift_f2s_maps_of(&sc, store, &meta);
						sift_f2s_dims_layout(store, &meta, &dims_layout);
						dims_layout.has_entity_month = (meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && meta.entity_month.len > 0;
						has_base_bins = meta.has_base_bins;
						base_bins = meta.base_bins;
					}
					sift_plan_scope_map_put(plan, ord, ref->meta_gen, meta.hdr.schema_hash, &meta.map_meas, &dims_layout, has_base_bins, &base_bins);
					sift_scope_meta_close(&meta);
				}
			}
			PG_FINALLY();
			{
				sift_horizon_vacuum_read_end(rel);
			}
			PG_END_TRY();
		}
	}
	if (have_meta)
	{
		const uint32 base_mask = base_nmeas >= 32 ? UINT32_MAX : (UINT32_C(1) << base_nmeas) - 1;

		sc.shape.bin_meas &= ~base_mask;
		for (int m = 0; m < base_nmeas; m++)
			memset(sc.bin_cut[m], 0, sizeof(sc.bin_cut[m]));
		if (has_base_bins)
		{
			const uint32 bins = base_bins.bin_meas & base_mask;

			sc.shape.bin_meas |= bins;
			for (int m = 0; m < base_nmeas; m++)
				if ((bins >> m) & 1)
					memcpy(sc.bin_cut[m], base_bins.bin_cut[m], sizeof(sc.bin_cut[m]));
		}
	}
	*out = (SiftF2ScopeLayout) {.member_col = member_def(store, ord)->attno,.time_col = sc.time_leaf >= 0 ? store->schema->cols[sc.time_leaf].attno : 0,.has_entity_month = dims_layout.has_entity_month,.nmeas = sc.shape.nmeas,
	.float_meas = sc.shape.float_meas,.ndims = dims_layout.ndims,.nrollups = dims_layout.nrollups};
	memcpy(out->dims, dims_layout.dims, sizeof(out->dims));
	memcpy(out->rollups, dims_layout.rollups, sizeof(out->rollups));
	for (int m = 0; m < sc.shape.nmeas; m++)
	{
		out->meas_col[m] = store->schema->cols[sc.meas_leaf[m]].attno;
		out->meas_path[m] = (sc.path_meas >> m & 1) ? sc.meas_leaf[m] + 1 : 0;
		out->meas_scale[m] = store->schema->cols[sc.meas_leaf[m]].scale;
		if ((sc.shape.bin_meas >> m) & 1)
		{
			out->bin_meas |= UINT32_C(1) << m;
			out->bin_cut[m][0] = sc.bin_cut[m][0];
			out->bin_cut[m][1] = sc.bin_cut[m][1];
		}
	}
	for (int i = 0; sc.map_meas != NULL && i < sc.map_meas->n; i++)
	{
		const SiftScopeMapMeasure *m = &sc.map_meas->entry[i];

		out->meas_path[m->slot] = m->val_leaf + 1;
		memcpy(out->meas_key[m->slot], m->key, sizeof(m->key));
		if (m->has_bins)
		{
			out->bin_meas |= 1U << m->slot;
			out->bin_cut[m->slot][0] = m->bin_cut[0];
			out->bin_cut[m->slot][1] = m->bin_cut[1];
		}
		if (m->complete)
			out->complete_map_meas |= UINT32_C(1) << m->slot;
	}
	return true;
}
