/*
 * col/f2/scope/cur.c - whether the summary of a scope is what the entity parts and the pairs are now, and whether a snapshot may read it (f2_scope.h), for an index and for a sift_table: the parts
 * it names, the schema of the leaves, the journals of the pairs, the visibility of the rows of its parts, and for a table the column deltas of its partitions.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/relation.h"
#include "access/sysattr.h"
#include "access/table.h"
#include "access/xact.h"
#include "storage/lmgr.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"

#include "col/api/journal.h"
#include "col/f2/f2.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/scope/budget.h"
#include "col/f2/scope/scope.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "col/f2/vacuum/run.h"
#include "core/horizon.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/walk.h"
#include "core/maint/vacuum.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/derived.h"
#include "core/page_io.h"
#include "col/scope/scope.h"
#include "table/f2/col_delta/io.h"

#include "col/f2/scope/impact.h"
#include "col/f2/scope/int.h"
#include "core/memtrack.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"

/* The summary of scope ord the directory names with flag, opened in *m with open_flags (the caller closes it); false when the scope has none */
static bool
object_flagged(Relation rel, int ord, uint8 flag, SiftScopeMeta *m, uint32 open_flags)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, &meta, &n);

	for (int i = 0; i < n; i++)
		if (refs[i].scope_ord == ord && (refs[i].flags & flag))
		{
			sift_f2_scope_open_ref(rel, &refs[i], m, open_flags);
			return true;
		}
	return false;
}

/* The active summary (SIFT_SMETA_OPEN_LAZY_TOPK leaves the rings packed for a read of the header and the parts) */
bool
sift_f2s_object(Relation rel, int ord, SiftScopeMeta *m, uint32 open_flags)
{
	return object_flagged(rel, ord, SIFT_SCOPEREF_ACTIVE, m, open_flags);
}

bool
sift_f2s_prebuilt(Relation rel, int ord, SiftScopeMeta *m)
{
	return object_flagged(rel, ord, SIFT_SCOPEREF_PREBUILT, m, 0);
}

void
sift_f2s_meta_map(const SiftScopeMeta *m, SiftGenMap *gm)
{
	sift_f2s_gen_map_init(gm, m->hdr.nparts);
	for (uint32 e = 0; e < m->hdr.nparts; e++)
	{
		const SiftScopePartMapEntry *part = sift_scope_part_at(m, e, &(SiftScopePartMapEntry) {0});
		uint32		have;

		if (part->part_gen != 0 && !sift_f2s_gen_map_find(gm, part->part_gen, &have))
			sift_f2s_gen_map_put(gm, part->part_gen, e);
	}
}

/*
 * The summary names the parts of the manifest and no other. settled: the inserters of each are older than the snapshot and committed (the deletion vectors are read by the entity side
 * under the snapshot, a deleter at a time), and no partition keeps a slab or a pending delete: what the cubes count is then what the heap, or the versions of the table, show the snapshot.
 */
static bool
parts_match(const SiftPlanSnapshot *plan, const SiftScopeMeta *m, Snapshot snap, bool settled)
{
	FullTransactionId xmin = sift_vis_snap_xmin(snap);
	uint32		named = 0,
				found = 0,
				at;
	SiftGenMap	gm;

	sift_f2s_meta_map(m, &gm);
	for (uint32 i = 0; i <= gm.mask; i++)
		named += gm.gen[i] != 0;
	for (int k = 0; k < plan->npartitions; k++)
	{
		const int	np = plan->partlists[k].nparts;
		const SiftPartDesc *parts = plan->partlists[k].parts;

		if (settled && (plan->tails[k].l0_head != InvalidBlockNumber || plan->tails[k].pd_head != InvalidBlockNumber))
			return false;
		for (int j = 0; j < np; j++)
		{
			if (!settled && !sift_f2s_part_at_watermark(&parts[j], m->hdr.flags))
				continue;
			if (!sift_f2s_gen_map_find(&gm, parts[j].part_gen, &at))
				return false;
			if (settled && !sift_vis_part_inserts_settled(&parts[j], xmin))
				return false;
			found++;
		}
	}
	return found == named;
}

/* The rows of the parts of the plan the summary names: the base rows it covers */
uint64
sift_f2s_named_rows(const SiftPlanSnapshot *plan, const SiftScopeMeta *m)
{
	uint64		rows = 0;
	uint32		at;
	SiftGenMap	gm;

	sift_f2s_meta_map(m, &gm);
	for (int k = 0; k < plan->npartitions; k++)
		for (int j = 0; j < plan->partlists[k].nparts; j++)
			if (sift_f2s_gen_map_find(&gm, plan->partlists[k].parts[j].part_gen, &at))
				rows += plan->partlists[k].parts[j].nrows;
	return rows;
}

