/*
 * col/f2/col_delta/srv.c - the column delta chain of a sift_col index on the server (col/f2/col_delta/idx.h): the chain read for a snapshot, the hooks of the scan, and what the
 * AFTER UPDATE row trigger of track_changes stages instead of a tombstone and a new entry.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "core/page_io.h"

#include "access/htup_details.h"
#include "access/transam.h"
#include "access/xact.h"
#include "access/subtrans.h"
#include "access/twophase.h"
#include "access/xlog.h"
#include "catalog/pg_type.h"
#include "miscadmin.h"
#include "storage/procarray.h"
#include "utils/array.h"
#include "utils/hsearch.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/f2/del/slab.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/meta.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/stage_int.h"
#include "col/f2/part/vis.h"
#include "col/f2/scan/int.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/walk.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/part_lock.h"
#include "core/xid_cache.h"
#include "table/f2/col_delta/cddir_xlog.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/tbl.h"

/* ---- what the chain asks of transactions ---- */

static bool
snapshot_sees(void *ctx, TransactionId xmin, CommandId cid)
{
	return sift_vis_inserted_cached(ctx, xmin, cid);
}

static bool
committed_or_current(void *ctx, TransactionId xmin, CommandId cid)
{
	return TransactionIdIsCurrentTransactionId(xmin) || TransactionIdDidCommit(xmin);
}

/*
 * The other open transactions that wrote records of a chain, each with the verdict the remaps were built on: the remaps hold while every verdict does. A subtransaction of another
 * transaction is noted as its top transaction, whose commit is the only change its verdict can see; this transaction's own subtransactions are dropped with the remaps when one
 * aborts (sift_cdi_cache_sub_aborted).
 */
typedef struct RemapWriters
{
	int			n;
	int			cap;
	TransactionId *xid;
	bool	   *visible;
	bool		untracked;		/* more writers came and went during the build than transactions can be open at once: the remaps are not kept */
	TransactionId last;
	bool		last_visible;
} RemapWriters;

static void
writer_note(RemapWriters *w, TransactionId top, bool visible)
{
	const int	open_max = MaxBackends + max_prepared_xacts;

	for (int i = 0; i < w->n; i++)
		if (w->xid[i] == top)
			return;
	if (w->n == open_max)
	{
		w->untracked = true;
		return;
	}
	if (w->n == w->cap)
	{
		int			cap = Min(Max(4, w->cap * 2), open_max);

		w->xid = w->xid != NULL ? repalloc(w->xid, cap * sizeof(TransactionId)) : palloc(cap * sizeof(TransactionId));
		w->visible = w->visible != NULL ? repalloc(w->visible, cap * sizeof(bool)) : palloc(cap * sizeof(bool));
		w->cap = cap;
	}
	w->xid[w->n] = top;
	w->visible[w->n++] = visible;
}

/* The verdict of committed_or_current, noting an open writer: the verdict of its top transaction is read before the record's, so a commit in between makes the remaps stale */
static bool
committed_or_current_noted(void *ctx, TransactionId xmin, CommandId cid)
{
	RemapWriters *w = ctx;
	TransactionId top;
	bool		top_visible;

	if (TransactionIdIsValid(w->last) && w->last == xmin)
		return w->last_visible;
	w->last = xmin;
	if (TransactionIdIsCurrentTransactionId(xmin) || !TransactionIdIsInProgress(xmin))
	{
		w->last_visible = committed_or_current(NULL, xmin, cid);
		return w->last_visible;
	}
	top = SubTransGetTopmostTransaction(xmin);
	top_visible = committed_or_current(NULL, top, cid);
	w->last_visible = committed_or_current(NULL, xmin, cid);
	writer_note(w, top, top_visible);
	return w->last_visible;
}

static bool
writers_hold(const RemapWriters *w)
{
	if (w->untracked)
		return false;
	for (int i = 0; i < w->n; i++)
		if (committed_or_current(NULL, w->xid[i], InvalidCommandId) != w->visible[i])
			return false;
	return true;
}

static bool
chain_of(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, const SiftColDeltaPrune *prune, uint64 snap_manifest_ver, SiftColDeltaChain *chain)
{
	SiftColDeltaDiskReader d = {.rel = rel,.part_id = (uint32) e->part_id,.snap_manifest_ver = snap_manifest_ver};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&d);
	const char *why = NULL;
	bool		recycled = false;

	memset(chain, 0, sizeof(*chain));
	if (tv == NULL)
		return (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 && sift_col_delta_load_chain(rel, e, snap_manifest_ver, chain);
	if (!sift_col_delta_load_chain_view(rel, e, tv, &reader, prune, snap_manifest_ver, chain, &why, &recycled))
		return false;
	if (why != NULL)
	{
		if (recycled)
			ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
							errmsg("sift index \"%s\": a column delta page was recycled during the scan, retry", RelationGetRelationName(rel)),
							errhint("Set hot_standby_feedback = on, or keep sift.standby_conflicts on at the primary.")));
		SIFT_CORRUPT(rel, "%s (partition %llu).", why, (unsigned long long) e->part_id);
	}
	return true;
}

