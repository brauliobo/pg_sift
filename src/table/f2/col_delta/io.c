/*
 * table/f2/col_delta/io.c - the chain of column delta pages on disk, and what the table asks of it: the plan of an UPDATE (its stage is written by flush.c), the read of a snapshot's overlay
 * and the verdict of a modify.
 *
 * The pages are read through the buffers and copied (no buffer stays pinned), changed only through generic WAL (core/xlog.h) and published by the manifest: the anchor of a partition
 * names the newest page. A page is appended to in place under the partition lock; a new page is allocated from the metadata slab and committed with the manifest.
 */
#include "postgres.h"

#include "lib/ilist.h"
#include "utils/hsearch.h"

#include "access/detoast.h"
#include "access/htup_details.h"
#include "access/genam.h"
#include "access/transam.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "catalog/pg_type.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/derived/derived.h"
#include "col/f2/meta.h"
#include "col/f2/scope/int.h"
#include "core/cachebudget.h"
#include "col/f2/cache.h"
#include "core/catalog.h"
#include "core/f2/fsm/fsm.h"
#include "core/limits.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/worker.h"
#include "col/f2/store/schema.h"
#include "table/f2/chain_cache.h"
#include "table/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/cddir_xlog.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/io.h"
#include "table/f2/gcache.h"

#ifdef SIFT_TESTING
bool		sift_test_col_delta = true;
#endif

/* ---- the transactions of a chain ---- */

static bool
op_visible(void *ctx, TransactionId xmin, CommandId cid)
{
	SIFT_INVARIANT(ctx != NULL, "a column delta was asked for its visibility without a snapshot");
	return sift_tbl_f2_delta_visible((SiftTblVis *) ctx, xmin, cid);
}

static bool
op_is_current(void *ctx pg_attribute_unused(), TransactionId xid)
{
	return TransactionIdIsCurrentTransactionId(xid);
}

static bool
op_in_progress(void *ctx pg_attribute_unused(), TransactionId xid)
{
	return TransactionIdIsInProgress(xid);
}

static bool
op_is_aborted(void *ctx pg_attribute_unused(), TransactionId xid)
{
	return !TransactionIdIsCurrentTransactionId(xid) && !TransactionIdDidCommit(xid) && !TransactionIdIsInProgress(xid);
}

void
sift_col_delta_ops_make(SiftColDeltaOps *ops, void *ctx, bool (*visible) (void *ctx, TransactionId xmin, CommandId cid))
{
	*ops = (SiftColDeltaOps) {.ctx = ctx,.visible = visible,.is_current = op_is_current,.in_progress = op_in_progress,.is_aborted = op_is_aborted};
}

void
sift_col_delta_ops_init(SiftColDeltaOps *ops, SiftTblVis *vis)
{
	sift_col_delta_ops_make(ops, vis, op_visible);
}

/* ---- the pages of a chain ---- */

/* A standby replays the records that recycle a page of the chain while a scan reads it: a retry, not damage, unless the block fails again unchanged (sift_standby_recycled) */
static void
retry_if_recycled(Relation rel, BlockNumber blk, uint64 stamp, uint64 snap_manifest_ver)
{
	if (sift_standby_recycled(rel, blk, stamp, snap_manifest_ver))
		ereport(ERROR,
				(errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
				 errmsg("sift table \"%s\": a column delta page was recycled during the scan, retry", RelationGetRelationName(rel)),
				 errhint("Set hot_standby_feedback = on, or keep sift.standby_conflicts on at the primary.")));
}

static const char *
read_typed(SiftColDeltaDiskReader *d, SiftPageType type, BlockNumber blk, char *dst)
{
	Buffer		buf = sift_blk_read(d->rel, blk, BUFFER_LOCK_SHARE);
	Page		page = dst;
	memcpy(page, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect_snap(d->rel, page, blk, type, 0, d->part_id, d->snap_manifest_ver);
	if (!sift_page_sum_ok(page))
		retry_if_recycled(d->rel, blk, PageGetLSN(page), d->snap_manifest_ver);
	return NULL;
}

static const char *
read_page(void *ctx, BlockNumber blk, char *dst)
{
	return read_typed(ctx, SIFT_PT_COL_DELTA, blk, dst);
}

static const char *
read_dir_page(void *ctx, BlockNumber blk, char *dst)
{
	return read_typed(ctx, SIFT_PT_COL_DELTA_DIR, blk, dst);
}

SiftColDeltaPageReader
sift_col_delta_disk_reader(SiftColDeltaDiskReader *d)
{
	return (SiftColDeltaPageReader) {.read = read_page,.read_dir = read_dir_page,.ctx = d};
}

static bool
load_chain_pruned(Relation rel, const SiftPartitionEntry *entry, uint64 snap_manifest_ver, const SiftColDeltaPrune *prune, SiftColDeltaChain *chain)
{
	SiftPartTailView tv;
	SiftColDeltaDiskReader d = {.rel = rel,.part_id = (uint32) entry->part_id,.snap_manifest_ver = snap_manifest_ver};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&d);
	SiftStructRead read;
	bool volatile need_retry = false;
	const char *why = NULL;
	memset(chain, 0, sizeof(*chain));
	if ((entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0)
		return false;
	if (!sift_partentry_is_tail_backed(entry))
	{
		SiftColDeltaAnchor anchor = sift_manifest_read_col_delta(rel, entry);
		why = sift_col_delta_chain_read_pruned(&anchor, &reader, prune, chain);
		if (why != NULL)
		{
			retry_if_recycled(rel, anchor.delta_head_blkno, sift_col_delta_anchor_stamp(&anchor), snap_manifest_ver);
			SIFT_CORRUPT(rel, "%s (partition %llu).", why, (unsigned long long) entry->part_id);
		}
		return sift_col_delta_anchor_has_chain(&anchor);
	}
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		if (!sift_part_tail_read_chain(rel, entry, snap_manifest_ver, prune != NULL ? prune->part_gen : 0, &tv))
			need_retry = true;
		else if (tv.has_col_delta)
			why = sift_col_delta_chain_read_pruned(&tv.col_delta, &reader, prune, chain);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	if (need_retry)
		ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
						errmsg("sift table \"%s\": column delta anchor of partition %llu moved during read, retry",
							   RelationGetRelationName(rel), (unsigned long long) entry->part_id)));
	if (tv.has_col_delta && why != NULL)
	{
		retry_if_recycled(rel, tv.col_delta.delta_head_blkno, sift_col_delta_anchor_stamp(&tv.col_delta), snap_manifest_ver);
		SIFT_CORRUPT(rel, "%s (partition %llu).", why, (unsigned long long) entry->part_id);
	}
	return tv.has_col_delta;
}