static uint64
attrs_bloom(Bitmapset *attrs)
{
	uint64		bloom = 0;

	for (int bit = -1; (bit = bms_next_member(attrs, bit)) >= 0;)
		bloom |= sift_cd_att_bit(bit + FirstLowInvalidHeapAttributeNumber);
	bms_free(attrs);
	return bloom;
}

/* The columns the summary reads or may be asked to read, as the bloom of attributes a column delta page keeps */
uint64
sift_f2s_read_bloom(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *sc, const SiftF2ScopeLayout *layout)
{
	uint64		bloom = 0;

	if (sc->owner != NULL)
		return attrs_bloom(sift_f2s_index_attrs(rel, store, sc));
	for (int l = 0; l < store->ncols; l++)
		if (sift_f2s_is_table(store) ? l == sc->member_leaf || l == sc->time_leaf || sift_f2s_kept(store, sc->spec, l) || sift_f2s_map_reads(store, sc, l) || sift_f2s_list_reads(store, sc, l) : sift_f2s_reads_leaf(store, sc, layout, l))
			bloom |= sift_cd_att_bit(sift_f2_delta_attnum(store, l));
	return bloom;
}

static bool
delta_chain_overlaps(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version, void *arg)
{
	const uint64 bloom = *(const uint64 *) arg;
	const SiftColDeltaPrune prune = {.attnum_bloom = bloom};
	SiftColDeltaChain chain;
	bool		overlaps = false;

	if (!sift_col_delta_read_captured_chain(rel, entry, tail, version, &prune, &chain))
		return false;
	for (int i = 0; i < chain.npages && !overlaps; i++)
		overlaps = (sift_col_delta_page_hdr(sift_col_delta_chain_page(&chain, i))->attnum_bloom & bloom) != 0;
	sift_col_delta_chain_free(&chain);
	return overlaps;
}

static bool
deltas_clear(Relation rel, uint64 version, uint64 bloom)
{
	SiftStructRead read;
	bool volatile clear;

	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		SiftManifestWalk walk = sift_manifest_walk_open(&read);

		clear = (version == 0 || version == walk.version) &&
			!sift_manifest_walk_partitions(&walk, delta_chain_overlaps, &bloom);
		sift_manifest_walk_close(&walk);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return clear;
}

bool
sift_f2s_table_deltas_clear(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *cfg)
{
	return deltas_clear(rel, 0, sift_f2s_read_bloom(rel, store, cfg, NULL));
}

bool
sift_f2s_deltas_clear(Relation rel, const SiftF2Store *store, int ord, uint64 version)
{
	SiftF2ScopeCfg sc;
	SiftF2ScopeLayout l;
	const SiftPlanSnapshot *plan = sift_plan_cache_get(rel, CurrentMemoryContext);
	const SiftF2ScopeLayout *layout = (sift_f2_scope_ref(plan, ord) != NULL && sift_f2_scope_layout(rel, ord, &l)) ? &l : NULL;

	sift_f2s_cfg(rel, store, ord, &sc);
	return sift_f2s_cfg_deltas_clear(rel, store, &sc, layout, version);
}

bool
sift_f2s_cfg_deltas_clear(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftF2ScopeLayout *layout, uint64 version)
{
	SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_DELTAS);
	return deltas_clear(rel, version, sift_f2s_read_bloom(rel, store, cfg, layout));
}

bool
sift_f2s_route_deltas_clear(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *cfg, bool with_time, uint64 version)
{
	SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_DELTAS);
	return deltas_clear(rel, version, attrs_bloom(sift_f2s_route_attrs(rel, store, cfg, with_time)));
}

bool
sift_f2s_delta_only(Relation base, Relation index, const SiftScopeMeta *meta, const SiftPlanSnapshot *plan)
{
	sift_phase_visit(sift_resource_id(col_derived_inputs, scope_delta_only_visits, count));
	const SiftScopeStorage storage = {.base = base,.summaries = index};
	const SiftF2Store *store = sift_f2_store_open(base);
	SiftF2ScopeCfg cfg;
	bool deltas = false;
	Snapshot snap = sift_vacuum_maint_snap(true);

	sift_plan_ensure_inputs(base, &plan, CurrentMemoryContext, 0);
	for (int i = 0; i < plan->npartitions; i++)
	{
		deltas |= plan->tails[i].has_col_delta;
		for (int j = 0; j < plan->partlists[i].nparts; j++)
			if (BlockNumberIsValid(plan->partlists[i].parts[j].dv_blk))
				return false;
	}
	if (!deltas || (meta != NULL && (snap == NULL || !parts_match(plan, meta, snap, true)))) return false;
	if (meta == NULL) return true;
	sift_f2s_storage_cfg(&storage, store, 0, &cfg);
	return sift_f2s_cfg_deltas_clear(base, store, &cfg, NULL, plan->manifest_version);
}