static SiftCdRemapMap *
remap_load(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 snap_manifest_ver, RemapWriters *writers)
{
	SiftColDeltaChain chain;
	SiftColDeltaOps ops;
	SiftCdRemapMap *rm;

	if (!chain_of(rel, entry, tv, NULL, snap_manifest_ver, &chain))
		return NULL;
	sift_col_delta_ops_make(&ops, writers, writers != NULL ? committed_or_current_noted : committed_or_current);
	rm = sift_cd_remap_build(&chain, &ops);
	sift_col_delta_chain_free(&chain);
	return rm;
}

SiftCdRemapMap *
sift_cdi_remap_load(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 snap_manifest_ver)
{
	return remap_load(rel, entry, tv, snap_manifest_ver, NULL);
}

/* ---- the scan ---- */

struct SiftCdiScan
{
	SiftXidCache xc;
	bool	   *pruned_leaf;
	SiftCdiMapSlot own;			/* the map of a scan that reads one part after another */
	const SiftColDeltaPartMap *map;	/* the map of the part being read: own's, or the one a cursor of an ordered scan keeps of its part */
};

static SiftCdiScan *
scan_state(F2Scan *s, const SiftColSchema *schema, Snapshot snap)
{
	MemoryContext old;

	if (s->cd != NULL)
		return s->cd;
	old = MemoryContextSwitchTo(s->cx);
	s->cd = palloc0(sizeof(SiftCdiScan));
	s->cd->pruned_leaf = palloc0(schema->ncols * sizeof(bool));
	for (int k = 0; k < s->npreds; k++)
		s->cd->pruned_leaf[s->preds[k].col] = true;
	if (s->bound != NULL)
		s->cd->pruned_leaf[s->sink_leaves[s->bound_sink_leaf]] = true;
	sift_f2_zones_leaves(s, s->cd->pruned_leaf);
	sift_xid_cache_init(&s->cd->xc, snap);
	s->cd->own.cx = s->cx;
	MemoryContextSwitchTo(old);
	return s->cd;
}

/* The pages of the chain that can hold a patch of the part (those the directory of the chain names for it, or for no one part): the other parts' are not read */
static bool
part_chain_of(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 snap_manifest_ver, uint64 part_gen, SiftColDeltaChain *chain)
{
	SiftColDeltaPrune prune = {.part_gen = part_gen};
	SiftPartTailView local_tv;
	SiftStructRead read;
	bool volatile loaded = false;

	if (tv != NULL)
		return chain_of(rel, e, tv, &prune, snap_manifest_ver, chain);
	if ((e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0)
		return false;
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		if (!sift_part_tail_read_chain(rel, e, snap_manifest_ver, part_gen, &local_tv))
			ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
							errmsg("sift index \"%s\": column delta anchor of partition %llu moved during read, retry",
								   RelationGetRelationName(rel), (unsigned long long) e->part_id)));
		loaded = chain_of(rel, e, &local_tv, &prune, snap_manifest_ver, chain);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return loaded;
}

SiftColDeltaPartMap *
sift_cdi_part_map(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 snap_manifest_ver, const SiftPart *part,
				  SiftXidCache *xc, const SiftColDeltaMapObserver *observer)
{
	SiftColDeltaChain chain;
	SiftColDeltaOps ops;
	const char *why;
	SiftColDeltaPartMap *map = NULL;

	if (part_chain_of(rel, e, tv, snap_manifest_ver, part->hdr.part_gen, &chain))
	{
		sift_col_delta_ops_make(&ops, xc, snapshot_sees);
		map = sift_col_delta_build_part_map(&chain, part->hdr.part_gen, part->hdr.ngranules, &ops, &why, observer);
		if (why != NULL)
			SIFT_CORRUPT(rel, "%s (partition %llu).", why, (unsigned long long) e->part_id);
	}
	return map;
}

static void
slot_drop(SiftCdiMapSlot *slot)
{
	sift_col_delta_part_map_free(slot->map);
	slot->map = NULL;
	slot->built = false;
}

/* Ordered key changes leave the delta path. A unique match in the only
 * surviving granule therefore identifies the same ordinal at every snapshot. */
static int
point_row(Relation rel, const SiftF2PartPin *pin, uint32 g, int leaf, int64 value)
{
	sift_phase_visit(sift_resource_id(table_delta_lookup, point_row_visits, count));
	MemoryContext tmp = sift_mem_allocset_create(CurrentMemoryContext, "sift delta key");
	MemoryContext old = MemoryContextSwitchTo(tmp);
	SiftLazyGranule lg;
	SiftGranuleView v;
	int			chunk = leaf + 1;
	int			n = pin->gdir[g].nrows;
	int64	   *values = palloc(n * sizeof(int64));
	bool	   *nulls = palloc(n * sizeof(bool));
	int			row = -1;

	sift_lazy_granule_open_desc(rel, pin->part, g, &pin->gdir[g], &lg);
	sift_lazy_granule_load(rel, &lg, &chunk, 1);
	v = sift_granule_open_part(rel, pin->part, lg.rec, lg.gd.data_len, &lg.gd);
	sift_granule_ints(&v, leaf, values, nulls);
	for (int i = 0; i < n; i++)
		if (!nulls[i] && values[i] == value)
		{
			if (row >= 0)
			{
				row = -1;
				break;
			}
			row = i;
		}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(tmp);
	return row;
}