static bool
load_chain(Relation rel, const SiftPartitionEntry *entry, uint64 snap_manifest_ver, SiftColDeltaChain *chain)
{
	return load_chain_pruned(rel, entry, snap_manifest_ver, NULL, chain);
}

bool
sift_col_delta_load_chain(Relation rel, const SiftPartitionEntry *entry, uint64 snap_manifest_ver, SiftColDeltaChain *chain)
{
	return load_chain(rel, entry, snap_manifest_ver, chain);
}

/* The visibility of a chain's records as one snapshot has it, and whether it can still change: a writer that is in progress, and that is not this transaction, may commit */
typedef struct SettledOps
{
	SiftTblVis *vis;
	TransactionId last_xid;
	bool		unsettled;
} SettledOps;

static bool
settled_visible(void *ctx, TransactionId xmin, CommandId cid)
{
	SettledOps *so = ctx;
	if (so->vis->snap->snapshot_type == SNAPSHOT_ANY && xmin != so->last_xid && TransactionIdIsNormal(xmin) && !TransactionIdIsCurrentTransactionId(xmin))
	{
		so->last_xid = xmin;
		so->unsettled |= TransactionIdIsInProgress(xmin);
	}
	return sift_tbl_f2_delta_visible(so->vis, xmin, cid);
}

static SiftColDeltaPartMap *
load_part_map_view(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftColDeltaPrune *prune, uint32 ngranules, SiftTblVis *vis, uint64 snap_manifest_ver, bool *settled)
{
	SiftColDeltaChain chain;
	SiftColDeltaOps ops;
	SettledOps	so = {.vis = vis};
	SiftColDeltaPartMap *map;
	const char *why = NULL;
	if (tv != NULL && (tv->cd_entries != NULL || (tv->col_delta.flags & SIFT_CDLA_INDEXED_DIR) == 0))
	{
		SiftColDeltaDiskReader d = {.rel = rel,.part_id = (uint32) entry->part_id,.snap_manifest_ver = snap_manifest_ver};
		SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&d);
		bool		recycled = false;
		memset(&chain, 0, sizeof(chain));
		if (!sift_col_delta_load_chain_view(rel, entry, tv, &reader, prune, snap_manifest_ver, &chain, &why, &recycled))
			return NULL;
		if (why != NULL)
		{
			if (recycled)
				retry_if_recycled(rel, tv->col_delta.delta_head_blkno, sift_col_delta_anchor_stamp(&tv->col_delta), snap_manifest_ver);
			SIFT_CORRUPT(rel, "%s (partition %llu).", why, (unsigned long long) entry->part_id);
		}
	}
	else if (!load_chain_pruned(rel, entry, snap_manifest_ver, prune, &chain))
		return NULL;
	sift_col_delta_ops_make(&ops, &so, settled_visible);
	map = sift_col_delta_build_part_map(&chain, prune->part_gen, ngranules, &ops, &why);
	if (why != NULL)
		SIFT_CORRUPT(rel, "%s (partition %llu).", why, (unsigned long long) entry->part_id);
	if (settled != NULL)
		*settled = !so.unsettled;
	return map;
}

SiftColDeltaPartMap *
sift_col_delta_load_part_map(Relation rel, const SiftPartitionEntry *entry, uint64 part_gen, uint32 ngranules, SiftTblVis *vis, uint64 snap_manifest_ver)
{
	SiftColDeltaPrune prune = {.part_gen = part_gen};
	return load_part_map_view(rel, entry, NULL, &prune, ngranules, vis, snap_manifest_ver, NULL);
}

SiftColDeltaPartMap *
sift_col_delta_load_part_map_view(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 part_gen, uint32 ngranules, SiftTblVis *vis, uint64 snap_manifest_ver)
{
	SiftColDeltaPrune prune = {.part_gen = part_gen};
	return load_part_map_view(rel, entry, tv, &prune, ngranules, vis, snap_manifest_ver, NULL);
}

uint64
sift_col_delta_part_att_bloom(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftPartDesc *part, SiftTblVis *vis, uint64 manifest_ver)
{
	SiftColDeltaPartMap *map = sift_col_delta_load_part_map_view(rel, entry, tv, part->part_gen, part->ngranules, vis, manifest_ver);
	uint64      bloom = map != NULL ? map->dirty_attnum_bloom : 0;

	if (map != NULL)
		sift_col_delta_part_map_free(map);
	return bloom;
}