/* The records of the journals of the pairs of scope ord are tagged by integer and string keys: for the keys of a date or a timestamp a read takes every change, and cuts them to its keys itself */
static bool
journal_tags_keys(Relation rel, int ord)
{
	return rel->rd_index == NULL || !sift_scope_stamp_key_of(rel, ord);
}

static void
refresh_for_edits(Relation rel)
{
	if (rel->rd_rel->relam == sift_catalog()->scope_am)
	{
		if (sift_derived_wants_restart(rel))
			sift_derived_request_delayed(rel);
	}
	else
		(void) sift_f2_maint_request(rel, SIFT_MK_SCOPE_REFRESH, 0, NULL);
}

typedef struct ScopeWatermark
{
	RelFileLocator locator;
	uint64		gen;
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS];
} ScopeWatermark;

static ScopeWatermark watermark;

static bool
watermark_ahead_of_meta(Relation rel, int ord, const SiftScopeMeta *m)
{
	const ScopeChunkReader *reader = m->chunk_reader;
	int			nj;

	if (reader == NULL || watermark.gen != reader->part->hdr.part_gen ||
		!RelFileLocatorEquals(watermark.locator, rel->rd_locator))
		return false;
	nj = sift_scope_njournals(sift_scope_specs(rel)->s[ord]);
	for (int j = 0; j < nj; j++)
		if (memcmp(&watermark.stamp[j], m->hdr.stamps[j].raw, sizeof(SiftConnStamp)) != 0)
			return true;
	return false;
}

static void
journal_stamps(Relation rel, int ord, const SiftScopeMeta *m, SiftConnStamp *stamp)
{
	const ScopeChunkReader *reader = m->chunk_reader;

	if (reader != NULL && watermark.gen == reader->part->hdr.part_gen && RelFileLocatorEquals(watermark.locator, rel->rd_locator))
		memcpy(stamp, watermark.stamp, sizeof(watermark.stamp));
	else
		for (int j = 0; j < sift_scope_njournals(sift_scope_specs(rel)->s[ord]); j++)
			memcpy(&stamp[j], m->hdr.stamps[j].raw, sizeof(SiftConnStamp));
}

static SiftConnWhy
pair_changes(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap, uint32 cap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, SiftConnKeys *changed)
{
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS] = {0};

	journal_stamps(rel, ord, m, stamp);
	/* sift_scope_changed vouches every journal inside sift_conn_changed_by before walking it */
	return sift_scope_changed(rel, ord, stamp, snap, cap, nkeys > 0 && journal_tags_keys(rel, ord) ? keys : NULL, nkeys, km, changed);
}

bool
sift_f2s_all_pair_edits(SiftF2ScopeParts *p, int64 **out, uint32 *nout)
{
	SiftConnKeys changed;

	if (pair_changes(p->sc->owner != NULL ? p->sc->owner : p->rel, p->sc->ord, p->meta, p->snap, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS, NULL, 0, NULL, &changed) != SIFT_CONN_OK)
		return false;
	*out = changed.keys;
	*nout = changed.n;
	return sift_f2s_mem_translate(p->sc, out, nout, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS);
}

bool
sift_f2s_pair_edits(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, int64 **out, uint32 *nout)
{
	SiftConnKeys changed;
	SiftConnWhy why;
	uint32		n = 0;

	*out = NULL;
	*nout = 0;
	why = pair_changes(rel, ord, m, snap, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS, keys, nkeys, km, &changed);
	if (why != SIFT_CONN_OK)
	{
		SIFT_XS_WHY(fallback, why == SIFT_CONN_OVERFLOW ? "pair edit limit exceeded" : sift_conn_why_name(why));
		if (why == SIFT_CONN_OVERFLOW)
			refresh_for_edits(rel);
		return false;
	}
	for (uint32 i = 0; i < changed.n; i++)
		if (nkeys == 0 || changed.kept == NULL || !changed.kept[i])
			changed.keys[n++] = changed.keys[i];
	if (n >= SIFT_SCOPE_DUE_PAIR_EDITS)
	{
		if (rel->rd_rel->relam == sift_catalog()->scope_am && sift_f2s_pair_journals_current(rel, ord, m, snap, false, NULL))
			return true;
		refresh_for_edits(rel);
	}
	if (n > 0 && sift_scope_pairs_multiset(rel, sift_scope_specs(rel)->s[ord]))
		return false;
	*out = n > 0 ? changed.keys : NULL;
	*nout = n;
	return true;
}

bool
sift_f2s_pairs_unchanged(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap)
{
	int64	   *none;
	uint32		n;

	return sift_f2s_pair_edits(rel, ord, m, snap, NULL, 0, NULL, &none, &n) && n == 0;
}

