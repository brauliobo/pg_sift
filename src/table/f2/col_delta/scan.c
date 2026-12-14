#include "postgres.h"

#include "access/xact.h"
#include "access/xlog.h"
#include "lib/ilist.h"
#include "storage/bufmgr.h"
#include "storage/procarray.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "col/f2/cache.h"
#include "col/f2/col_delta/idx.h"
#include "core/cachebudget.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/int.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/shm/manifest.h"
#include "table/f2/col_delta/cddir_xlog.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/dir_cov.h"
#include "table/f2/col_delta/io.h"
#include "table/f2/gcache.h"
#include "table/f2/tbl.h"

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

typedef struct PointTail
{
	uint64		manifest_ver;
	uint64		manifest_gen;
	uint64		part_id;
	uint64		appends;
	SiftPartTailView view;
} PointTail;

struct SiftColDeltaScan
{
	Relation	rel;
	SiftTblVis *vis;
	MemoryContext cx;
	const SiftPlanSnapshot *view;
	SiftPlanSnapshot par_view;
	SiftPartitionEntry par_entry;
	SiftPartTailView par_tv;
	PointTail	point_tail;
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
	if (ds != NULL && ds->view != view)
	{
		ds->view = view;
		SIFT_F2_GATE(SIFT_F2_GATE_SCAN_VIEW);
	}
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
map_key_now(const SiftColDeltaScan *ds, const SiftPartitionEntry *entry, const SiftF2PartPin *pin, const SiftPartTailView *tv, MapKey *k)
{
	Snapshot	snap = ds->vis->snap;
	const bool	latest = snap->snapshot_type == SNAPSHOT_ANY;

	if (!latest && (snap->snapshot_type != SNAPSHOT_MVCC || snap->snapXactCompletionCount == 0))
		return false;
	*k = (MapKey) {.part_id = entry->part_id,.part_gen = pin->part_gen,.recovery = RecoveryInProgress(),
		.manifest_gen = entry->manifest_gen,.manifest_blk = entry->manifest_blk,.tail_blk = sift_partentry_disk_tail_blk(entry),
		.snap_xcc = latest ? TransamVariables->xactCompletionCount : snap->snapXactCompletionCount,.snap_xmin = snap->xmin,.snap_xmax = snap->xmax,.curcid = snap->curcid,.subxid = GetCurrentSubTransactionId()};
	if (!k->recovery)
	{
		k->appends = sift_part_appends(&ds->rel->rd_locator, (uint32) entry->part_id);
		if (!latest && tv == NULL)
			return true;
	}
	k->anchor = tv != NULL ? tv->col_delta : sift_manifest_read_col_delta(ds->rel, entry);
	if (k->recovery && (tv == NULL || tv->cd_entries == NULL))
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

/* completions: whether transactions completing since may change the map; a settled map of the latest rows has no writer left whose end changes what it holds */
static bool
map_key_same(const MapKey *a, const MapKey *b, bool completions)
{
	return a->part_id == b->part_id && a->part_gen == b->part_gen && a->one_granule == b->one_granule && a->granule == b->granule &&
		a->manifest_gen == b->manifest_gen && a->manifest_blk == b->manifest_blk && a->tail_blk == b->tail_blk &&
		a->recovery == b->recovery && a->appends == b->appends && memcmp(&a->anchor, &b->anchor, sizeof(a->anchor)) == 0 &&
		a->head_gen == b->head_gen && a->head_lsn == b->head_lsn && a->head_used == b->head_used && a->head_crc == b->head_crc && (!completions || a->snap_xcc == b->snap_xcc) && a->snap_xmin == b->snap_xmin && a->snap_xmax == b->snap_xmax &&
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
scan_load_map(SiftColDeltaScan *ds, ScanPart *sp, const SiftPartitionEntry *entry, const SiftF2PartPin *pin, uint32 granule_id,
			  const SiftPartTailView *tv, uint64 ver)
{
	const bool	latest = ds->point_lookup && ds->vis->snap->snapshot_type == SNAPSHOT_ANY;
	const bool	point = latest && pin->part->hdr.ngranules > 1;
	const bool	held = (sp->retained || (latest && sp->valid)) && (!sp->key.one_granule || sp->key.granule == granule_id);
	const bool	whole = !point && (sp->valid || (latest && pin->part->hdr.ngranules == 1) || (held && !sp->key.one_granule));
	MapKey		now = {.part_id = entry->part_id,.part_gen = pin->part_gen};
	bool		keyed = map_key_now(ds, entry, pin, tv, &now);
	MemoryContext map_cx;
	MemoryContext old;
	SiftColDeltaPrune prune = {.part_gen = pin->part_gen,.by_granule = !whole,.granule_lo = granule_id,.granule_hi = granule_id,.attnum_bloom = ds->attnum_bloom};
	bool		settled = false;
	SiftColDeltaPartMap *loaded;

	sp->valid = true;
	now.one_granule = !whole;
	now.granule = whole ? 0 : granule_id;
	if (held && keyed && map_key_same(&now, &sp->key, !(latest && sp->retained)))
		return;
	sift_col_delta_part_map_unref(sp->map);
	sp->map = NULL;
	if (sift_col_delta_mapcache_get(ds->rel, entry, tv, ver, pin->part_gen, pin->part->hdr.ngranules, whole ? PG_UINT32_MAX : granule_id,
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
	loaded = sift_col_delta_load_map_pruned(ds->rel, entry, tv, &prune, pin->part->hdr.ngranules, ds->vis, ver, &settled);
	MemoryContextSwitchTo(old);
	sp->map = sift_col_delta_part_map_share(map_cx, loaded);
	sp->key = keyed ? now : (MapKey) {.part_id = entry->part_id,.part_gen = pin->part_gen,.one_granule = !whole,.granule = whole ? 0 : granule_id};
	sp->retained = keyed && settled;
}

/* The map is of the part the granule is in; a second granule of the part is a scan's, and reads the whole of it once. The first granule a scan asks of a part reads only the pages of the chain that can name it.
 * A SERIALIZABLE scan looks again for conflicting writes. A point fetch with a non-MVCC snapshot revalidates its map because appends and commits can change the latest row. */
static const SiftColDeltaGranMap *
scan_granule(SiftColDeltaScan *ds, const SiftPartitionEntry *entry, const SiftF2PartPin *pin, uint32 granule_id, const SiftPartTailView *tv, uint64 ver)
{
	ScanPart   *sp;
	const bool	mutable_snapshot = ds->point_lookup && ds->vis->snap->snapshot_type != SNAPSHOT_MVCC;

	/* L0 micro-slabs (part == NULL or part_gen == 0) never hold column deltas. */
	if ((tv != NULL ? !tv->has_col_delta : (entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0) || pin == NULL || pin->part_gen == 0)
	{
		ds->cur = NULL;
		return NULL;
	}
	if (tv != NULL && tv->cd_cov_complete &&
		!sift_cddir_cov_granule_dirty(tv->cd_cov, tv->ncd_cov, pin->part_gen, granule_id))
	{
#ifdef SIFT_TESTING
		sift_test_cddir_v2_neg_hits++;
#endif
		ds->cur = NULL;
		return NULL;
	}
	sp = scan_part_get(ds, entry, pin);
	if (!sp->valid || mutable_snapshot || ds->vis->serializable || (sp->key.one_granule && sp->key.granule != granule_id))
	{
		Size		had = scan_part_bytes(sp);

		scan_load_map(ds, sp, entry, pin, granule_id, tv, ver);
		ds->bytes = ds->bytes - had + scan_part_bytes(sp);
	}
	dlist_move_tail(&ds->lru, &sp->lru);
	while ((mutable_snapshot || ds->bytes > sift_cache_scan_bytes()) && dlist_head_element(ScanPart, lru, &ds->lru) != sp)
		scan_part_drop(ds, dlist_head_element(ScanPart, lru, &ds->lru));
	ds->cur = sp;
	return sift_f2_delta_ops.changes(sp->map, granule_id);
}

const SiftColDeltaGranMap *
sift_col_delta_scan_granule(SiftColDeltaScan *ds, const SiftPartitionEntry *entry, const SiftF2PartPin *pin, uint32 granule_id)
{
	return scan_granule(ds, entry, pin, granule_id, sift_col_delta_view_tail(ds->view, entry), ds->view != NULL ? ds->view->manifest_version : 0);
}

static bool
point_tail_read(SiftColDeltaScan *ds, const SiftStructRead *read, SiftPartitionEntry *entry, uint64 ver, uint64 part_gen, SiftPartTailView *tv)
{
	const RelFileLocator *loc = &ds->rel->rd_locator;
	PointTail  *tail = &ds->point_tail;
	const bool	cacheable = ver != 0 && ds->vis->snap->snapshot_type == SNAPSHOT_MVCC && !ds->vis->serializable &&
		sift_col_meta_read(ds->rel).manifest_version == ver;
	/* Sample before reading the tail so an overlapping append invalidates the cached view. */
	const uint64 appends = cacheable ? sift_part_appends(loc, (uint32) entry->part_id) : 0;

	if (cacheable && tail->manifest_ver == ver && tail->manifest_gen == entry->manifest_gen &&
		tail->part_id == entry->part_id && tail->appends == appends && tail->view.tail_blk == sift_partentry_disk_tail_blk(entry))
	{
		*tv = tail->view;
		return true;
	}
	if (!sift_part_tail_read_chain_at(read, entry, ver, part_gen, tv))
		return false;
	if (cacheable)
		*tail = (PointTail) {.manifest_ver = ver,.manifest_gen = entry->manifest_gen,.part_id = entry->part_id,.appends = appends,.view = *tv};
	return true;
}

bool
sift_col_delta_scan_point(SiftColDeltaScan *ds, const SiftPartitionEntry *entry, const SiftF2GranuleBuf *gb, uint64 manifest_ver, const SiftColDeltaGranMap **map)
{
	SiftStructRead read;
	SiftPartTailView tv;
	bool volatile current = true;

	*map = NULL;
	ds->cur = NULL;
	if (gb->pin == NULL || gb->pin->part_gen == 0)
		return true;
	SIFT_F2_GATE(SIFT_F2_GATE_CD_FETCH);
	sift_struct_read_begin(ds->rel, &read);
	PG_TRY();
	{
		SiftPartitionEntry now = *entry;

		current = point_tail_read(ds, &read, &now, manifest_ver, gb->pin->part_gen, &tv);
		if (current)
			*map = scan_granule(ds, &now, gb->pin, gb->granule_id, &tv, 0);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return current;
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