/* ---- the overlay of a scan ---- */

/* What the retained map of a scan was made for: while all of it holds, no row's patches the snapshot sees can have changed */
typedef struct MapKey
{
	uint64		part_id;
	uint64		part_gen;
	uint64		manifest_gen;
	BlockNumber manifest_blk;
	BlockNumber tail_blk;
	bool		one_granule;	/* the map holds the patches of the pages that can name granule only */
	uint32		granule;
	SiftColDeltaAnchor anchor;
	uint64		appends;
	bool		recovery;
	uint64		head_gen;
	XLogRecPtr	head_lsn;
	uint32		head_used;
	uint32		head_crc;
	uint64		snap_xcc;		/* the transactions that had completed when the snapshot was taken: an MVCC snapshot with the same count sees the same writers, however its address is reused */
	TransactionId snap_xmin;
	TransactionId snap_xmax;
	CommandId	curcid;
	SubTransactionId subxid;
} MapKey;

typedef struct ScanPartKey
{
	uint64		part_id;
	uint64		part_gen;
} ScanPartKey;

typedef struct ScanPart
{
	ScanPartKey id;
	dlist_node	lru;
	bool		valid;
	bool		retained;
	MapKey		key;
	SiftColDeltaPartMap *map;
} ScanPart;

typedef struct ScanPartRef
{
	ScanPartKey key;
	ScanPart   *part;
} ScanPartRef;

struct SiftColDeltaScan
{
	Relation	rel;
	SiftTblVis *vis;
	MemoryContext cx;
	const SiftPlanSnapshot *view;
	SiftPlanSnapshot par_view;
	SiftPartitionEntry par_entry;
	SiftPartTailView par_tv;
	bool		point_lookup;
	uint64		attnum_bloom;
	ScanPart   *cur;
	HTAB	   *parts;
	dlist_head	lru;
	Size		bytes;
};

static Size
scan_part_bytes(const ScanPart *sp)
{
	return sizeof(ScanPart) + sizeof(ScanPartRef) + (sp->map != NULL ? sp->map->bytes : 0);
}

static void
scan_part_drop(SiftColDeltaScan *ds, ScanPart *sp)
{
	ds->bytes -= scan_part_bytes(sp);
	hash_search(ds->parts, &sp->id, HASH_REMOVE, NULL);
	dlist_delete(&sp->lru);
	sift_col_delta_part_map_unref(sp->map);
	pfree(sp);
}

static void
scan_release(void *arg)
{
	SiftColDeltaScan *ds = arg;
	dlist_iter	it;
	dlist_foreach(it, &ds->lru)
		sift_col_delta_part_map_unref(dlist_container(ScanPart, lru, it.cur)->map);
}

SiftColDeltaScan *
sift_col_delta_scan_begin(Relation rel, SiftTblVis *vis, MemoryContext cx, bool point_lookup)
{
	SiftColDeltaScan *ds = MemoryContextAllocZero(cx, sizeof(SiftColDeltaScan));
	MemoryContextCallback *cb = MemoryContextAlloc(cx, sizeof(*cb));
	ds->rel = rel;
	ds->vis = vis;
	ds->cx = cx;
	ds->point_lookup = point_lookup;
	dlist_init(&ds->lru);
	cb->func = scan_release;
	cb->arg = ds;
	MemoryContextRegisterResetCallback(cx, cb);
	return ds;
}

void
sift_col_delta_scan_reset(SiftColDeltaScan *ds)
{
	dlist_iter	it;
	dlist_foreach(it, &ds->lru)
		dlist_container(ScanPart, lru, it.cur)->valid = false;
}

const SiftPlanSnapshot *
sift_col_delta_scan_set_view(SiftColDeltaScan *ds, const SiftPlanSnapshot *view)
{
	if (ds != NULL)
		ds->view = view;
	return view;
}

void
sift_col_delta_scan_set_tail(SiftColDeltaScan *ds, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 manifest_ver)
{
	if (ds == NULL)
		return;
	ds->par_entry = *e;
	ds->par_tv = *tv;
	ds->par_view = (SiftPlanSnapshot) {
		.manifest_version = manifest_ver,
		.npartitions = 1,
		.partitions = &ds->par_entry,
		.tails = &ds->par_tv,
	};
	ds->view = &ds->par_view;
}

/* The columns the reader decodes: the patches of the others are skipped, but for a serializable reader, whose rows a patch of any column by a writer it cannot see is a conflict out of */
void
sift_col_delta_scan_set_attnums(SiftColDeltaScan *ds, uint64 attnum_bloom)
{
	ds->attnum_bloom = ds->vis->serializable ? 0 : attnum_bloom | sift_cd_att_bit(SIFT_CD_ATT_TID_REMAP);
	while (!dlist_is_empty(&ds->lru))
		scan_part_drop(ds, dlist_head_element(ScanPart, lru, &ds->lru));
	if (ds->parts != NULL)
	{
		hash_destroy(ds->parts);
		ds->parts = NULL;
	}
	ds->cur = NULL;
}

SiftColDeltaPartMap *
sift_col_delta_scan_part_map(const SiftColDeltaScan *ds)
{
	return ds->cur != NULL ? ds->cur->map : NULL;
}