bool
sift_f2s_pairs_unchanged_stamps(Relation rel, int ord, const SiftScopeStampImage *stamps,
								uint64 summary_gen, Snapshot snap)
{
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS] = {0};
	SiftConnKeys changed = {0};
	const int	nj = sift_scope_njournals(sift_scope_specs(rel)->s[ord]);

	if (watermark.gen == summary_gen && RelFileLocatorEquals(watermark.locator, rel->rd_locator))
		memcpy(stamp, watermark.stamp, sizeof(watermark.stamp));
	else
		for (int j = 0; j < nj && j < SIFT_SCOPE_JOURNALS; j++)
			memcpy(&stamp[j], stamps[j].raw, sizeof(SiftConnStamp));
	return sift_scope_changed(rel, ord, stamp, snap, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS,
							  NULL, 0, NULL, &changed) == SIFT_CONN_OK && changed.n == 0;
}

static SiftScopePairMap *
changed_pairs_fallback(const char **fallback_out, const char *reason, uint32 nchanged)
{
	if (fallback_out != NULL)
		*fallback_out = reason;
#ifdef SIFT_TESTING
	elog(DEBUG1, "scope pair edit fallback: reason=%s changed=%u", reason, nchanged);
#else
	(void) nchanged;
#endif
	return NULL;
}

SiftScopePairMap *
sift_f2s_changed_pairs_open(Relation owner, Relation heap, int ord, const SiftScopeMeta *old, Snapshot snap,
							SiftConnKeys *changed, bool allow_write, const char **fallback_out)
{
	const SiftScopeSpec *spec = sift_scope_specs(owner)->s[ord];
	SiftF2ScopeCfg cfg = {.owner = owner,.spec = spec};
	SiftF2ScopeParts p = {.sc = &cfg,.snap = snap,.heap = heap};
	SiftScopePairMap *edits;
	int64	   *codes = NULL;
	uint32		ncodes = 0;

	if (fallback_out != NULL)
		*fallback_out = NULL;
	if (changed->n == 0)
		return NULL;
	if (old->pair_ckpt_v2.len == 0 && old->member_keys.len == 0)
		return changed_pairs_fallback(fallback_out, "missing_pair_checkpoint", changed->n);
	if ((old->hdr.flags & SIFT_SMETA_MULTISET) && !sift_scope_member_keys_exact(old))
		return changed_pairs_fallback(fallback_out, "multiset_inexact_ckpt", changed->n);
	p.km = sift_f2s_key_map(p.heap, owner, spec, allow_write);
	if (old->hdr.flags & SIFT_SMETA_CODED_MEM)
	{
		int64	   *words = memcpy(palloc((Size) changed->n * sizeof(int64)), changed->keys, (Size) changed->n * sizeof(int64));
		uint32		nwords = sift_f2s_sorted_members(words, changed->n);
		uint32		member_cap = Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 64), MaxAllocSize / 64);
		bool		all_stored = false;

		cfg.mem = sift_f2s_mem_open(p.heap, owner, NULL, &cfg, false);
		if (cfg.mem == NULL || sift_f2s_mem_map(cfg.mem) == NULL)
		{
			pfree(words);
			return changed_pairs_fallback(fallback_out, "coded_member_no_store", changed->n);
		}
		if (!sift_f2s_mem_translate_stored(&cfg, words, nwords, &codes, &ncodes, member_cap, &all_stored))
		{
			pfree(words);
			return changed_pairs_fallback(fallback_out, "coded_member_limit", changed->n);
		}
		pfree(words);
		if (!all_stored)
		{
			if (codes != NULL)
				pfree(codes);
			return changed_pairs_fallback(fallback_out, "coded_member_unmapped", changed->n);
		}
		p.pair_changed = codes;
		p.npair_changed = ncodes;
	}
	else
	{
		changed->n = sift_f2s_sorted_members(changed->keys, changed->n);
		p.pair_changed = changed->keys;
		p.npair_changed = changed->n;
	}
	edits = sift_f2s_probe_edited(&p);
	if (edits == NULL)
	{
		if (codes != NULL)
			pfree(codes);
		return changed_pairs_fallback(fallback_out, "no_probe_index", changed->n);
	}
	if (codes != NULL)
	{
		pfree(changed->keys);
		changed->keys = codes;
		changed->n = ncodes;
	}
	{
		SiftScopeDirty *dirty;

		if (sift_scope_dirty_fast(old, edits, changed->keys, changed->n, &dirty) == 0)
			changed->n = 0;
	}
	return edits;
}

SiftScopePairMap *
sift_f2s_changed_pairs(Relation owner, int ord, const SiftScopeMeta *old, Snapshot snap,
					   SiftConnKeys *changed, bool allow_write, const char **fallback_out)
{
	Relation	heap;
	SiftScopePairMap *edits;

	if (changed->n == 0)
	{
		if (fallback_out != NULL) *fallback_out = NULL;
		return NULL;
	}
	heap = table_open(sift_scope_fact_oid(owner), AccessShareLock);
	edits = sift_f2s_changed_pairs_open(owner, heap, ord, old, snap, changed, allow_write, fallback_out);
	table_close(heap, NoLock);
	return edits;
}

