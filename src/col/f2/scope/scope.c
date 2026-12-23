/*
 * col/f2/scope/scope.c - the scope summaries of a relation of format major 2, a sift_col index or a sift_table (f2_scope.h): the shape of the cubes the leaves of the relation make, the pairs of a
 * scope read from the btree of its relation, and the summary opened for a query. The granules of the entity parts are in f2_scope_ent.c, the build and the refresh in f2_scope_build.c.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/pg_class_d.h"
#include "nodes/bitmapset.h"
#include "catalog/pg_type.h"
#include "miscadmin.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"

#include "col/f2/del/delvec.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/cache.h"
#include "col/f2/marks.h"
#include "col/f2/derived/derived.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/plan_synopsis.h"
#include "col/f2/del/pend.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/schema.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/part/vis.h"
#include "col/scope/scope.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/memtrack.h"
#include "core/page_io.h"

#include "col/f2/scope/int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/list_cube.h"
#include "col/f2/scope/map_meas.h"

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
	if (leaf == sc->member_leaf || leaf == sc->time_leaf || sift_f2s_key_order_leaf(store, leaf) || (d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE)))
		return true;
	if (sift_f2s_map_reads(store, sc, leaf) || sift_f2s_list_reads(store, sc, leaf))
		return true;
	if (layout != NULL ? layout_dim_reads_leaf(store, layout, leaf) : sift_f2s_dim_reads(store, sc, leaf))
		return true;
	return sift_f2s_kept(store, sc->spec, leaf) && (sift_f2s_measure_leaf(d) || sift_f2s_ring_kind(d) != 0 || (sift_f2s_plain_leaf(d) && d->type == SIFT_COLT_BOOL));
}

bool
sift_f2_scope_reads_any(Relation rel, const int16 *leaves, int n)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	const SiftPlanSnapshot *plan = sift_f2s_nscopes(store) > 0 ? sift_plan_cache_get(rel, CurrentMemoryContext) : NULL;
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
	Relation	heap = rel->rd_index == NULL ? rel : table_open(sift_scope_fact_oid(rel), AccessShareLock);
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

	cfg->topk = m->hdr.topk;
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
		return !sift_mm_any(base->shape.bin_meas);
	if (!sift_mm_eq(meta->base_bins.bin_meas, base->shape.bin_meas))
		return false;
	for (int m = 0; m < base->shape.nmeas; m++)
		if (sift_mm_test(base->shape.bin_meas, (uint32) m) &&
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

static void
close_reader(SiftF2Scope *sc)
{
	SiftF2ScopeParts *p = sc->entity.arg;
	if (p && p->pm && p->pm->probe)
		sift_spm_free(p->pm);
	sift_scope_meta_close(&sc->meta);
}

static SiftF2Scope *
scope_abandon(SiftF2Scope *sc, MemoryContext cx, MemoryContext old, Relation rel, Relation heap, const char *reason)
{
	SIFT_XS_WHY(fallback, reason);
	close_reader(sc);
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

typedef struct ScopeBridgeRead
{
	SiftF2ScopeParts *p;
	const SiftPlanSnapshot *plan;
	const SiftGenMap *live;
	const uint32 *where;
	const SiftGenMap *named;
	const SiftGenMap *part_ids;
	SiftBridgeDeletes dead;
} ScopeBridgeRead;

static bool
bridge_resolve(ScopeBridgeRead *b, uint64 gen, uint64 sig, uint32 hop, SiftPartDesc *out, uint64 *part_id, const SiftPendDelIndex **dead)
{
	SiftPartDesc old_parts[SIFT_BRIDGE_MAX_OLD];
	uint64		new_gens[SIFT_BRIDGE_MAX_NEW];
	uint64		new_sigs[SIFT_BRIDGE_MAX_NEW];
	uint32		at, nold, nnew, from;
	SiftF2ScopeParts *p = b->p;
	MemoryContext cx = GetMemoryChunkContext(p);
	const SiftPendDelIndex *descendant_dead;
	if (sift_f2s_gen_map_find(b->live, gen, &at))
	{
		uint32		k = b->where[2 * at];

		*out = b->plan->partlists[k].parts[b->where[2 * at + 1]];
		*part_id = b->plan->partitions[k].part_id;
		if (hop != 0 && b->plan->tails != NULL && b->plan->tails[k].has_col_delta)
			return false;
		return sift_f2s_bridge_deletes(p->rel, p->snap, out, *part_id, sig, &b->dead);
	}
	if (hop == SIFT_BRIDGE_MAX_HOPS ||
		!sift_f2s_bridge_lookup(p->rel, gen, out, part_id, old_parts, &nold, new_gens, new_sigs, &nnew))
		return false;
	if (hop != 0 && !sift_f2s_bridge_deletes(p->rel, p->snap, out, *part_id, sig, &b->dead))
		return false;
	for (uint32 j = 0; j < nold; j++)
		if (sift_f2s_gen_map_find(b->live, old_parts[j].part_gen, &at))
			return false;
	sift_f2s_bridge_mark_replacements(p, cx, new_gens, nnew);
	from = b->dead.n;
	for (uint32 j = 0; j < nnew; j++)
	{
		SiftPartDesc replacement;

		if (!bridge_resolve(b, new_gens[j], new_sigs[j], hop + 1, &replacement, part_id, NULL))
			return false;
	}
	descendant_dead = from < b->dead.n ?
		sift_pdel_idx_build(b->dead.tids + from, (int) (b->dead.n - from)) : NULL;
	if (dead != NULL)
		*dead = descendant_dead;
	for (uint32 j = 0; j < nold; j++)
		if (!sift_f2s_gen_map_find(b->named, old_parts[j].part_gen, &at) && !sift_f2s_bridge_is_replacement(p, old_parts[j].part_gen))
			sift_f2s_bridge_mark_unnamed(p, cx, &old_parts[j], *part_id, descendant_dead);
	return sift_f2s_gen_map_find(b->part_ids, *part_id + 1, &at);
}

static bool
named_part_skippable(const SiftF2ScopeParts *p, const SiftScopeMeta *m, const SiftScopePartMapEntry *e,
					 bool time_dirty, SiftScopeReadMask *mask, bool *ready, bool *can_prune)
{
	if (!*ready)
	{
		*ready = true;
		*can_prune = !p->added_span.all && !time_dirty;
		if (*can_prune)
			sift_scope_rmask_build(m, p->fkeys, p->nfkeys, NULL, 0, NULL, &p->added_span, mask);
	}
	return *can_prune && !sift_rmask_want_span(mask, e->base_granule_idx, e->ngranules);
}

static int
scope_slot_by_base(const void *a, const void *b)
{
	const SiftF2ScopeSlot *x = a,
			   *y = b;

	return x->base < y->base ? -1 : x->base > y->base;
}

uint64
sift_f2s_named_parts(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan, const SiftScopeMeta *m)
{
	const SiftF2Rel f = sift_f2_store_rel(p->store);
	const int	time_slot = sift_f2s_time_slot(p, &f);
	SiftGenMap	plan_map;
	SiftGenMap	meta_map;
	SiftGenMap	part_ids;
	SiftScopeReadMask span_mask = {0};
	bool		bridge_pinned = false,
				mask_ready = false,
				can_prune = false,
				time_dirty = p->sc->time_leaf < 0 || plan->tails == NULL;
	uint64		missing = 0;
	uint32		nplan = 0;
	uint32	   *plan_where;
	ScopeBridgeRead bridge;

	p->skipped_missing = false;
	for (int k = 0; k < plan->npartitions; k++)
	{
		nplan += plan->partlists[k].nparts;
		if (!time_dirty && plan->tails[k].has_col_delta &&
			(time_slot < 0 || (plan->tails[k].col_delta.flags & SIFT_CDLA_DIRTY_TIME(time_slot)) != 0))
			time_dirty = true;
	}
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
	bridge = (ScopeBridgeRead) {.p = p,.plan = plan,.live = &plan_map,.where = plan_where,.named = &meta_map,.part_ids = &part_ids};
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
			SiftPartDesc desc;
			uint64		part_id;
			const SiftPendDelIndex *dead = NULL;

			if (!bridge_pinned)
			{
				sift_f2s_bridge_pin(p, GetMemoryChunkContext(p), p->rel);
				sift_f2s_meta_map(m, &meta_map);
				sift_f2s_plan_part_map(plan, &part_ids);
				bridge_pinned = true;
			}
			if (!bridge_resolve(&bridge, e->part_gen, 0, 0, &desc, &part_id, &dead))
			{
				if (named_part_skippable(p, m, e, time_dirty, &span_mask, &mask_ready, &can_prune))
				{
					p->skipped_missing = true;
					continue;
				}
				missing = e->part_gen;
				break;
			}
			SiftF2ScopeSlot *sl = sift_f2s_parts_add(p, &desc, part_id, e->base_granule_idx, e->ngranules);

			sl->bridge_dead = dead;
			sl->phys_first = sift_v3_part_phys_first_at(m, i);
			continue;
		}
		k = (int) plan_where[2 * at];
		j = (int) plan_where[2 * at + 1];
		sift_f2s_parts_add(p, &plan->partlists[k].parts[j], plan->partitions[k].part_id,
						   e->base_granule_idx, e->ngranules)->phys_first = sift_v3_part_phys_first_at(m, i);
	}
	if (p->n > 1)
		qsort(p->s, p->n, sizeof(SiftF2ScopeSlot), scope_slot_by_base);
	if (span_mask.want != NULL)
		pfree(span_mask.want);
	if (missing != 0 && bridge_pinned)
		sift_f2s_bridge_unpin(p);
	p->bridged = missing == 0 && bridge_pinned;
	p->bridge_rows = bridge.dead.n;
	if (bridge.dead.tids != NULL)
		pfree(bridge.dead.tids);
	return missing;
}

uint16
sift_f2s_stored_measures(const SiftF2ScopeCfg *sc, const SiftScopeMeta *meta)
{
	if (meta->list_meas.n != 0)
		return sift_scope_list_meas_end(&meta->list_meas);
	if (meta->map_meas.n != 0)
		return meta->map_meas.entry[0].slot + meta->map_meas.n;
	for (uint32 k = 0; sift_mm_any(sc->path_meas) && k < meta->hdr.nkeys; k++)
	{
		SiftScopeL2Root root;
		SiftScopeCubeAcc cube;
		uint16		nmeas;

		if (!sift_scope_key_cube_mask(meta, sift_scope_root_at(meta, k, &root), SIFT_SCOPE_NO_MONTH, (SiftScopeNeedMask) {0}, &cube))
			continue;
		nmeas = cube.shape.nmeas;
		sift_scube_free(&cube);
		return nmeas;
	}
	return sc->shape.nmeas;
}

void
sift_f2s_storage_cfg(const SiftScopeStorage *storage, const SiftF2Store *store, int ord, SiftF2ScopeCfg *cfg)
{
	if (storage->summaries == storage->base)
		sift_f2s_cfg(storage->base, store, ord, cfg);
	else
	{
		SiftScopeOptions options;

		sift_scope_am_options(storage->summaries, &options);
		sift_f2s_cfg_options(storage->base, store, ord, &options, cfg, false);
		cfg->summary = storage->summaries->rd_locator;
		cfg->owner = storage->summaries;
	}
}

/* live: the rows the summary lacks or counts too many for the snapshot are read from the parts (f2_scope_over.c); NULL when it cannot be served from the summary and the parts */
static SiftF2Scope *
scope_open(const SiftScopeStorage *storage, int ord, Snapshot snap, int excl_col, bool live, const int64 *keys, uint32 nkeys, SiftKeyMap *km, SiftMeasMask measures, uint32 dim_mask, const List *maps, SiftScopeSpan span, bool distinct, bool complete_maps, bool dim_bins)
{
	Relation	rel = storage->base;
	Relation	owner = storage->summaries;
	SiftF2Store *store = sift_f2_store_open(rel);
	bool		retried = false;

retry_manifest:;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope reader");
	const SiftPlanSnapshot *plan = sift_plan_hydrated_get(rel, cx);
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftF2Scope *sc = palloc0(sizeof(SiftF2Scope));
	SiftF2ScopeCfg *cfg = palloc(sizeof(SiftF2ScopeCfg));
	SiftF2ScopeParts *p;
	const SiftManifestScopeRef *ref = sift_scope_storage_ref(storage, plan, ord);
	uint64		missing;
	Relation	heap = sift_f2s_is_table(store) ? rel : table_open(sift_scope_fact_oid(rel), AccessShareLock);

	if (ref == NULL)
		return scope_abandon(sc, cx, old, rel, heap, "summary reference is missing");
	sift_f2_scope_open_ref(owner, ref, &sc->meta, SIFT_SMETA_OPEN_LAZY_TOPK);
	if (!sift_f2s_schema_matches(store, &sc->meta))
	{
		if (live)
			return scope_abandon(sc, cx, old, rel, heap, "summary schema differs from the current schema");
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the summary of scope %d of \"%s\" is of the columns the table had before it was altered", ord, RelationGetRelationName(rel)),
						errhint("Run VACUUM on the table: it builds the summary again.")));
	}
	sift_f2s_storage_cfg(storage, store, ord, cfg);
	if (!(sc->meta.hdr.flags & SIFT_SMETA_DSETS))
		cfg->shape.ndsets = 0;
	if (distinct && cfg->shape.ndsets == 0)
		return scope_abandon(sc, cx, old, rel, heap, "distinct values cannot be repaired");
	if (!sift_f2s_maps_of(cfg, store, &sc->meta) || !sift_f2s_lists_of(cfg, store, &sc->meta))
		return scope_abandon(sc, cx, old, rel, heap, "summary map or list layout changed");
	cfg->shape.nmeas = sift_f2s_stored_measures(cfg, &sc->meta);
	if (sc->meta.hdr.dset_filter_meas_p1 == 0)
	{
		cfg->dset_filter_meas = -1;
		cfg->shape.ndsets = (sc->meta.hdr.flags & SIFT_SMETA_DSETS) ? 1 : 0;
	}
	else
	{
		const int	fm = sift_scope_dset_filter_meas(&sc->meta);

		if (fm < 0 || fm >= cfg->shape.nmeas)
			return scope_abandon(sc, cx, old, rel, heap, "distinct filter measure is missing");
		cfg->dset_filter_meas = fm;
		cfg->shape.ndsets = 2;
	}
	{
		const SiftMeasMask valid_mask = sift_mm_low_bits(cfg->shape.nmeas);
		const int	base = sift_f2s_base_measures(cfg);
		const SiftMeasMask base_mask = sift_mm_low_bits((uint32) base);

		if (sift_mm_any(sift_mm_andnot(measures, valid_mask)) || !sift_f2s_maps_match(cfg, maps))
			return scope_abandon(sc, cx, old, rel, heap, "requested measures are missing from the summary");
		cfg->shape.float_meas = sift_mm_and(cfg->shape.float_meas, valid_mask);
		cfg->shape.bin_meas = sift_mm_and(cfg->shape.bin_meas, sift_mm_andnot(valid_mask, base_mask));
		for (int m = 0; m < base; m++)
			memset(cfg->bin_cut[m], 0, sizeof(cfg->bin_cut[m]));
		if (sc->meta.has_base_bins)
		{
			const SiftMeasMask base_bins = sift_mm_and(sc->meta.base_bins.bin_meas, sift_mm_and(base_mask, valid_mask));

			cfg->shape.bin_meas = sift_mm_or(cfg->shape.bin_meas, base_bins);
			for (int m = 0; m < base; m++)
				if (sift_mm_test(base_bins, (uint32) m))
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

				if (!sift_scope_key_cube_mask(&sc->meta, sift_scope_root_at(&sc->meta, k, &root), SIFT_SCOPE_NO_MONTH, (SiftScopeNeedMask) {.dim_bins = true}, &cube))
					continue;
				has_legacy_base = sift_mm_any(sift_mm_and(cube.shape.bin_meas, base_mask));
				sift_scube_free(&cube);
				if (has_legacy_base)
					return scope_abandon(sc, cx, old, rel, heap, "summary lacks dimension bins");
				break;
			}
		}
	}
	if (complete_maps)
	{
		const int	base = sift_f2s_base_measures(cfg);
		const SiftMeasMask base_mask = sift_mm_low_bits((uint32) base);
		const SiftMeasMask map_mask = sift_mm_andnot(sift_mm_andnot(measures, base_mask), cfg->list_slot_mask);

		if (!sift_mm_any(map_mask) || cfg->map_meas == NULL)
			return scope_abandon(sc, cx, old, rel, heap, "requested map measures are missing");
		for (int i = 0; i < cfg->map_meas->n; i++)
		{
			const SiftScopeMapMeasure *m = &cfg->map_meas->entry[i];

			if (sift_mm_test(map_mask, m->slot) && !m->complete)
				return scope_abandon(sc, cx, old, rel, heap, "summary map is incomplete");
		}
	}
	sift_f2s_cfg_rings_of(cfg, store, &sc->meta);
	sift_f2s_dims_of(cfg, store, &sc->meta);
	if (live && !dim_bins)
		cfg->shape.dim_bins = false;
	cfg->mem = sift_f2s_mem_open(heap, owner, store, cfg, false);
	p = sift_f2s_parts_new(rel, store, heap, cfg, snap, NULL, sc->meta.hdr.nparts);
	sc->entity.arg = p;
	{
		const int	base = sift_f2s_base_measures(cfg);
		const SiftMeasMask base_mask = sift_mm_low_bits((uint32) base);
		const SiftMeasMask virt_mask = sift_mm_andnot(measures, base_mask);

		p->path_meas = sift_mm_and(measures, cfg->path_meas);
		p->map_meas = sift_mm_andnot(virt_mask, cfg->list_slot_mask);
		p->list_meas = sift_mm_and(virt_mask, cfg->list_slot_mask);
		p->need_complete_maps = complete_maps;
		uint16		rollup_mask = 0;

		if (live && dim_mask != 0)
			for (uint8 r = 0; r < sc->meta.nrollups_meta; r++)
			{
				uint32		rm = 0;

				for (uint8 i = 0; i < sc->meta.rollup_def[r].nd; i++)
					rm |= UINT32_C(1) << sc->meta.rollup_def[r].dim[i];
				if ((dim_mask & ~rm) == 0)
					rollup_mask |= (uint16) (1U << r);
			}
		p->need = (SiftScopeNeedMask) {
			.meas_mask = live ? sift_mm_and(measures, base_mask) : SIFT_MM_ALL,
			.dim_mask = live ? dim_mask : UINT32_MAX,
			.map_mask = live ? sift_mm_or(p->map_meas, p->list_meas) : SIFT_MM_ALL,
			.rollup_mask = live ? rollup_mask : UINT16_MAX,
			.dset_mask = live ? (distinct ? UINT8_MAX : 0) : UINT8_MAX,
			.distinct = live ? distinct : true,
			.dim_bins = live ? dim_bins : true
		};
		p->added_span = span;
	}
	p->excl_leaf = excl_col > 0 ? store->att_first[excl_col] : -1;
	p->km = km;
	sift_f2s_parts_meta(p, &sc->meta);
	p->fkeys = keys;
	p->nfkeys = nkeys;
	missing = sift_f2s_named_parts(p, plan, &sc->meta);
	if (live && (missing != 0 || p->skipped_missing))
	{
		if (missing != 0 && !retried && sift_col_meta_read(rel).manifest_version != plan->manifest_version)
		{
			retried = true;
			(void) scope_abandon(sc, cx, old, rel, heap, NULL);
			goto retry_manifest;
		}
		if (owner != rel)
			sift_derived_request_delayed(owner);
		else
			(void) sift_f2_maint_request_tier(rel, SIFT_MK_SCOPE_REFRESH, SIFT_TIER_P1, 0, NULL);
		if (missing != 0)
			return scope_abandon(sc, cx, old, rel, heap, "compacted summary part has no usable bridge");
	}
	if (live && p->bridged)
	{
		if (owner != rel)
			sift_derived_request_delayed(owner);
		else
			(void) sift_f2_maint_request_tier(rel, SIFT_MK_SCOPE_REFRESH, SIFT_TIER_P1, 0, NULL);
	}
	if (missing != 0)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the summary of scope %d of \"%s\" describes part %llu, which a compaction has replaced", ord,
																					RelationGetRelationName(rel), (unsigned long long) missing),
						errhint("Run VACUUM on the table: it builds the summary again.")));
	if (!sift_scope_serves_null_filter(&sc->meta, p->excl_leaf))
	{
		if (live)
			return scope_abandon(sc, cx, old, rel, heap, "summary does not cover the NULL filter");
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("the summary of scope %d of \"%s\" does not serve that NULL filter", ord, RelationGetRelationName(rel)),
						errhint("Run VACUUM on the table: it builds the summary again.")));
	}
	if (live && !sift_f2s_pair_edits(owner, ord, &sc->meta, snap, keys, nkeys, km, &sc->changed, &sc->nchanged))
		return scope_abandon(sc, cx, old, rel, heap, "pair multiplicity changed");
	if (live && p->skipped_missing && sc->nchanged > 0)
		return scope_abandon(sc, cx, old, rel, heap, "compacted summary part has no usable bridge");
	p->pair_gen = live ? ref->meta_gen : 0;
	p->membership_epoch = owner != rel && sc->meta.hdr.meta_epoch != 0 ? sc->meta.hdr.meta_epoch : p->pair_gen;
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
				return scope_abandon(sc, cx, old, rel, heap, "pair edit limit exceeded");
			p->changed = sc->changed;
			p->nchanged = sc->nchanged;
			if (all_stored && sc->nchanged > 0)
				p->pm = sift_f2s_object_pairs(p);
			else if (!all_stored)
			{
				p->pm = sift_f2s_probe_pairs(heap, owner, cfg, snap, km, keys, nkeys);
				if (p->pm == NULL)
					p->pm = sift_f2s_load_pairs(heap, owner, cfg, snap, km, false);
				if (!sift_f2s_mem_translate_transient(cfg, words, nwords, &sc->changed, &sc->nchanged, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS))
					return scope_abandon(sc, cx, old, rel, heap, "pair edit limit exceeded");
				p->changed = sc->changed;
				p->nchanged = sc->nchanged;
			}
		}
		else
			p->pm = sift_f2s_object_pairs(p);
	}
	if (live && sc->nchanged > 0 && keys_unmoved(sc, p))
		sc->nchanged = p->nchanged = 0;
	if (live && sc->nchanged > 0 && nkeys == 0)
		p->nkey_edits = sift_scope_dirty_fast(&sc->meta, p->pm, sc->changed, sc->nchanged, &p->key_edits);
	if (live && !sift_f2s_overlay_open(p, plan, &sc->meta))
		return scope_abandon(sc, cx, old, rel, heap, "overlay columns cannot be decoded exactly");
	if (live && p->added != NULL)
		count_added(p);
	if (!live)
		sift_f2s_stored_visibility(p, plan);
	p->meta_dual_excl = (sc->meta.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
	p->meta_excl_covered = (p->meta_dual_excl || (sc->meta.hdr.flags & SIFT_SMETA_NULL_FILTERED)) &&
		p->excl_leaf >= 0 && p->excl_leaf == sift_scope_null_filter_leaf(&sc->meta);
	p->need_summary_excl = p->excl_leaf >= 0 && !p->meta_excl_covered;
	p->any_dirty = p->need_summary_excl;
	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *slot = &p->s[i];

		slot->dirty = !slot->pruned && slot->part_gen != 0 && (slot->d.dv_blk != InvalidBlockNumber || slot->unseen);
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
	sc->patched_leaves = p->patched_leaves;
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
	return scope_open(&(SiftScopeStorage) {rel, rel}, ord, snap, excl_col, false, NULL, 0, NULL, SIFT_MM_ZERO, UINT32_MAX, NIL, SIFT_SPAN_ALL, false, false, true);
}