/*
 * The cells of column phys of the granule have just been decoded: the patches of the leaf that has it go over them. A part that holds the leaf in another kind than the column has now (a
 * numeric ALTER TABLE .. TYPE widened) is patched after the scan widens it (sift_col_delta_patch_widened)
 */
static void
patch_decoded(SiftF2GranuleBuf *gb, int phys)
{
	const SiftF2Store *store = gb->store;
	const SiftF2ColMap *map = gb->pin->col_map;
	int			leaf = map == NULL ? phys : phys < map->phys_ncols ? map->leaf_of_phys[phys] : -1;
	SiftColDeltaCells cells;
	if (leaf < 0 || (map != NULL && map->phys_kind[leaf] != store->kinds[leaf]))
		return;
	cells = (SiftColDeltaCells) {.kind = store->kinds[leaf],.i = gb->col_i[phys],.f = gb->col_f[phys],.s = gb->col_s[phys],.isnull = gb->col_isnull[phys],
								 .tagp = &gb->col_tag[phys],.nrows = gb->nrows,.cx = gb->cx};
	sift_col_delta_apply_cells(&cells, gb->patch_arg, store->leaf_attno[leaf]);
}

/* The key a map asked for now would have; false for a snapshot whose view of a record can change without the chain changing */
static bool
map_key_now(const SiftColDeltaScan *ds, const SiftPartitionEntry *entry, const SiftF2PartPin *pin, MapKey *k)
{
	Snapshot	snap = ds->vis->snap;
	const bool	latest = snap->snapshot_type == SNAPSHOT_ANY;
	const SiftPartTailView *tv = sift_col_delta_view_tail(ds->view, entry);
	if (!latest && (snap->snapshot_type != SNAPSHOT_MVCC || snap->snapXactCompletionCount == 0))
		return false;
	*k = (MapKey) {.part_id = entry->part_id,.part_gen = pin->part_gen,.recovery = RecoveryInProgress(),
		.manifest_gen = entry->manifest_gen,.manifest_blk = entry->manifest_blk,.tail_blk = sift_partentry_disk_tail_blk(entry),
		.snap_xcc = latest ? TransamVariables->xactCompletionCount : snap->snapXactCompletionCount,.snap_xmin = snap->xmin,.snap_xmax = snap->xmax,.curcid = snap->curcid,.subxid = GetCurrentSubTransactionId()};
	if (!k->recovery)
	{
		k->appends = sift_part_appends(&ds->rel->rd_locator, (uint32) entry->part_id);
		if (!latest)
			return true;
	}
	k->anchor = tv != NULL ? tv->col_delta : sift_manifest_read_col_delta(ds->rel, entry);
	if (k->recovery)
	{
		const SiftColDeltaAnchor *a = &k->anchor;
		Buffer		buf;
		Page		page;
		if (!sift_col_delta_anchor_has_chain(a))
			return false;
		buf = sift_blk_read(ds->rel, a->delta_head_blkno, BUFFER_LOCK_SHARE);
		page = BufferGetPage(buf);
		sift_page_expect_snap(ds->rel, page, a->delta_head_blkno, (a->flags & SIFT_CDLA_INDEXED_DIR) != 0 ? SIFT_PT_COL_DELTA_DIR : SIFT_PT_COL_DELTA, 0, (uint32) entry->part_id, 0);
		k->head_gen = SiftPageGetOpaque(page)->gen;
		k->head_lsn = PageGetLSN(page);
		k->head_used = SiftPageGetUsed(page);
		k->head_crc = *(const uint32 *) (SiftPageGetData(page) + SIFT_PAGE_CRC_OFF);
		UnlockReleaseBuffer(buf);
	}
	return true;
}

static bool
map_key_same(const MapKey *a, const MapKey *b)
{
	return a->part_id == b->part_id && a->part_gen == b->part_gen && a->one_granule == b->one_granule && a->granule == b->granule &&
		a->manifest_gen == b->manifest_gen && a->manifest_blk == b->manifest_blk && a->tail_blk == b->tail_blk &&
		a->recovery == b->recovery && a->appends == b->appends && memcmp(&a->anchor, &b->anchor, sizeof(a->anchor)) == 0 &&
		a->head_gen == b->head_gen && a->head_lsn == b->head_lsn && a->head_used == b->head_used && a->head_crc == b->head_crc && a->snap_xcc == b->snap_xcc && a->snap_xmin == b->snap_xmin && a->snap_xmax == b->snap_xmax &&
		a->curcid == b->curcid && a->subxid == b->subxid;
}