/*
 * The pair changes of one summary under one snapshot, as the check that a refresh is due found them. The refresh of the same transaction takes
 * them instead of reading the journals, probing the edits or diffing the checkpoint again: only the same summary generation, journal stamps and
 * snapshot contents vouch for them. Each part lives in a context of its own that the taker adopts; what nobody takes ends with the transaction.
 */
typedef struct PairDelta
{
	MemoryContext cx;
	RelFileLocator locator;
	int			ord;
	uint64		gen;
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS];
	TransactionId xmin, xmax;
	CommandId	curcid;
	uint32		xcnt;
	int32		subxcnt;
	bool		suboverflowed;
	TransactionId *xip, *subxip;
	bool		written;		/* the probe could code new keys */
	MemoryContext journal_cx;	/* the journal part: NULL once taken or when not read */
	SiftConnWhy why;
	uint32		cap, nraw;
	SiftConnKeys changed;
	SiftScopePairMap *edits;
	const char *fallback;
	SiftF2sCkptDiff ckpt;		/* the checkpoint part: its cx NULL once taken or when not diffed */
} PairDelta;

static PairDelta *parked;

static void
delta_forget(void *arg)
{
	if (parked == arg)
		parked = NULL;
}

static uint64
meta_gen(const SiftScopeMeta *m)
{
	const ScopeChunkReader *reader = m->chunk_reader;

	return reader != NULL ? reader->part->hdr.part_gen : 0;
}

/* A snapshot with no transaction in progress may have no xid arrays */
static TransactionId *
xids_copy(MemoryContext cx, const TransactionId *xids, int32 n)
{
	TransactionId *copy = MemoryContextAlloc(cx, Max(n, 1) * sizeof(TransactionId));

	if (n > 0)
		memcpy(copy, xids, n * sizeof(TransactionId));
	return copy;
}

static bool
xids_equal(const TransactionId *a, const TransactionId *b, int32 n)
{
	return n <= 0 || memcmp(a, b, n * sizeof(TransactionId)) == 0;
}

static bool
snapshot_same(const PairDelta *d, Snapshot snap)
{
	return d->xmin == snap->xmin && d->xmax == snap->xmax && d->curcid == snap->curcid && d->xcnt == snap->xcnt && d->subxcnt == snap->subxcnt &&
		d->suboverflowed == snap->suboverflowed && xids_equal(d->xip, snap->xip, (int32) snap->xcnt) && xids_equal(d->subxip, snap->subxip, snap->subxcnt);
}

/* The parked delta of the summary under snap, NULL when none is */
static PairDelta *
delta_of(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap)
{
	return parked != NULL && meta_gen(m) != 0 && parked->gen == meta_gen(m) && parked->ord == ord &&
		RelFileLocatorEquals(parked->locator, rel->rd_locator) && snapshot_same(parked, snap) ? parked : NULL;
}

static void
delta_drop(PairDelta *d)
{
	if (d->ckpt.cx != NULL)
		sift_f2s_checkpoint_diff_free(&d->ckpt);
	MemoryContextDelete(d->cx);
}

/* The delta of the summary under snap to fill, parked in place of any other; NULL when the summary has no generation to vouch for it */
static PairDelta *
delta_park(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap, bool written)
{
	PairDelta  *d = delta_of(rel, ord, m, snap);
	MemoryContext cx;
	MemoryContextCallback *cb;

	if (d != NULL && d->written == written)
		return d;
	if (parked != NULL)
		delta_drop(parked);
	if (meta_gen(m) == 0)
		return NULL;
	cx = sift_mem_allocset_create(TopTransactionContext, "sift scope pair delta");
	d = MemoryContextAllocZero(cx, sizeof(PairDelta));
	*d = (PairDelta) {.cx = cx,.locator = rel->rd_locator,.ord = ord,.gen = meta_gen(m),.xmin = snap->xmin,.xmax = snap->xmax,
		.curcid = snap->curcid,.xcnt = snap->xcnt,.subxcnt = snap->subxcnt,.suboverflowed = snap->suboverflowed,.written = written};
	d->xip = xids_copy(cx, snap->xip, (int32) snap->xcnt);
	d->subxip = xids_copy(cx, snap->subxip, snap->subxcnt);
	journal_stamps(rel, ord, m, d->stamp);
	cb = MemoryContextAlloc(cx, sizeof(MemoryContextCallback));
	*cb = (MemoryContextCallback) {.func = delta_forget,.arg = d};
	MemoryContextRegisterResetCallback(cx, cb);
	parked = d;
	return d;
}