const SiftColPred *
sift_cdi_point_pred(Relation rel, const F2Scan *s)
{
	sift_phase_visit(sift_resource_id(table_delta_lookup, cdi_point_pred_visits, count));
	const SiftF2Rel *f = sift_f2_rel(rel);
	int			leaf = f->nkey ? f->key_cols[0] : -1;
	const SiftColSchema *schema = sift_col_rel(rel)->schema;

	if (leaf < 0 || s->union_keys || !sift_f2_integer_leaf(&schema->cols[leaf]))
		return NULL;
	for (int i = 0; i < s->npreds; i++)
	{
		const SiftColPred *p = &s->preds[i];

		if (p->col == leaf && p->op == SIFT_COLOP_EQ && p->nvals == 1 && !p->vals[0].isnull &&
			!p->vals[0].overflow && !sift_f2_undecided(&schema->cols[leaf], p))
			return p;
	}
	return NULL;
}

static bool
point_map(F2Scan *s, Relation rel, const SiftColSchema *schema, const SiftPartitionEntry *e,
		  const SiftPartTailView *tv, uint64 ver, SiftF2PartPin *pin, Snapshot snap, uint32 g)
{
	const SiftColPred *p = sift_cdi_point_pred(rel, s);
	SiftColDeltaTarget target = {.part_gen = pin->part_gen,.granule_id = g};
	SiftColDeltaCollector *collector;
	SiftColDeltaOps ops;
	SiftCdiScan *cd;
	MemoryContext old;
	int			row;

	if (!p)
		return false;
	row = point_row(rel, pin, g, p->col, p->vals[0].v.i);
	if (row < 0)
		return false;
	target.row_ordinal = row;
	cd = scan_state(s, schema, snap);
	slot_drop(&cd->own);
	old = MemoryContextSwitchTo(cd->own.cx);
	collector = sift_col_delta_collector_new();
	sift_col_delta_ops_make(&ops, &cd->xc, snapshot_sees);
	sift_col_delta_point(rel, e->part_id, tv, ver, &target, &ops, collector);
	cd->own.map = sift_col_delta_part_map_take(collector, pin->part_gen, pin->part->hdr.ngranules);
	sift_col_delta_collector_free(collector);
	cd->map = cd->own.map;
	MemoryContextSwitchTo(old);
	return true;
}

/* The overlay of the part for the snapshot, kept in the slot for the granules of the part the scan reads next; NULL when the snapshot sees no patch of it */
static const SiftColDeltaPartMap *
part_map(SiftCdiScan *cd, SiftCdiMapSlot *slot, Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 snap_manifest_ver, const SiftPart *part)
{
	MemoryContext old;

	if (slot->built && slot->part_id == e->part_id && slot->part_gen == part->hdr.part_gen)
		return slot->map;
	slot_drop(slot);
	slot->part_id = e->part_id;
	slot->part_gen = part->hdr.part_gen;
	old = MemoryContextSwitchTo(slot->cx);
	slot->map = sift_cdi_part_map(rel, e, tv, snap_manifest_ver, part, &cd->xc, NULL);
	slot->built = true;
	MemoryContextSwitchTo(old);
	return slot->map;
}