static ScanPart *
scan_part_get(SiftColDeltaScan *ds, const SiftPartitionEntry *entry, const SiftF2PartPin *pin)
{
	ScanPartKey	key = {entry->part_id, pin->part_gen};
	ScanPartRef *ref;
	bool		found;
	if (ds->parts == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(key),.entrysize = sizeof(ScanPartRef),.hcxt = ds->cx};
		ds->parts = hash_create("sift column delta scan parts", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	ref = hash_search(ds->parts, &key, HASH_FIND, NULL);
	if (ref == NULL)
	{
		ScanPart   *sp = MemoryContextAllocZero(ds->cx, sizeof(ScanPart));
		ref = hash_search(ds->parts, &key, HASH_ENTER, &found);
		Assert(!found);
		ref->part = sp;
		sp->id = key;
		dlist_push_tail(&ds->lru, &sp->lru);
		ds->bytes += scan_part_bytes(sp);
	}
	return ref->part;
}

/* Reuse the settled map of the part across statements. The first lookup needs snapshot-specific patches only for its granule. */
static void
scan_load_map(SiftColDeltaScan *ds, ScanPart *sp, const SiftPartitionEntry *entry, const SiftF2PartPin *pin, uint32 granule_id)
{
	const bool	latest = ds->point_lookup && ds->vis->snap->snapshot_type == SNAPSHOT_ANY;
	const bool	point = latest && pin->part->hdr.ngranules > 1;
	const bool	held = (sp->retained || (latest && sp->valid)) && (!sp->key.one_granule || sp->key.granule == granule_id);
	const bool	whole = !point && (sp->valid || (latest && pin->part->hdr.ngranules == 1) || (held && !sp->key.one_granule));
	const SiftPartTailView *tail = sift_col_delta_view_tail(ds->view, entry);
	MapKey		now = {.part_id = entry->part_id,.part_gen = pin->part_gen};
	bool		keyed = map_key_now(ds, entry, pin, &now);
	MemoryContext map_cx;
	MemoryContext old;
	SiftColDeltaPrune prune = {.part_gen = pin->part_gen,.by_granule = !whole,.granule_lo = granule_id,.granule_hi = granule_id,.attnum_bloom = ds->attnum_bloom};
	bool		settled = false;
	SiftColDeltaPartMap *loaded;
	sp->valid = true;
	now.one_granule = !whole;
	now.granule = whole ? 0 : granule_id;
	if (held && keyed && map_key_same(&now, &sp->key))
		return;
	sift_col_delta_part_map_unref(sp->map);
	sp->map = NULL;
	if (sift_col_delta_mapcache_get(ds->rel, entry, tail, pin->part_gen, pin->part->hdr.ngranules, whole ? PG_UINT32_MAX : granule_id,
								   point ? granule_id : PG_UINT32_MAX, ds->vis, ds->attnum_bloom, &loaded, &settled))
	{
		if (settled && !point)
		{
			now.one_granule = false;
			now.granule = 0;
		}
		sp->map = loaded;
		sp->key = now;
		sp->retained = keyed && settled;
		return;
	}
	map_cx = sift_col_delta_part_map_context(ds->cx);
	old = MemoryContextSwitchTo(map_cx);
	loaded = load_part_map_view(ds->rel, entry, tail, &prune, pin->part->hdr.ngranules,
								ds->vis, ds->view != NULL ? ds->view->manifest_version : 0, &settled);
	MemoryContextSwitchTo(old);
	sp->map = sift_col_delta_part_map_share(map_cx, loaded);
	sp->key = keyed ? now : (MapKey) {.part_id = entry->part_id,.part_gen = pin->part_gen,.one_granule = !whole,.granule = whole ? 0 : granule_id};
	sp->retained = keyed && settled;
}

/* The map is of the part the granule is in; a second granule of the part is a scan's, and reads the whole of it once. The first granule a scan asks of a part reads only the pages of the chain that can name it.
 * A SERIALIZABLE scan looks again for conflicting writes. A point fetch with a non-MVCC snapshot revalidates its map because appends and commits can change the latest row. */
const SiftColDeltaGranMap *
sift_col_delta_scan_granule(SiftColDeltaScan *ds, const SiftPartitionEntry *entry, const SiftF2PartPin *pin, uint32 granule_id)
{
	ScanPart   *sp;
	const bool	mutable_snapshot = ds->point_lookup && ds->vis->snap->snapshot_type != SNAPSHOT_MVCC;

	/* L0 micro-slabs (part == NULL or part_gen == 0) never hold column deltas. */
	if ((entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 || pin == NULL || pin->part == NULL || pin->part_gen == 0)
		return NULL;
	sp = scan_part_get(ds, entry, pin);
	if (!sp->valid || mutable_snapshot || ds->vis->serializable || (sp->key.one_granule && sp->key.granule != granule_id))
	{
		Size		had = scan_part_bytes(sp);
		scan_load_map(ds, sp, entry, pin, granule_id);
		ds->bytes = ds->bytes - had + scan_part_bytes(sp);
	}
	dlist_move_tail(&ds->lru, &sp->lru);
	while (ds->bytes > sift_cache_scan_bytes() && dlist_head_element(ScanPart, lru, &ds->lru) != sp)
		scan_part_drop(ds, dlist_head_element(ScanPart, lru, &ds->lru));
	ds->cur = sp;
	return sp->map != NULL ? sift_col_delta_gran_map(sp->map, granule_id) : NULL;
}

const SiftColDeltaGranMap *
sift_col_delta_scan_map(SiftColDeltaScan *ds, const SiftPartitionEntry *entry, const SiftF2GranuleBuf *gb)
{
	return sift_col_delta_scan_granule(ds, entry, gb->pin, gb->granule_id);
}

void
sift_col_delta_scan_attach(SiftColDeltaScan *ds, const SiftPartitionEntry *entry, SiftF2GranuleBuf *gb)
{
	const SiftColDeltaGranMap *gm = sift_col_delta_scan_map(ds, entry, gb);
	if (gm == NULL)
		return;
	sift_col_delta_part_map_hold_in(gb->cx, ds->cur->map);
	gb->patch_arg = gm;
	gb->patch = patch_decoded;
}

static SiftColDeltaTarget
target_of(const SiftF2Loc *loc, uint64 tid)
{
	return (SiftColDeltaTarget) {.part_gen = loc->gb->pin->part_gen,.granule_id = loc->gb->granule_id,.row_ordinal = loc->row,.tid = tid};
}

SiftColDeltaWriters
sift_col_delta_writers_of(Relation rel, const SiftF2Loc *loc, uint64 tid, const SiftColDeltaOps *ops)
{
	SiftColDeltaWriters w = {0};
	SiftColDeltaTarget t;
	const SiftColDeltaLog *log;
	SiftColDeltaAnchor anchor;
	SiftPartTailView tv;
	if ((loc->entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 ||
		loc->gb == NULL || loc->gb->pin == NULL || loc->gb->pin->part_gen == 0)
		return w;
	t = target_of(loc, tid);
	if (sift_partentry_is_tail_backed(&loc->entry))
	{
		sift_part_tail_read(rel, &loc->entry, &tv);
		if (!tv.has_col_delta)
			return w;
		anchor = tv.col_delta;
	}
	else
		anchor = sift_manifest_read_col_delta(rel, &loc->entry);
	if (!sift_col_delta_log_fits(rel, &loc->entry, &anchor))
		return sift_col_delta_foreign_writers(rel, &loc->entry, &anchor, &t, ops);
	log = sift_col_delta_log(rel, &loc->entry);
	for (int i = log == NULL ? -1 : sift_col_delta_log_newest(log, tid); i >= 0; i = sift_col_delta_log_prev(log, i))
	{
		const SiftColDeltaEntryHdr *h = sift_col_delta_log_hdr(log, i);

		if (sift_col_delta_rec_is_of_row(h, &t) && sift_col_delta_writers_add(&w, h, ops))
			break;
	}
	return w;
}

static SiftColDeltaLast
sift_col_delta_latest_of(Relation rel, const SiftF2Loc *loc, uint64 tid)
{
	SiftColDeltaOps ops;

	sift_col_delta_ops_init(&ops, NULL);
	return sift_col_delta_writers_of(rel, loc, tid, &ops).newest;
}

SiftColDeltaVerdict
sift_col_delta_modify_verdict(Relation rel, const SiftF2Loc *loc, uint64 tid, CommandId cid, Snapshot snap)
{
	SiftTblVis	vis;
	SiftColDeltaOps ops;
	SiftColDeltaLast last;

	sift_col_delta_ops_init(&ops, NULL);
	last = sift_col_delta_writers_of(rel, loc, tid, &ops).newest;
	if (!last.found)
		return (SiftColDeltaVerdict) {.result = TM_Ok};
	sift_tbl_f2_vis_begin(&vis, rel, snap);
	ops.ctx = &vis;
	return sift_col_delta_judge(&rel->rd_locator, tid, cid, &last, &ops);
}

bool
sift_col_delta_ack_latest(Relation rel, const SiftF2Loc *loc, uint64 tid, CommandId cid)
{
	SiftColDeltaLast last = sift_col_delta_latest_of(rel, loc, tid);

	if (!last.found)
		return false;
	sift_epq_ack_record(&rel->rd_locator, tid, cid, &last);
	return true;
}

/* ---- the plan of an UPDATE ---- */

static Bitmapset *
protect_declared(Bitmapset *s, Relation rel, const SiftF2Store *store)
{
	if (store->opts.connect[0] != '\0')
	{
		for (int l = 0; l < store->ncols; l++)
			s = bms_add_member(s, store->leaf_attno[l] - FirstLowInvalidHeapAttributeNumber);
		return s;
	}
	for (int i = 0; i < store->nscopes; i++)
	{
		const struct SiftScopeDecl *d = &store->scopes[i];

		s = bms_add_member(s, store->leaf_attno[d->member_leaf] - FirstLowInvalidHeapAttributeNumber);
		if (d->time_leaf >= 0)
			s = bms_add_member(s, store->leaf_attno[d->time_leaf] - FirstLowInvalidHeapAttributeNumber);
		for (int l = 0; l < store->ncols; l++)
			if (sift_f2s_kept(store, d->spec, l))
				s = bms_add_member(s, store->leaf_attno[l] - FirstLowInvalidHeapAttributeNumber);
	}
	List *indexes = RelationGetIndexList(rel);

	foreach_oid(oid, indexes)
		if (sift_derived_kind(sift_relid_relam(oid)) == SIFT_AM_SCOPE)
		{
			Relation index = try_index_open(oid, AccessShareLock);
			SiftScopeOptions options;
			SiftF2ScopeCfg cfg;

			if (index == NULL)
				continue;
			sift_scope_am_options(index, &options);
			if (sift_f2s_cfg_options(rel, store, 0, &options, &cfg, true))
				s = bms_join(s, sift_f2s_index_attrs(store, &cfg));
			index_close(index, AccessShareLock);
		}
	list_free(indexes);
	return s;
}

Bitmapset *
sift_col_delta_protected_attrs(Relation rel, const SiftF2Store *store)
{
	Bitmapset  *s = protect_declared(NULL, rel, store);

	for (int k = 0; k < store->nkey; k++)
		s = bms_add_member(s, store->leaf_attno[store->key_cols[k]] - FirstLowInvalidHeapAttributeNumber);
	for (int l = 0; l < store->ncols; l++)
		if (store->att_first[store->leaf_attno[l]] != l)
			s = bms_add_member(s, store->leaf_attno[l] - FirstLowInvalidHeapAttributeNumber);
	return s;
}

static int
live_attrs(const SiftF2Store *store)
{
	int			n = 0;

	for (int a = 1; a <= store->natts; a++)
		n += store->att_first[a] >= 0;
	return n;
}

static bool
after_update_triggers(Relation rel)
{
	const TriggerDesc *td = rel->trigdesc;

	return td != NULL && (td->trig_update_after_row || td->trig_update_old_table || td->trig_update_new_table);
}

static bool
too_big(Form_pg_attribute att, Datum d)
{
	if (att->attlen > 0)
		return false;
	if (att->attlen == -1)
		return toast_raw_datum_size(d) > SIFT_COL_DELTA_MAX_PAYLOAD;
	return strlen(DatumGetCString(d)) + 1 > SIFT_COL_DELTA_MAX_PAYLOAD;
}

static uint8
time_flag_of(const SiftF2Store *store, int16 attnum)
{
	uint8		f = 0;

	for (int k = 0; k < SIFT_MANIFEST_TIME_COLS; k++)
		if (store->spec.time_cols[k] > 0 && store->leaf_attno[store->spec.time_cols[k] - 1] == attnum)
			f |= k == 0 ? SIFT_CDENT_FLAG_HAS_TIME0 : SIFT_CDENT_FLAG_HAS_TIME1;
	return f;
}

static bool
member_of(const Bitmapset *s, int attnum)
{
	return bms_is_member(attnum - FirstLowInvalidHeapAttributeNumber, s);
}

typedef struct Diff
{
	int			nchanged;
	bool		hits_index;
	bool		hits_summarized;
	bool		hits_protected;
	bool		oversize;
} Diff;

static void
diff_row(Relation rel, SiftF2Store *store, TupleTableSlot *old, TupleTableSlot *new, SiftColDeltaPlan *plan, Diff *d)
{
	TupleDesc	desc = RelationGetDescr(rel);
	SiftTblF2Extra *x = sift_tbl_extra(store);

	slot_getallattrs(old);
	slot_getallattrs(new);
	for (int a = 1; a <= store->natts; a++)
	{
		Form_pg_attribute att = TupleDescAttr(desc, a - 1);
		int			leaf = store->att_first[a];

		if (leaf < 0 || sift_tbl_f2_attr_equal(att, old->tts_values[a - 1], old->tts_isnull[a - 1], new->tts_values[a - 1], new->tts_isnull[a - 1]))
			continue;
		d->hits_index |= member_of(x->hot_blocking_attrs, a);
		d->hits_summarized |= member_of(x->summarized_attrs, a);
		d->hits_protected |= member_of(x->protected_attrs, a);
		d->oversize |= !new->tts_isnull[a - 1] && too_big(att, new->tts_values[a - 1]);
		plan->flags |= time_flag_of(store, (int16) a);
		if (d->nchanged < SIFT_COL_DELTA_MAX_COLS_PER_REC && !d->oversize)
		{
			SiftColDeltaCol *c = &plan->cols[d->nchanged];

			c->attnum = (int16) a;
			c->kind = store->kinds[leaf];
			c->cell = (SiftCell) {.isnull = new->tts_isnull[a - 1]};
			if (!c->cell.isnull)
				sift_f2_cell_of_datum(store, att, new->tts_values[a - 1], CurrentMemoryContext, false, &c->cell);
			/* a value the record cannot carry: a null cell that keeps the datum in an exception (a NaN or an infinity of a numeric) */
			d->oversize |= c->cell.isnull != new->tts_isnull[a - 1];
		}
		d->nchanged++;
	}
}

void
sift_col_delta_plan(Relation rel, SiftF2Store *store, const SiftF2Loc *loc, TupleTableSlot *old, TupleTableSlot *new, SiftColDeltaPlan *plan)
{
	Diff		d = {0};
	SiftColDeltaPolicyIn in = {0};
	SiftColDeltaStage *staged = sift_stage_get(rel, &store->spec)->host_stage;

	memset(plan, 0, sizeof(*plan));
	diff_row(rel, store, old, new, plan, &d);
	in.live_attrs = live_attrs(store);
	in.row_in_part = loc->gb != NULL && loc->gb->pin != NULL && loc->gb->pin->part_gen != 0;
	in.after_update_triggers = after_update_triggers(rel);
	in.nchanged = d.nchanged;
	in.hits_index = d.hits_index;
	in.hits_protected = d.hits_protected;
	in.payload_bytes = d.oversize || d.nchanged > SIFT_COL_DELTA_MAX_COLS_PER_REC ? UINT32_MAX : sift_col_delta_payload_bytes(plan->cols, d.nchanged);
	if (in.row_in_part)
	{
		SiftPartitionEntry cur;

		if (sift_manifest_find_entry(rel, loc->entry.part_id, loc->entry.key_lo, &cur) &&
			(cur.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
			in.chain_pages = sift_manifest_read_col_delta(rel, &cur).npages;
		else if ((loc->entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
			in.chain_pages = sift_manifest_read_col_delta(rel, &loc->entry).npages;
	}
	if (staged != NULL)
		in.staged_pages = (uint32) ((sift_col_delta_stage_part_bytes(staged, loc->entry.part_id) + SIFT_COL_DELTA_PAGE_ROOM - 1) / SIFT_COL_DELTA_PAGE_ROOM);
	plan->reason = sift_col_delta_admit(&in);
	if (plan->reason == SIFT_CD_OK && in.chain_pages + in.staged_pages >= (uint32) sift_limit(col_delta_max_pages, SIFT_COL_DELTA_MAX_PAGES))
		plan->reason = SIFT_CD_CHAIN_FULL;
	if (plan->reason != SIFT_CD_OK)
		return;
	plan->nchanged = d.nchanged;
	plan->summarizing = d.hits_summarized;
	plan->part_id = loc->entry.part_id;
	memcpy(plan->key_lo, loc->entry.key_lo, SIFT_BOUND_BYTES);
	plan->target = target_of(loc, sift_tbl_tid_pack(&old->tts_tid));
}

void
sift_col_delta_stage_plan(Relation rel, const SiftColDeltaPlan *plan, CommandId cid)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	SiftTxnStage *st = sift_stage_get(rel, &store->spec);
	uint8		rec[SIFT_COL_DELTA_MAX_REC_BYTES];
	uint8		flags = plan->flags | (GetCurrentTransactionNestLevel() > 1 ? SIFT_CDENT_FLAG_SUBXID : 0);
	uint32		n = sift_col_delta_encode(rec, sizeof(rec), &plan->target, GetCurrentTransactionId(), cid, flags | (plan->nchanged == 0 ? SIFT_CDENT_FLAG_NOOP : 0), plan->cols, plan->nchanged);

	SIFT_INVARIANT(n > 0, "an admitted column delta does not fit a record");
	if (st->host_stage == NULL)
	{
		/* MEM[MEM-TBL-16]: TopTransactionContext staged col_deltas (items[] + rec copies) */
		st->host_stage = MemoryContextAllocZero(TopTransactionContext, sizeof(SiftColDeltaStage));
		st->host_event = sift_col_delta_stage_event;
		st->host_holds_in = sift_col_delta_stage_holds_in;
	}
	else if (((const SiftColDeltaStage *) st->host_stage)->bytes + n >= SIFT_COL_DELTA_TBL_STAGE_BYTES)
		sift_col_delta_stage_event(rel, st, SIFT_STAGE_FLUSH, 0, 0);
	sift_col_delta_stage_add(st->host_stage, plan->part_id, plan->key_lo, GetCurrentSubTransactionId(), rec);
	st->host_pending++;
	sift_stage_host_staged(st, ((const SiftColDeltaStage *) st->host_stage)->bytes);
}

/* ---- writing the stage ---- */

SiftPartitionEntry
sift_col_delta_fresh_entry(Relation rel, uint64 part_id, const uint8 *key_lo)
{
	SiftPartitionEntry e;

	if (!sift_manifest_find_entry(rel, part_id, key_lo, &e))
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("sift: partition %llu is not in the manifest", (unsigned long long) part_id)));
	return e;
}

struct SiftColDeltaChainOut
{
	SiftColDeltaDiskChain d;
	SiftColDeltaWriter w;
	SiftColDeltaAnchor *anchor;
	FullTransactionId next;
	SiftColDeltaCarry *carry;
};

static void
chain_out_page(void *ctx, SiftColDeltaBatch *page)
{
	SiftColDeltaChainOut *o = ctx;

	sift_col_delta_chain_append(&o->w, o->anchor, page, o->next);
	sift_col_delta_batch_free(page);
}

SiftColDeltaChainOut *
sift_col_delta_chain_out_begin(Relation rel, const SiftPartitionEntry *entry, SiftColDeltaAnchor *anchor)
{
	SiftColDeltaChainOut *o = palloc0(sizeof(SiftColDeltaChainOut));

	o->d = (SiftColDeltaDiskChain) {.rel = rel,.entry = entry,.capture = anchor};
	o->w = sift_col_delta_disk_writer(&o->d);
	o->anchor = anchor;
	o->carry = sift_col_delta_carry_begin(chain_out_page, o);
	*anchor = sift_col_delta_anchor_none();
	return o;
}

/* The records that stay never need more pages than the chain they stay of has: the generations of the pages are reserved once a feed */
void
sift_col_delta_chain_out_feed(SiftColDeltaChainOut *o, const SiftColDeltaCompactPlan *plan, const SiftColDeltaPageSource *src, FullTransactionId next, const SiftColDeltaRemap *remap)
{
	if (src->npages > 0)
	{
		o->d.gen_next = sift_manifest_new_gen(o->d.rel, src->npages);
		o->d.gen_left = src->npages;
	}
	o->next = next;
	sift_col_delta_carry_feed(o->carry, plan, src, next, remap);
}

void
sift_col_delta_chain_out_end(SiftColDeltaChainOut *o)
{
	sift_col_delta_carry_end(o->carry);
	sift_col_delta_disk_finish(&o->d);
	pfree(o);
}

SiftColDeltaDiskChain *
sift_col_delta_chain_out_disk(SiftColDeltaChainOut *o)
{
	return &o->d;
}

void
sift_col_delta_write_carry(Relation rel, const SiftPartitionEntry *entry, const SiftColDeltaCompactPlan *plan, const SiftColDeltaPageSource *src, FullTransactionId next,
						   const SiftColDeltaRemap *remap, SiftColDeltaAnchor *anchor)
{
	MemoryContext old_cx = CurrentMemoryContext;
	uint32		holdoff = InterruptHoldoffCount;
	SiftColDeltaChainOut * volatile o = sift_col_delta_chain_out_begin(rel, entry, anchor);

	PG_TRY();
	{
		sift_col_delta_chain_out_feed(o, plan, src, next, remap);
		sift_col_delta_chain_out_end(o);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		sift_xlog_catch_release(&o->d.new_pages.x, holdoff, InvalidBuffer);
		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		sift_col_delta_disk_abort(&o->d);
		RESUME_INTERRUPTS();
		sift_fsm_note_orphans(&rel->rd_locator);
		ReThrowError(edata);
	}
	PG_END_TRY();
}