static bool
refresh_edits_read(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap, uint32 cap,
				   SiftConnKeys *changed, SiftScopePairMap **edits, bool allow_write, const char **fallback_out, SiftConnWhy *why, uint32 *nraw)
{
	const ScopeChunkReader *reader = m->chunk_reader;

	*why = pair_changes(rel, ord, m, snap, cap, NULL, 0, NULL, changed);
	*nraw = changed->n;
	if (*why != SIFT_CONN_OK)
		return false;
	*edits = rel->rd_rel->relam == sift_catalog()->scope_am ? sift_f2s_changed_pairs(rel, ord, m, snap, changed, allow_write, fallback_out) : NULL;
	if (*edits != NULL && changed->n == 0 && reader != NULL && !TransactionIdIsValid(GetTopTransactionIdIfAny()))
	{
		ScopeWatermark next = {.locator = rel->rd_locator,.gen = reader->part->hdr.part_gen};

		if (sift_scope_take(rel, ord, snap, next.stamp) == SIFT_CONN_OK)
			watermark = next;
	}
	return true;
}

/* The journal part of the parked delta when it answers a read with cap and allow_write: an overflow is one under every smaller cap */
static PairDelta *
delta_journal(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap, uint32 cap, bool allow_write)
{
	PairDelta  *d = delta_of(rel, ord, m, snap);
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS] = {0};

	if (d == NULL || d->journal_cx == NULL || (allow_write && !d->written))
		return NULL;
	journal_stamps(rel, ord, m, stamp);
	if (memcmp(stamp, d->stamp, sizeof(stamp)) != 0)
		return NULL;
	return (d->why == SIFT_CONN_OK ? d->nraw <= cap : d->why != SIFT_CONN_OVERFLOW || cap <= d->cap) ? d : NULL;
}

bool
sift_f2s_refresh_edits(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap, uint32 cap,
					   SiftConnKeys *changed, SiftScopePairMap **edits, bool allow_write, const char **fallback_out, bool *journal_lagged)
{
	PairDelta  *d = delta_journal(rel, ord, m, snap, cap, allow_write);
	const bool	wm_ahead = watermark_ahead_of_meta(rel, ord, m);
	SiftConnWhy why;
	uint32		nraw;

	if (fallback_out != NULL)
		*fallback_out = NULL;
	if (d == NULL)
	{
		bool		ok = refresh_edits_read(rel, ord, m, snap, cap, changed, edits, allow_write, fallback_out, &why, &nraw);

		if (journal_lagged != NULL)
			*journal_lagged = wm_ahead || nraw > 0;
		return ok;
	}
	MemoryContextSetParent(d->journal_cx, CurrentMemoryContext);
	d->journal_cx = NULL;
	*changed = d->changed;
	*edits = d->edits;
	if (fallback_out != NULL)
		*fallback_out = d->fallback;
	if (journal_lagged != NULL)
		*journal_lagged = wm_ahead || d->nraw > 0;
	return d->why == SIFT_CONN_OK;
}

bool
sift_f2s_pair_journals_current(Relation rel, int ord, const SiftScopeMeta *m, Snapshot snap, bool for_refresh, bool *journal_lagged)
{
	const uint32 cap = for_refresh ? sift_f2s_refresh_member_cap(NULL) : SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS;
	const bool	wm_ahead = watermark_ahead_of_meta(rel, ord, m);
	PairDelta  *d = for_refresh ? delta_park(rel, ord, m, snap, true) : NULL;
	MemoryContext old_cx = CurrentMemoryContext;
	SiftConnKeys changed = {0};
	SiftScopePairMap *edits = NULL;
	const char *fallback = NULL;
	SiftConnWhy why;
	uint32		nraw;
	bool		current;

	if (d != NULL && d->journal_cx != NULL)
		MemoryContextDelete(d->journal_cx);
	if (d != NULL)
		old_cx = MemoryContextSwitchTo(d->journal_cx = sift_mem_allocset_create(d->cx, "sift scope pair delta journal"));
	current = refresh_edits_read(rel, ord, m, snap, cap, &changed, &edits, for_refresh, &fallback, &why, &nraw) && changed.n == 0;
	MemoryContextSwitchTo(old_cx);
	if (journal_lagged != NULL)
		*journal_lagged = wm_ahead || nraw > 0;
	if (d != NULL)
	{
		d->why = why;
		d->cap = cap;
		d->nraw = nraw;
		d->changed = changed;
		d->edits = edits;
		d->fallback = fallback;
		return current;
	}
	if (edits != NULL)
		sift_spm_free(edits);
	sift_conn_keys_free(&changed);
	return current;
}

/* A diff of coded members holds codes of the check's member store, which the refresh opens afresh */
static bool
ckpt_parkable(const SiftScopeMeta *old)
{
	return (old->hdr.flags & SIFT_SMETA_CODED_MEM) == 0;
}