/* The summary read for the snapshot of a statement whatever the parts and the slabs hold that it does not count, and the pairs of the keys it reads as the journal says they changed (NULL: it cannot be served, the join answers) */
SiftF2Scope *
sift_f2_scope_open_storage(const SiftScopeStorage *storage, int ord, Snapshot snap, int excl_col, const int64 *keys, uint32 nkeys, SiftKeyMap *km, SiftMeasMask measures, uint32 dim_mask, const List *maps, SiftScopeSpan span, bool distinct, bool complete_maps, bool dim_bins)
{
	Relation	rel = storage->base;
	Relation	summary = storage->summaries;
	SiftF2Store *store = sift_f2_store_open(rel);
	SiftF2Scope *volatile sc = NULL;

	const SiftScopeReadiness readiness = sift_f2s_readiness(rel, snap);
	static const char *const reasons[] = {
		[SIFT_SCOPE_STALE] = "scope index is stale",
		[SIFT_SCOPE_SERIALIZABLE] = "serializable transactions require a join",
		[SIFT_SCOPE_TRACKING_UNSEALED] = "scope change tracking is not sealed",
		[SIFT_SCOPE_SNAPSHOT] = "scope reads require an MVCC snapshot",
		[SIFT_SCOPE_STAGED] = "scope index has staged changes"
	};

	if (readiness != SIFT_SCOPE_READY || (summary == rel && !sift_f2s_supported(rel, store, ord)))
	{
		SIFT_XS_WHY(fallback, readiness == SIFT_SCOPE_READY ? "scope layout is unsupported" : reasons[readiness]);
		return NULL;
	}
	if (summary != rel)
	{
		sift_horizon_vacuum_read_begin(rel);
		sift_horizon_vacuum_read_begin(summary);
		PG_TRY();
		{ sc = scope_open(storage, ord, snap, excl_col, true, keys, nkeys, km, measures, dim_mask, maps, span, distinct, complete_maps, dim_bins); }
		PG_CATCH();
		{
			sift_horizon_vacuum_read_end(summary);
			sift_horizon_vacuum_read_end(rel);
			PG_RE_THROW();
		}
		PG_END_TRY();
		if (sc == NULL)
		{
			sift_horizon_vacuum_read_end(summary);
			sift_horizon_vacuum_read_end(rel);
		}
		else
			sc->summary = summary;
		return sc;
	}
	return scope_open(storage, ord, snap, excl_col, true, keys, nkeys, km, measures, dim_mask, maps, span, distinct, complete_maps, dim_bins);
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

	close_reader(sc);
	if (sc->summary != NULL)
	{
		sift_horizon_vacuum_read_end(sc->summary);
		sift_horizon_vacuum_read_end(sc->rel);
		relation_close(sc->summary, NoLock);
	}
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
sift_f2_scope_layout_storage(const SiftScopeStorage *storage, int ord, SiftF2ScopeLayout *out)
{
	Relation	rel = storage->base, owner = storage->summaries;
	const SiftF2Store *store = sift_f2_store_open(rel);
	SiftF2ScopeCfg sc;
	SiftScopeMeta meta;
	SiftScopeMapMeasures cached_maps;
	SiftScopeBaseBins base_bins = {0};
	bool		have_meta = false, has_base_bins = false;
	int			base_nmeas, topk = 0;
	const SiftPlanSnapshot *plan;
	const SiftManifestScopeRef *ref;
	SiftF2ScopeLayout dims_layout = {0};
	uint64      summary_gen = 0;
	Bitmapset  *rings = NULL;

	if (owner == rel && !sift_f2s_supported(rel, store, ord))
		return false;
	sift_f2s_storage_cfg(storage, store, ord, &sc);
	base_nmeas = sc.shape.nmeas;
	if (owner != rel)
		have_meta = sift_scope_plan_synopsis_fill_layout(rel, owner, store, sc.time_leaf, &dims_layout, &has_base_bins, &base_bins, &summary_gen, &topk, &rings);
	if (!have_meta)
	{
		const SiftPlanSnapshot *owner_plan = owner == rel ? (plan = sift_plan_cache_get(rel, CurrentMemoryContext)) : ((plan = sift_plan_cache_get(rel, CurrentMemoryContext)), sift_plan_cache_get(owner, CurrentMemoryContext));

		ref = sift_scope_storage_ref(storage, plan, ord);
		if (ref != NULL)
		{
			uint32		schema_hash = 0;

			if (sift_plan_scope_map_get(owner_plan, ord, ref->meta_gen, &schema_hash, &cached_maps, &dims_layout, &has_base_bins, &base_bins))
			{
				have_meta = true;
				if (!sift_f2s_is_table(store) || schema_hash == store->schema->hash)
				{
					if (sift_f2s_maps_possible(store, &sc))
						(void) sift_f2s_bind_maps(&sc, store, &cached_maps);
					if (owner != rel)
					{
						summary_gen = ref->meta_gen;
						topk = sc.topk;
						rings = dims_layout.ring_cols;
					}
				}
				else
				{
					dims_layout.has_entity_month = dims_layout.has_em_day_masks = dims_layout.has_dsets = false;
					dims_layout.ndims = dims_layout.nrollups = dims_layout.nlist_cubes = 0;
					has_base_bins = false;
					memset(&base_bins, 0, sizeof(base_bins));
				}
			}
			else
			{
				sift_horizon_vacuum_read_begin(owner);
				PG_TRY();
				{
					plan = sift_plan_cache_get(rel, CurrentMemoryContext);
					owner_plan = owner == rel ? plan : sift_plan_cache_get(owner, CurrentMemoryContext);
					ref = sift_scope_storage_ref(storage, plan, ord);
					if (ref != NULL)
					{
						have_meta = true;
						sift_f2_scope_open_ref(owner, ref, &meta, SIFT_SMETA_OPEN_LAZY_TOPK);
						if (sift_f2s_schema_matches(store, &meta))
						{
							if (sift_f2s_maps_possible(store, &sc))
								(void) sift_f2s_maps_of(&sc, store, &meta);
							sift_f2s_dims_layout(store, &meta, &dims_layout);
							dims_layout.has_entity_month = (meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && meta.entity_month.len > 0;
							dims_layout.has_em_day_masks = dims_layout.has_entity_month && (meta.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0; dims_layout.has_dsets = (meta.hdr.flags & SIFT_SMETA_DSETS) != 0;
							sift_f2s_list_cube_layout(&meta, &dims_layout);
							has_base_bins = meta.has_base_bins;
							base_bins = meta.base_bins;
							if (owner != rel)
							{
								sift_f2s_cfg_rings_of(&sc, store, &meta);
								summary_gen = ref->meta_gen;
								topk = sc.topk;
								if (sc.nrings > 0)
									rings = bms_add_member(rings, store->schema->cols[sc.time_leaf].attno);
								for (int q = 1; q < sc.nrings; q++)
									rings = bms_add_member(rings, store->schema->cols[sc.ring_leaf[q - 1]].attno);
								dims_layout.ring_cols = rings;
							}
						}
						sift_plan_scope_map_put(owner_plan, ord, ref->meta_gen, meta.hdr.schema_hash, &meta.map_meas, &dims_layout, has_base_bins, &base_bins);
						sift_scope_meta_close(&meta);
					}
				}
				PG_FINALLY();
				{
					sift_horizon_vacuum_read_end(owner);
				}
				PG_END_TRY();
			}
		}
	}
	if (owner != rel && !have_meta)
		return false;
	if (have_meta)
	{
		const SiftMeasMask base_mask = sift_mm_low_bits((uint32) base_nmeas);

		sc.shape.bin_meas = sift_mm_andnot(sc.shape.bin_meas, base_mask);
		for (int m = 0; m < base_nmeas; m++)
			memset(sc.bin_cut[m], 0, sizeof(sc.bin_cut[m]));
		if (has_base_bins)
		{
			const SiftMeasMask bins = sift_mm_and(base_bins.bin_meas, base_mask);

			sc.shape.bin_meas = sift_mm_or(sc.shape.bin_meas, bins);
			for (int m = 0; m < base_nmeas; m++)
				if (sift_mm_test(bins, (uint32) m))
					memcpy(sc.bin_cut[m], base_bins.bin_cut[m], sizeof(sc.bin_cut[m]));
		}
	}
	*out = (SiftF2ScopeLayout) {.summary_gen = summary_gen,.ring_cols = rings,.topk = topk,.member_col = store->schema->cols[sc.member_leaf].attno,.time_col = sc.time_leaf >= 0 ? store->schema->cols[sc.time_leaf].attno : 0,.has_entity_month = dims_layout.has_entity_month,.has_em_day_masks = dims_layout.has_em_day_masks,.has_dsets = dims_layout.has_dsets,.nmeas = sc.shape.nmeas,
	.float_meas = sc.shape.float_meas,.ndims = dims_layout.ndims,.nrollups = dims_layout.nrollups,.nlist_cubes = dims_layout.nlist_cubes};
	memcpy(out->dims, dims_layout.dims, sizeof(out->dims)); memcpy(out->rollups, dims_layout.rollups, sizeof(out->rollups)); memcpy(out->list_cubes, dims_layout.list_cubes, sizeof(out->list_cubes));
	for (int m = 0; m < sc.shape.nmeas; m++)
	{
		out->meas_col[m] = store->schema->cols[sc.meas_leaf[m]].attno;
		out->meas_path[m] = sift_mm_test(sc.path_meas, (uint32) m) ? sc.meas_leaf[m] + 1 : 0;
		out->meas_scale[m] = store->schema->cols[sc.meas_leaf[m]].scale;
		if (sift_mm_test(sc.shape.bin_meas, (uint32) m))
		{
			sift_mm_set(&out->bin_meas, (uint32) m);
			out->bin_cut[m][0] = sc.bin_cut[m][0];
			out->bin_cut[m][1] = sc.bin_cut[m][1];
		}
	}
	for (int i = 0; sc.map_meas != NULL && i < sc.map_meas->n; i++)
	{
		const SiftScopeMapMeasure *m = &sc.map_meas->entry[i];

		if (!m->key[0])
		{
			out->meas_col[m->slot] = InvalidAttrNumber;
			continue;
		}
		out->meas_path[m->slot] = m->val_leaf + 1;
		memcpy(out->meas_key[m->slot], m->key, sizeof(m->key));
		if (m->has_bins)
		{
			sift_mm_set(&out->bin_meas, m->slot);
			out->bin_cut[m->slot][0] = m->bin_cut[0];
			out->bin_cut[m->slot][1] = m->bin_cut[1];
		}
		if (m->complete)
			sift_mm_set(&out->complete_map_meas, m->slot);
	}
	return true;
}

bool
sift_f2_scope_layout(Relation rel, int ord, SiftF2ScopeLayout *out)
{
	return sift_f2_scope_layout_storage(&(SiftScopeStorage) {rel, rel}, ord, out);
}

SiftKeyMap *
sift_f2_scope_plan_keymap(Relation rel, Oid summary_oid, int ord)
{
	Relation	summary = OidIsValid(summary_oid) ? sift_try_index_open_nowait(summary_oid, AccessShareLock, NULL) : rel;
	SiftKeyMap *km = summary != NULL ? sift_f2_scope_keymap(summary, ord) : NULL;
	if (summary != NULL && summary != rel)
		index_close(summary, NoLock);
	return km;
}

SiftF2Scope *
sift_f2_scope_open_plan(Relation rel, Oid summary_oid, uint64 summary_gen, int ord, Snapshot snap, int excl_col, const int64 *keys, uint32 nkeys, SiftKeyMap *km, SiftMeasMask measures, uint32 dim_mask, const List *maps, SiftScopeSpan span, bool distinct, bool complete_maps, bool dim_bins)
{
	Relation	summary = OidIsValid(summary_oid) ? sift_try_index_open_nowait(summary_oid, AccessShareLock, NULL) : rel;
	SiftF2Scope *sc = summary != NULL ? sift_f2_scope_open_storage(&(SiftScopeStorage) {rel, summary, summary_gen}, ord, snap, excl_col,
																keys, nkeys, km, measures, dim_mask, maps, span, distinct, complete_maps, dim_bins) : NULL;

	if (summary == NULL)
		SIFT_XS_WHY(fallback, "summary index is missing");
	else if (summary != rel && sc == NULL)
		index_close(summary, NoLock);
	return sc;
}