const SiftColDeltaPartMap *
sift_cdi_scan_begin_part(F2Scan *s, SiftCdiMapSlot *slot, Relation rel, const SiftColSchema *schema, const SiftPartitionEntry *e,
						 const SiftPartTailView *tv, uint64 snap_manifest_ver, const SiftPart *part, Snapshot snap)
{
	SiftCdiScan *cd;

	if (tv != NULL ? !tv->has_col_delta : (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0)
	{
		if (s->cd != NULL)
		{
			slot_drop(&s->cd->own);
			s->cd->map = NULL;
		}
		return NULL;
	}
	cd = scan_state(s, schema, snap);
	return cd->map = part_map(cd, slot != NULL ? slot : &cd->own, rel, e, tv, snap_manifest_ver, part);
}

static const SiftVariantExcSummary *
map_exceptions(F2Scan *s, const SiftColSchema *schema, const SiftVariantExcSummary *exc, int *nexc)
{
	const SiftColDeltaPartMap *map = s->cd ? s->cd->map : NULL;
	const SiftVariantExcSummary *out;
	MemoryContext old;

	if (map == NULL)
		return exc;
	old = MemoryContextSwitchTo(s->cx);
	out = sift_cdi_exceptions(map, exc, *nexc, s->cd->pruned_leaf, schema->ncols, nexc);
	MemoryContextSwitchTo(old);
	return out;
}

const SiftVariantExcSummary *
sift_cdi_slot_exceptions(F2Scan *s, SiftCdiMapSlot *slot, Relation rel, const SiftColSchema *schema, const SiftPartitionEntry *e,
						 const SiftPartTailView *tv, uint64 snap_manifest_ver, const SiftPart *part, Snapshot snap,
						 const SiftVariantExcSummary *exc, int *nexc)
{
	sift_cdi_scan_begin_part(s, slot, rel, schema, e, tv, snap_manifest_ver, part, snap);
	return map_exceptions(s, schema, exc, nexc);
}

const SiftVariantExcSummary *
sift_cdi_pin_exceptions(F2Scan *s, Relation rel, const SiftColSchema *schema, const SiftPartitionEntry *e,
						const SiftPartTailView *tv, uint64 ver, SiftF2PartPin *pin, Snapshot snap, uint32 only_g, int *nexc)
{
	const SiftVariantExcSummary *exc = sift_f2_pin_exc(rel, pin, nexc);

	if (tv && tv->has_col_delta && only_g != PG_UINT32_MAX && *nexc == 0 && point_map(s, rel, schema, e, tv, ver, pin, snap, only_g))
		return map_exceptions(s, schema, exc, nexc);
	return sift_cdi_slot_exceptions(s, NULL, rel, schema, e, tv, ver, pin->part, snap, exc, nexc);
}

const SiftVariantExcSummary *
sift_cdi_scan_patches(const F2Scan *s, const SiftColSchema *schema, int *npatch)
{
	MemoryContext old;
	const SiftVariantExcSummary *out;

	if (s->cd == NULL || s->cd->map == NULL)
	{
		*npatch = 0;
		return NULL;
	}
	old = MemoryContextSwitchTo(s->cx);
	out = sift_cdi_exceptions(s->cd->map, NULL, 0, s->cd->pruned_leaf, schema->ncols, npatch);
	MemoryContextSwitchTo(old);
	return out;
}

const SiftColDeltaGranMap *
sift_cdi_scan_granule_map(const F2Scan *s, uint32 g)
{
	return s->cd != NULL && s->cd->map != NULL ? sift_col_delta_gran_map(s->cd->map, g) : NULL;
}


bool
sift_cdi_scan_patch(F2Scan *s, const SiftColSchema *schema, uint32 g, ColView *views, uint64 *tids, int n, MemoryContext cx)
{
	const SiftColDeltaGranMap *gm = sift_cdi_scan_granule_map(s, g);

	if (gm == NULL)
		return false;
	sift_cdi_patch_granule(gm, schema->ncols, views, tids, n, cx);
	return sift_cdi_gran_remaps(gm);
}

void
sift_cdi_scan_remap_tids(const F2Scan *s, uint32 g, uint64 *tids, int n)
{
	const SiftColDeltaGranMap *gm = sift_cdi_scan_granule_map(s, g);

	if (gm != NULL)
		sift_cdi_remap_tids(gm, tids, n);
}

bool
sift_cdi_scan_remaps(const F2Scan *s, uint32 g)
{
	return sift_cdi_gran_remaps(sift_cdi_scan_granule_map(s, g));
}

const SiftColDeltaPartMap *
sift_cdi_scan_swap_map(F2Scan *s, const SiftColDeltaPartMap *map)
{
	const SiftColDeltaPartMap *had;

	if (s->cd == NULL)
		return NULL;
	had = s->cd->map;
	s->cd->map = map;
	return had;
}

/* ---- the UPDATE ---- */

#ifdef SIFT_TESTING
static int64 remap_misses = 0;
static int64 remap_builds = 0;
#endif

typedef struct CdCacheEntry
{
	uint64		part_id;
	uint64		staged_bytes;
	bool		staged_valid;
	uint64		manifest_gen;
	uint64		appends;
	SiftColDeltaAnchor anchor;
	MemoryContext remap_cx;
	SiftCdRemapMap *remap;
	RemapWriters writers;
} CdCacheEntry;

typedef struct StagedMove
{
	uint64		new_tid;
	uint64		anchor_tid;
} StagedMove;

struct SiftCdRemapCache
{
	MemoryContext cx;
	MemoryContext remaps;
	HTAB	   *staged;
	CdCacheEntry *entries;
	int			n;
	int			cap;
	uint32	   *ht;				/* the place in entries of a part_id, plus one */
	uint32		mask;
};

static struct SiftCdRemapCache *
cache_of(SiftTxnStage *st)
{
	struct SiftCdRemapCache *c = st->cd_cache;

	if (c != NULL)
		return c;
	c = MemoryContextAllocZero(TopTransactionContext, sizeof(*c));
	c->cx = AllocSetContextCreate(TopTransactionContext, "sift col delta remap cache", ALLOCSET_SMALL_SIZES);
	c->remaps = AllocSetContextCreate(c->cx, "sift published TID remaps", ALLOCSET_SMALL_SIZES);
	c->cap = 8;
	c->entries = MemoryContextAlloc(c->cx, c->cap * sizeof(CdCacheEntry));
	c->mask = 15;
	c->ht = MemoryContextAllocZero(c->cx, (c->mask + 1) * sizeof(uint32));
	st->cd_cache = c;
	return c;
}

static void
cache_grow(struct SiftCdRemapCache *c)
{
	c->mask = c->mask * 2 + 1;
	pfree(c->ht);
	c->ht = MemoryContextAllocZero(c->cx, (c->mask + 1) * sizeof(uint32));
	for (int i = 0; i < c->n; i++)
	{
		uint32		h = (uint32) (sift_fmix64(c->entries[i].part_id) & c->mask);

		while (c->ht[h] != 0)
			h = (h + 1) & c->mask;
		c->ht[h] = i + 1;
	}
}

static CdCacheEntry *
cache_entry(struct SiftCdRemapCache *c, uint64 part_id)
{
	uint32		h = (uint32) (sift_fmix64(part_id) & c->mask);

	for (; c->ht[h] != 0; h = (h + 1) & c->mask)
		if (c->entries[c->ht[h] - 1].part_id == part_id)
			return &c->entries[c->ht[h] - 1];
	if (c->n == c->cap)
	{
		c->cap *= 2;
		c->entries = repalloc(c->entries, c->cap * sizeof(CdCacheEntry));
	}
	c->entries[c->n] = (CdCacheEntry) {.part_id = part_id};
	c->ht[h] = ++c->n;
	if ((uint32) c->n * 2 > c->mask + 1)
		cache_grow(c);
	return &c->entries[c->n - 1];
}

static void
remap_drop(CdCacheEntry *ent)
{
	if (ent->remap_cx != NULL)
		MemoryContextDelete(ent->remap_cx);
	ent->remap_cx = NULL;
	ent->remap = NULL;
	ent->writers = (RemapWriters) {0};
}

static void
remaps_drop(struct SiftCdRemapCache *c)
{
	for (int i = 0; i < c->n; i++)
		remap_drop(&c->entries[i]);
}

void
sift_cdi_cache_staged_changed(SiftTxnStage *st)
{
	struct SiftCdRemapCache *c = st->cd_cache;

	if (c == NULL)
		return;
	for (int i = 0; i < c->n; i++)
		c->entries[i].staged_valid = false;
	if (c->staged != NULL)
		hash_destroy(c->staged);
	c->staged = NULL;
}

void
sift_cdi_cache_sub_aborted(SiftTxnStage *st)
{
	if (st->cd_cache != NULL)
		remaps_drop(st->cd_cache);
}

void
sift_cdi_cache_free(SiftTxnStage *st)
{
	if (st->cd_cache == NULL)
		return;
	MemoryContextDelete(st->cd_cache->cx);
	pfree(st->cd_cache);
	st->cd_cache = NULL;
}

static void
staged_move_add(HTAB *staged, uint64 new_tid, uint64 anchor_tid)
{
	StagedMove *move = hash_search(staged, &new_tid, HASH_ENTER, NULL);

	move->anchor_tid = anchor_tid;
}

static const StagedMove *
staged_move_of(SiftTxnStage *st, uint64 tid)
{
	const SiftColDeltaStage *cd = st->host_stage;
	struct SiftCdRemapCache *c;

	if (cd == NULL || cd->n == 0)
		return NULL;
	c = cache_of(st);
	if (c->staged == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(uint64),.entrysize = sizeof(StagedMove),.hcxt = c->cx};

		c->staged = hash_create("sift staged TID remaps", cd->n, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		for (int i = 0; i < cd->n; i++)
		{
			const SiftStageColDelta *item = &cd->items[i];
			SiftColDeltaEntryHdr h;
			SiftColDeltaPatch col;
			const uint8 *rec = item->rec;

			if (rec == NULL)
				continue;
			memcpy(&h, rec, sizeof(h));
			SIFT_INVARIANT(sift_col_delta_decode_col(rec + sizeof(h), rec + h.rec_bytes, &col) != NULL &&
						   col.attnum == SIFT_CD_ATT_TID_REMAP, "a staged index column delta starts with its new TID");
			staged_move_add(c->staged, (uint64) col.val.i, item->anchor_tid);
		}
	}
	return hash_search(c->staged, &tid, HASH_FIND, NULL);
}

static bool
remap_current(const CdCacheEntry *ent, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 appends)
{
	return ent->remap_cx != NULL && ent->manifest_gen == entry->manifest_gen && ent->appends == appends &&
		memcmp(&ent->anchor, &tv->col_delta, sizeof(ent->anchor)) == 0 && writers_hold(&ent->writers);
}

static SiftCdRemap
published_remap(Relation rel, struct SiftCdRemapCache *c, const SiftPartitionEntry *entry, const SiftPartTailView *tv,
				uint64 ver, uint64 appends, uint64 tid)
{
	CdCacheEntry *ent = cache_entry(c, entry->part_id);
	MemoryContext cx, old;
	SiftCdRemapMap *map;
	RemapWriters writers = {0};
	const SiftCdRemap *hit;
	SiftCdRemap result;
	Size		budget = (Size) work_mem * 1024;

	if (tv->col_delta.flags & SIFT_CDLA_INDEXED_DIR)
	{
		SiftColDeltaTarget target = {.tid = tid};
		SiftColDeltaOps ops;

		sift_col_delta_ops_make(&ops, NULL, committed_or_current);
		sift_col_delta_point(rel, entry->part_id, tv, ver, &target, &ops, NULL);
		if (!target.part_gen)
			return (SiftCdRemap) {0};
		target.tid = 0;
		sift_col_delta_point(rel, entry->part_id, tv, ver, &target, &ops, NULL);
		if (target.tid != tid)
			return (SiftCdRemap) {0};
		return (SiftCdRemap) {target.part_gen, target.granule_id, target.row_ordinal, tid, 0};
	}
	if (remap_current(ent, entry, tv, appends))
	{
		hit = sift_cd_remap_by_new(ent->remap, tid);
		return hit == NULL ? (SiftCdRemap) {0} : *hit;
	}
	remap_drop(ent);
#ifdef SIFT_TESTING
	remap_builds++;
#endif
	cx = AllocSetContextCreate(CurrentMemoryContext, "sift partition TID remaps", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(cx);
	map = remap_load(rel, entry, tv, ver, &writers);
	MemoryContextSwitchTo(old);
	hit = sift_cd_remap_by_new(map, tid);
	result = hit == NULL ? (SiftCdRemap) {0} : *hit;
	if (MemoryContextMemAllocated(c->remaps, true) + MemoryContextMemAllocated(cx, true) > budget)
		remaps_drop(c);
	MemoryContextSetParent(cx, c->remaps);
	ent->remap_cx = cx;
	ent->remap = map;
	ent->writers = writers;
	ent->manifest_gen = entry->manifest_gen;
	ent->appends = appends;
	ent->anchor = tv->col_delta;
	return result;
}

static bool
address_is_current(Relation index, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftF2GranuleBuf *gb, uint16 row)
{
	SiftColDeltaTarget target = {gb->pin->part_gen, gb->granule_id, row, 0};
	SiftColDeltaOps ops;

	if (!tv->has_col_delta)
		return true;
	sift_col_delta_ops_make(&ops, NULL, committed_or_current);
	sift_col_delta_point(index, entry->part_id, tv, 0, &target, &ops, NULL);
	return target.tid == 0 || target.tid == gb->tids[row];
}

typedef struct LocateCurrent
{
	Relation	index;
	SiftF2Store *store;
	struct SiftCdRemapCache *cache;
	SiftPartTailView *tail;
	const SiftF2KeyRange *range;
} LocateCurrent;

static bool
not_moved_on(const SiftF2GranuleBuf *gb, const SiftPartitionEntry *entry, int row, void *arg)
{
	LocateCurrent *current = arg;
	SiftPartTailView tv;

	SIFT_F2_GATE(SIFT_F2_GATE_CD_LOCATE);
	sift_part_tail_read_captured(current->index, entry, 0, &tv);
	if (!address_is_current(current->index, entry, &tv, gb, (uint16) row))
		return false;
	if (current->tail != NULL)
		*current->tail = tv;
	return true;
}

static bool
locate_remapped(const SiftPlanSnapshot *view, const SiftStructRead *read, uint64 tid, SiftF2Loc *loc, void *arg)
{
	LocateCurrent *current = arg;

#ifdef SIFT_TESTING
	remap_misses++;
#endif
	const SiftF2KeyRange *range = current->range;
	int			end;
	int			first = sift_f2_key_partitions(view->partitions, view->npartitions, range, &end);

	for (int i = first; i < end; i++)
	{
		SiftPartitionEntry entry = view->partitions[i];
		const SiftPlanPartList *list = &view->partlists[i];
		SiftPartTailView tv;
		SiftCdRemap hit;
		uint64		appends;

		CHECK_FOR_INTERRUPTS();
		if (sift_partentry_is_tail_backed(&entry) && sift_partentry_disk_tail_blk(&entry) == InvalidBlockNumber)
			continue;
		appends = sift_part_appends(&current->index->rd_locator, (uint32) entry.part_id);
		sift_part_tail_read_captured(read->rel, &entry, view->manifest_version, &tv);
		if (current->tail != NULL && !current->index->rd_index->indisunique && BlockNumberIsValid(tv.l0_head) &&
			!sift_l0_slab_is_dir(current->index, entry.part_id, tv.l0_head) &&
			sift_l0_slab_rows(current->index, entry.part_id, tv.l0_head) < SIFT_L0_MICRO_MIN &&
			sift_slab_has_tid(current->index, entry.part_id, tv.l0_head, &current->store->spec, tid))
		{
			*current->tail = tv;
			*loc = (SiftF2Loc) {.entry = entry};
			return true;
		}
		if (!tv.has_col_delta || list->nparts == 0)
			continue;
		hit = published_remap(current->index, current->cache, &entry, &tv, view->manifest_version, appends, tid);
		if (hit.part_gen == 0)
			continue;
		SIFT_F2_GATE(SIFT_F2_GATE_CD_LOCATE);
		for (int p = 0; p < list->nparts; p++)
			if (list->parts[p].part_gen == hit.part_gen &&
				sift_f2_locate_ordinal(current->index, current->store, &entry, &list->parts[p], hit.granule_id, hit.row, loc))
			{
				if (current->tail != NULL)
					*current->tail = tv;
				return true;
			}
	}
	return false;
}

bool
sift_cdi_locate_published(Relation index, SiftF2Store *store, SiftTxnStage *st, uint64 tid, SiftF2Loc *loc, SiftPartTailView *tail, const SiftF2KeyRange *range)
{
	LocateCurrent current = {index, store, cache_of(st), tail, range};

	SIFT_INVARIANT(!RecoveryInProgress(), "sift: only a writer locates a published row by its column delta remaps, and the append counts it keys them by are not replayed");

	if (!sift_f2_locate_published_if(index, store, tid, true, range, not_moved_on, locate_remapped, &current, loc))
		return false;
	if (loc->gb != NULL)
		return true;
	sift_l0_slab_flush_at(index, loc->entry.part_id, loc->entry.key_lo, &store->spec, tail->l0_head);
	return sift_f2_locate_published_if(index, store, tid, true, range, not_moved_on, locate_remapped, &current, loc) && loc->gb != NULL;
}

static void
key_absent_of(const SiftF2Rel *f, const SiftF2LeafDiff *d, bool *absent)
{
	for (int i = 0; i < d->nchanged; i++)
		absent[i] = f->key_leaf != NULL && f->key_leaf[d->leaf[i]] && !sift_key_row_present(d->cell[i].isnull, d->cell[i].tag);
}

static uint32
stage_pages(const SiftTxnStage *st, CdCacheEntry *ent)
{
	if (st->host_stage == NULL)
		return 0;
	if (!ent->staged_valid)
	{
		ent->staged_bytes = sift_col_delta_stage_part_bytes(st->host_stage, ent->part_id);
		ent->staged_valid = true;
	}
	return (uint32) ((ent->staged_bytes + SIFT_COL_DELTA_PAGE_ROOM - 1) / SIFT_COL_DELTA_PAGE_ROOM);
}

static void
stage_record(SiftTxnStage *st, CdCacheEntry *ent, const SiftPartitionEntry *e, uint64 anchor_tid, uint64 new_tid, const uint8 *rec)
{
	SiftColDeltaEntryHdr h;
	SiftStageColDelta *item;

	if (st->host_stage == NULL)
	{
		st->host_stage = MemoryContextAllocZero(TopTransactionContext, sizeof(SiftColDeltaStage));
		st->host_event = sift_col_delta_stage_event;
		st->host_holds_in = sift_col_delta_stage_holds_in;
	}
	memcpy(&h, rec, sizeof(h));
	item = sift_col_delta_stage_add(st->host_stage, e->part_id, e->key_lo, GetCurrentSubTransactionId(), rec);
	item->anchor_tid = anchor_tid;
	if (st->cd_cache->staged != NULL)
		staged_move_add(st->cd_cache->staged, new_tid, anchor_tid);
	ent->staged_bytes += h.rec_bytes;
	st->host_pending++;
	sift_stage_host_staged(st, ((const SiftColDeltaStage *) st->host_stage)->bytes);
}

static void
flush_stage_if_full(Relation index, SiftTxnStage *st)
{
	if (((const SiftColDeltaStage *) st->host_stage)->bytes < SIFT_COL_DELTA_STAGE_BYTES)
		return;
	sift_col_delta_stage_event(index, st, SIFT_STAGE_PRESSURE, 0, 0);
	sift_cdi_cache_staged_changed(st);
}

void
sift_cdi_flush_remapped_delete(Relation index, SiftTxnStage *st, uint64 tid)
{
	if (staged_move_of(st, tid) == NULL)
		return;
	sift_col_delta_stage_event(index, st, SIFT_STAGE_FLUSH, 0, 0);
	sift_cdi_cache_staged_changed(st);
}

/* Only an update whose new row is still staged can become a column delta; one an earlier flush of the statement wrote takes the delete path, before any diff or part is read */
static bool
new_row_staged(Relation index, uint64 tid)
{
	bool		staged = false;

	sift_stage_rows_among(index, &tid, 1, &staged);
	return staged;
}

/* A leaf of the key of a UNIQUE index changed: the new key must be looked up as a new entry, not patched into the old one */
static bool
unique_key_changed(Relation index, const SiftF2LeafDiff *d)
{
	const SiftColSchema *schema = sift_col_rel(index)->schema;	/* check-memory: allow nothing below reads the catalog */

	for (int i = 0; i < d->nchanged && index->rd_index->indisunique; i++)
		if (schema->cols[d->leaf[i]].attno <= IndexRelationGetNumberOfKeyAttributes(index))
			return true;
	return false;
}

/* PostgreSQL hints indexUnchanged from the key columns only: an entry with INCLUDE columns may still have changed leaves */
static bool
entry_unchanged(Relation index, bool index_unchanged)
{
	return index_unchanged && IndexRelationGetNumberOfKeyAttributes(index) == IndexRelationGetNumberOfAttributes(index);
}

bool
sift_cdi_stage_update(bool queued, const SiftF2DiffEnv *env, SiftTxnStage *st, HeapTuple oldt, HeapTuple newt, uint64 old_tid, bool index_unchanged)
{
	SiftF2Rel  *f = env->f;
	SiftF2Store *store = sift_f2_store_open(env->index);
	SiftF2DiffResult res;
	SiftF2Loc	loc;
	SiftPartTailView tv;
	CdCacheEntry *ent;
	SiftF2AdmitIn in;
	SiftColDeltaTarget target;
	bool		absent[SIFT_F2_DIFF_MAX_LEAVES];
	uint8		rec[SIFT_COL_DELTA_MAX_REC_BYTES];
	uint32		len;
	const uint64 new_tid = sift_f2_tid(&newt->t_self);
	const StagedMove *move;
	uint64		anchor_tid;

	if (!queued && !new_row_staged(env->index, new_tid))
		return false;
	if (entry_unchanged(env->index, index_unchanged))
		res = (SiftF2DiffResult) {.pred = SIFT_PRED_BOTH};
	else
		sift_f2_diff_update(env, oldt, newt, &res);
	if (res.pred != SIFT_PRED_BOTH || res.key_changed || res.leaves.rejected || unique_key_changed(env->index, &res.leaves) ||
		sift_f2_scope_reads_any(env->index, res.leaves.leaf, res.leaves.nchanged))
		return false;
	move = staged_move_of(st, old_tid);
	anchor_tid = move == NULL ? old_tid : move->anchor_tid;
	if (!sift_cdi_locate_published(env->index, store, st, anchor_tid, &loc, &tv, env->range))
		return false;
	ent = cache_entry(cache_of(st), loc.entry.part_id);
	target = (SiftColDeltaTarget) {.part_gen = loc.gb->pin->part_gen,.granule_id = loc.gb->granule_id,.row_ordinal = loc.row,.tid = old_tid};
	sift_f2_gbuf_unref(loc.gb);
	key_absent_of(f, &res.leaves, absent);
	len = sift_cdi_encode(rec, sizeof(rec), &target, GetCurrentTransactionId(), HeapTupleHeaderGetCmax(oldt->t_data), GetCurrentTransactionNestLevel() > 1, sift_cdi_time_flags(f->spec.time_cols, res.leaves.leaf, res.leaves.nchanged), new_tid, f->kinds,
						  res.leaves.leaf, res.leaves.cell, absent, res.leaves.nchanged);
	in = (SiftF2AdmitIn) {.tracked = true,.pred = res.pred,.nchanged_leaves = res.leaves.nchanged,.total_leaves = f->ncols,.payload_bytes = len ? len - sizeof(SiftColDeltaEntryHdr) : 0,
		.chain_pages = tv.has_col_delta ? tv.col_delta.npages : 0,.staged_pages = stage_pages(st, ent)};
	if (len == 0 || sift_f2_col_delta_admit_index(&in) != SIFT_F2A_OK || (!queued && !sift_stage_cancel_tid(st, new_tid)))
		return false;
	stage_record(st, ent, &loc.entry, anchor_tid, new_tid, rec);
	flush_stage_if_full(env->index, st);
	return true;
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_delta_remap_builds);

/* {the TID index misses an UPDATE resolved through the remaps of the column delta chains, the remaps it built for them} since the last call */
Datum
sift_test_col_delta_remap_builds(PG_FUNCTION_ARGS)
{
	Datum		d[2] = {Int64GetDatum(remap_misses), Int64GetDatum(remap_builds)};

	remap_misses = remap_builds = 0;
	PG_RETURN_ARRAYTYPE_P(construct_array_builtin(d, 2, INT8OID));
}
#endif

uint64 *
sift_cdi_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g, const SiftColDeltaGranMap *gm)
{
	uint64	   *tids = sift_part_read_tids(rel, part, dir, g);

	if (sift_cdi_gran_remaps(gm))
		sift_cdi_remap_tids(gm, tids, dir[g].nrows);
	return tids;
}