bool
sift_f2s_checkpoint_changed(Relation owner, Relation heap, const SiftF2ScopeCfg *cfg, const SiftScopeMeta *old, Snapshot snap, bool park)
{
	PairDelta  *d = park && ckpt_parkable(old) ? delta_park(owner, cfg->ord, old, snap, true) : NULL;
	SiftF2sCkptDiff diff;
	const bool	exact = sift_f2s_checkpoint_diff(heap, owner, cfg, snap, old, d != NULL, sift_f2s_refresh_member_cap(NULL), &diff);
	const bool	changed = !exact || diff.n > 0;

	if (d != NULL && d->ckpt.cx != NULL)
		sift_f2s_checkpoint_diff_free(&d->ckpt);
	if (d != NULL && exact)
	{
		MemoryContextSetParent(diff.cx, d->cx);
		d->ckpt = diff;
	}
	else
	{
		if (exact)
			sift_f2s_checkpoint_diff_free(&diff);
		if (d != NULL)
			d->ckpt.cx = NULL;
	}
	return changed;
}

bool
sift_f2s_checkpoint_changes(Relation owner, Relation heap, const SiftF2ScopeCfg *cfg, const SiftScopeMeta *old, Snapshot snap, SiftF2sCkptDiff *out)
{
	PairDelta  *d = ckpt_parkable(old) ? delta_of(owner, cfg->ord, old, snap) : NULL;

	if (d == NULL || d->ckpt.cx == NULL)
		return sift_f2s_checkpoint_diff(heap, owner, cfg, snap, old, true, sift_f2s_refresh_member_cap(NULL), out);
	MemoryContextSetParent(d->ckpt.cx, CurrentMemoryContext);
	*out = d->ckpt;
	d->ckpt.cx = NULL;
	return true;
}

typedef struct ScopeRangeResume
{
	RelFileLocator locator;
	int			ord;
	uint64		gen;
	int64		after_member;
	SiftConnStamp stamps[SIFT_SCOPE_JOURNALS];
} ScopeRangeResume;

static ScopeRangeResume range_resume;

void
sift_f2s_range_resume_record(Relation owner, int ord, uint64 gen, int64 after_member, Snapshot snap)
{
	ScopeRangeResume next = {.locator = owner->rd_locator, .ord = ord, .gen = gen, .after_member = after_member};

	if (gen != 0 && after_member < PG_INT64_MAX && sift_scope_take(owner, ord, snap, next.stamps) == SIFT_CONN_OK)
		range_resume = next;
	else
		range_resume.gen = 0;
}

void
sift_f2s_range_resume_clear(Relation owner, int ord)
{
	if (range_resume.gen != 0 && range_resume.ord == ord && RelFileLocatorEquals(range_resume.locator, owner->rd_locator))
		range_resume.gen = 0;
}

bool
sift_f2s_range_resume_start(Relation owner, int ord, const SiftScopeMeta *old, Snapshot snap, int64 *start_member_out)
{
	SiftConnKeys probe = {0};
	bool		unchanged;

	if (range_resume.gen == 0 || range_resume.ord != ord || range_resume.gen != meta_gen(old) ||
		!RelFileLocatorEquals(range_resume.locator, owner->rd_locator) || range_resume.after_member >= PG_INT64_MAX)
		return false;
	unchanged = sift_scope_changed(owner, ord, range_resume.stamps, snap, 1, NULL, 0, NULL, &probe) == SIFT_CONN_OK && probe.n == 0;
	sift_conn_keys_free(&probe);
	if (!unchanged)
	{
		range_resume.gen = 0;
		return false;
	}
	*start_member_out = range_resume.after_member + 1;
	return true;
}

/* The schema of an index is never altered */
bool
sift_f2s_schema_matches(const SiftF2Store *store, const SiftScopeMeta *m)
{
	return !sift_f2s_is_table(store) || m->hdr.schema_hash == store->schema->hash;
}

static bool
scope_matches(Relation rel, const SiftF2Store *store, int ord, Snapshot snap, bool settled)
{
	const SiftPlanSnapshot *plan = sift_plan_cache_get(rel, CurrentMemoryContext);
	const SiftManifestScopeRef *ref = sift_f2_scope_ref(plan, ord);
	SiftF2ScopeCfg cfg;
	SiftScopeMeta m;
	bool		ok;

	if (ref == NULL)
		return false;
	sift_f2s_cfg(rel, store, ord, &cfg);
	sift_f2_scope_open_ref(rel, ref, &m, SIFT_SMETA_OPEN_LAZY_TOPK);
	ok = sift_f2s_schema_matches(store, &m) && sift_f2s_base_bins_match(&cfg, &m) && sift_f2s_lists_buckets_match(store, &cfg, &m) &&
		sift_f2s_map_cuts_match(&cfg, &m.map_meas) && parts_match(plan, &m, snap, settled) &&
		sift_f2s_pairs_unchanged(rel, ord, &m, snap) && (!settled || sift_f2s_deltas_clear(rel, store, ord, plan->manifest_version));
	sift_scope_meta_close(&m);
	return ok;
}

Snapshot
sift_f2s_fresh_snapshot(void)
{
	Snapshot	snap = sift_vacuum_maint_snap(true);

	return snap != NULL ? RegisterSnapshot(snap) : NULL;
}

/* Is the summary of scope ord what the entity parts and the pairs are now: every part it names is in the manifest, no part of a later generation is there, the journals have not moved */
bool
sift_f2_scope_current(Relation rel, int ord)
{
	Snapshot	snap = sift_f2s_fresh_snapshot();
	SiftF2Store *store;
	volatile bool ok = false;

	if (snap == NULL)
		return false;
	store = sift_f2_store_open(rel);
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		ok = sift_f2s_supported(rel, store, ord) && scope_matches(rel, store, ord, snap, false);
	}
	PG_FINALLY();
	{
		UnregisterSnapshot(snap);
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	return ok;
}

static bool
scope_lock_nowait(Oid oid, List **locks)
{
	if (!ConditionalLockRelationOid(oid, AccessShareLock))
		return false;
	*locks = lcons_oid(oid, *locks);
	return true;
}

static bool
lock_input_table(Oid oid, List **indexes, List **locks)
{
	Relation	rel;
	List	   *children;

	if (!scope_lock_nowait(oid, locks))
		return false;
	rel = try_relation_open(oid, NoLock);
	if (rel == NULL)
		return false;
	children = RelationGetIndexList(rel);
	foreach_oid(ix, children)
		if (!sift_am_oid_is_derived(get_rel_relam(ix)))
			*indexes = lappend_oid(*indexes, ix);
	list_free(children);
	relation_close(rel, NoLock);
	return true;
}

static bool
lock_inputs(List *tables, List *indexes, List **locks)
{
	bool		locked = false;

	list_sort(tables, list_oid_cmp);
	foreach_oid(oid, tables)
		if (!lock_input_table(oid, &indexes, locks))
			goto done;
	list_sort(indexes, list_oid_cmp);
	foreach_oid(oid, indexes)
		if (!scope_lock_nowait(oid, locks))
			goto done;
	locked = true;
done:
	list_free(tables);
	list_free(indexes);
	return locked;
}

static List *
input_table(List *tables, Oid fact, const char *schema, const char *name)
{
	Oid oid = sift_conn_relation_oid(fact, schema, name, NoLock, true);

	return OidIsValid(oid) ? list_append_unique_oid(tables, oid) : tables;
}

bool
sift_f2s_scope_tables_lock_nowait(Relation rel, int ord, List **locks)
{
	const SiftScopeSpecs *specs = sift_scope_specs(rel);

	if (specs == NULL || ord >= specs->n)
		return true;
	const SiftScopeSpec *s = specs->s[ord];
	const SiftScopeRel *rels[] = {&s->rel, s->joined, s->via};
	Oid			fact = sift_scope_fact_oid(rel);
	List	   *tables = list_make1_oid(fact);

	for (int i = 0; i < lengthof(rels); i++)
		if (rels[i])
			tables = input_table(tables, fact, rels[i]->schema, rels[i]->name);
	return lock_inputs(tables, NIL, locks);
}

bool
sift_derived_lock_inputs(Relation heap, Relation index, List **locks)
{
	Oid			fact = RelationGetRelid(heap);
	List	   *tables = NIL;
	List	   *indexes = NIL;
	Oid			base;

	if (index->rd_rel->relam == sift_catalog()->scope_am)
		return sift_f2s_scope_tables_lock_nowait(index, 0, locks);
	base = sift_derived_base_oid(heap, RelationGetRelid(index));
	if (OidIsValid(base) && base != fact)
		indexes = list_make1_oid(base);
	if (index->rd_rel->relam == sift_catalog()->preagg_am && sift_list_lookup_option(index))
	{
		const SiftListLookupDecl *d = sift_list_lookup_parse(sift_list_lookup_option(index), "");

		tables = input_table(tables, fact, d->schema[0], d->relation[0]);
		tables = input_table(tables, fact, d->schema[1], d->relation[1]);
	}
	return lock_inputs(tables, indexes, locks);
}

void
sift_f2s_scope_tables_unlock(List *locks)
{
	foreach_oid(oid, locks)
		UnlockRelationOid(oid, AccessShareLock);
	list_free(locks);
}

bool
sift_f2_scope_current_nowait(Relation rel, int ord, bool *current)
{
	List *locks = NIL;
	bool locked = sift_f2s_scope_tables_lock_nowait(rel, ord, &locks);

	if (locked)
		*current = sift_f2_scope_current(rel, ord);
	sift_f2s_scope_tables_unlock(locks);
	return locked;
}

SiftScopeReadiness
sift_f2s_readiness(Relation rel, Snapshot snap)
{
	return sift_f2s_readiness_memo(rel, snap);
}
