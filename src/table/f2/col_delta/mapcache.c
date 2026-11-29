/*
 * table/f2/col_delta/mapcache.c - the map of the patches of a whole part, kept from one statement to the next (f2_col_delta.h).
 *
 * A part has a slot for the MVCC snapshots and one for the snapshots that take any row, which settle a writer as soon as it ends and would carry the slot past what the next MVCC snapshot
 * can use. A slot is made for the attributes of the first ask: the pages of the chain that patch none of them are not read, and the slot remembers the attributes of those pages. An ask whose attributes meet
 * them makes the slot over, for the attributes of both; every other ask is answered by the slot with one look at the newest page of the chain, and the slot reads the pages added since for its
 * attributes and those of the ask.
 *
 * A map is what a snapshot sees of the records of one part: it depends on the snapshot only through the writers whose fate the snapshot decides. A record whose writer finished before the
 * oldest transaction the snapshot can see (or, for a snapshot that takes any row, whose writer is not running or is the backend's own transaction, until that ends) is committed for every later snapshot or never visible to any, so a map
 * made of such records alone is the map of the next statement too, and a statement that appended records to the chain only adds them: pages are only ever added at the newest end of a
 * chain, and the page that grows is compared by what it held. The records the map covers and the pages it was read from are what the slot remembers; a chain that was folded or rewritten is made
 * of pages of other generations, and the slot goes. The slot covers the chain up to the first record whose writer the snapshot cannot settle yet (it is running, or newer than the snapshot):
 * that record and every one after it are the tail. A statement lays the tail patches its snapshot sees over the settled map, collecting only its requested granule for a point lookup.
 *
 * check-memory: allow-allocs a slot holds the block list of one chain and its last page, and the budget of core/cachebudget.h bounds the slots and the maps they keep
 */
#include "postgres.h"

#include "access/transam.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "storage/bufmgr.h"
#include "storage/procarray.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "core/cachebudget.h"
#include "core/dispatch.h"
#include "core/f2/col_delta_anchor.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/tbl.h"

#define MAP_SLOTS		128
#define ALL_ATTRS		(~UINT64CONST(0))

typedef struct MapSlot
{
	MemoryContext cx;			/* NULL: free; holds blks and head */
	RelFileLocator loc;
	Oid			relid;
	uint32		relhash;
	uint64		part_id;
	uint64		part_gen;
	bool		mvcc;			/* the slot of the MVCC snapshots, or of those that take any row: each settles its writers by its own rule */
	bool		own;			/* the map holds records of the backend's transaction, which its abort (or a subtransaction's, or a PREPARE) takes back */
	SiftColDeltaPartMap *map;	/* the slot's reference; NULL: the part has no patch the records show */
	SiftColDeltaWatch watch;	/* the pages of the chain the map covers, the newest as far as its copy says */
	SiftColDeltaAnchor anchor;	/* the chain the watch covers as the manifest named it */
	uint64		built_bloom;	/* the attributes the pages were chosen for; ALL_ATTRS: every page */
	uint64		skipped_bloom;	/* the attributes of the pages left out */
	TransactionId max_xmin;		/* the newest writer of a record the map covers */
	bool		has_xmin;
	bool		cut;			/* the watch ends at a record whose writer, cut_xmin, was not settled */
	TransactionId cut_xmin;
	uint64		appends;		/* the writes in place of the partition's newest page counted before the watch was taken or last found the page as it is */
	bool		counted;
	uint64		tick;
} MapSlot;

static MemoryContext mapcache_cx = NULL;
static MapSlot slots[MAP_SLOTS];

/* ---- which writers the cache can answer for ---- */

static bool
snapshot_supported(const SiftTblVis *vis)
{
	SnapshotType t = vis->snap->snapshot_type;

	return t == SNAPSHOT_MVCC || t == SNAPSHOT_ANY || t == SNAPSHOT_DIRTY;
}

/*
 * Whether the fate of the writer is settled for the snapshot and every later one: committed, or never visible. A snapshot that takes any row sees every record of the backend's own
 * transaction, and so does every later one of the backend until that transaction or one of its subtransactions ends without a commit, when the slots that took them go
 */
static bool
settled_xid(const SiftTblVis *vis, TransactionId xmin)
{
	if (vis->snap->snapshot_type == SNAPSHOT_MVCC)
		return TransactionIdPrecedes(xmin, vis->snap->xmin);
	return TransactionIdIsCurrentTransactionId(xmin) || !TransactionIdIsInProgress(xmin);
}

typedef struct Settled
{
	SiftTblVis *vis;
	TransactionId last;
	bool		last_settled;
	TransactionId newest;
	bool		any;
	TransactionId refused;		/* the writer of the record at the cut */
	bool		own;			/* a record of the backend's transaction is before the cut */
} Settled;

/* The writer of a record before the cut: settled for the snapshot */
static bool
settled_keep(void *ctx, TransactionId xmin)
{
	Settled    *s = ctx;

	if (!TransactionIdIsNormal(xmin))
		return true;
	if (xmin != s->last)
	{
		s->last = xmin;
		s->last_settled = settled_xid(s->vis, xmin);
	}
	if (!s->last_settled)
		s->refused = xmin;
	else if (!s->own && s->vis->snap->snapshot_type != SNAPSHOT_MVCC && TransactionIdIsCurrentTransactionId(xmin))
		s->own = true;
	return s->last_settled;
}

/* A record before the cut, as the snapshot sees it: the newest writer of the ones it sees is the one the slot will need a later snapshot to have settled */
static bool
settled_visible(void *ctx, TransactionId xmin, CommandId cid)
{
	Settled    *s = ctx;

	if (!sift_tbl_f2_delta_visible(s->vis, xmin, cid))
		return false;
	if (TransactionIdIsNormal(xmin) && (!s->any || TransactionIdFollows(xmin, s->newest)))
	{
		s->newest = xmin;
		s->any = true;
	}
	return true;
}

/* Whether the records the slot covers are settled for the snapshot too: a snapshot that is older than the newest of their writers would not see them all */
static bool
slot_settled_for(const MapSlot *s, const SiftTblVis *vis)
{
	return !s->has_xmin || vis->snap->snapshot_type != SNAPSHOT_MVCC || TransactionIdPrecedes(s->max_xmin, vis->snap->xmin);
}

/* ---- the slots ---- */

static void
slot_drop(MapSlot *s)
{
	sift_col_delta_part_map_unref(s->map);
	if (s->cx != NULL)
		MemoryContextDelete(s->cx);
	memset(s, 0, sizeof(*s));
}

static uint64
mapcache_oldest(void)
{
	uint64		oldest = UINT64_MAX;

	for (int i = 0; i < MAP_SLOTS; i++)
		if (slots[i].cx != NULL && !sift_cache_used_in_xact(slots[i].tick))
			oldest = Min(oldest, slots[i].tick);
	return oldest;
}

static bool
mapcache_evict_one(void)
{
	MapSlot    *lru = NULL;

	for (int i = 0; i < MAP_SLOTS; i++)
		if (slots[i].cx != NULL && !sift_cache_used_in_xact(slots[i].tick) && (lru == NULL || slots[i].tick < lru->tick))
			lru = &slots[i];
	if (lru == NULL)
		return false;
	slot_drop(lru);
	return true;
}

static void
mapcache_evict_all(void)
{
	for (int i = 0; i < MAP_SLOTS; i++)
		if (slots[i].cx != NULL && !sift_cache_used_in_xact(slots[i].tick))
			slot_drop(&slots[i]);
}

static const SiftCacheKind mapcache_kind = {"table_f2_col_delta_map_cache", mapcache_oldest, mapcache_evict_one, mapcache_evict_all};

/* The slots that took records of the backend's transaction: kept when it commits, dropped when it (or a subtransaction) aborts or is prepared, as their writers turn invisible */
static void
own_end(bool commit)
{
	for (int i = 0; i < MAP_SLOTS; i++)
		if (slots[i].own && !commit)
			slot_drop(&slots[i]);
		else
			slots[i].own = false;
}

static void
mapcache_xact_end(XactEvent event, void *arg pg_attribute_unused())
{
	if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_ABORT || event == XACT_EVENT_PARALLEL_COMMIT || event == XACT_EVENT_PARALLEL_ABORT || event == XACT_EVENT_PREPARE)
		own_end(event == XACT_EVENT_COMMIT);
}

static void
mapcache_subxact_end(SubXactEvent event, SubTransactionId mySubid pg_attribute_unused(), SubTransactionId parentSubid pg_attribute_unused(), void *arg pg_attribute_unused())
{
	if (event == SUBXACT_EVENT_ABORT_SUB)
		own_end(false);
}

static void
mapcache_invalidate(uint32 hashvalue)
{
	for (int i = 0; i < MAP_SLOTS; i++)
		if (slots[i].cx != NULL && sift_f2_inval_hits(slots[i].relhash, hashvalue))
			slot_drop(&slots[i]);
}

static void
mapcache_init(void)
{
	mapcache_cx = sift_cache_create_context("sift cache f2 column delta map slots");
	sift_cache_register(&mapcache_kind);
	sift_f2_invalidator_register(mapcache_invalidate);
	sift_xact_callback(mapcache_xact_end, NULL);
	sift_subxact_callback(mapcache_subxact_end, NULL);
}

static MapSlot *
slot_find(Relation rel, uint64 part_id, uint64 part_gen, bool mvcc)
{
	for (int i = 0; i < MAP_SLOTS; i++)
		if (slots[i].cx != NULL && slots[i].part_id == part_id && slots[i].part_gen == part_gen && slots[i].mvcc == mvcc && RelFileLocatorEquals(slots[i].loc, rel->rd_locator))
			return &slots[i];
	return NULL;
}

static MapSlot *
slot_open(Relation rel, uint64 part_id, uint64 part_gen, bool mvcc, uint64 want)
{
	MapSlot    *s = &slots[0];

	for (int i = 0; i < MAP_SLOTS; i++)
	{
		if (slots[i].cx == NULL)
		{
			s = &slots[i];
			break;
		}
		if (slots[i].tick < s->tick)
			s = &slots[i];
	}
	slot_drop(s);
	s->cx = sift_mem_allocset_create(mapcache_cx, "sift cache f2 column delta map slot");
	s->loc = rel->rd_locator;
	s->relid = RelationGetRelid(rel);
	s->relhash = sift_f2_rel_hash(rel);
	s->part_id = part_id;
	s->part_gen = part_gen;
	s->mvcc = mvcc;
	s->built_bloom = want;
	sift_col_delta_watch_init(&s->watch, s->cx);
	return s;
}

/* Whether the slot answers the snapshot on the chain of the anchor: it covers no page the chain lacks, and its records are settled for the snapshot */
static bool
slot_answers(const MapSlot *s, const SiftTblVis *vis, const SiftColDeltaAnchor *a)
{
	return s->watch.npages <= a->npages && slot_settled_for(s, vis);
}

/* Whether the watch of from covers the chain past that of s: the pages of s, and more pages or more records of the newest page of s */
static bool
watch_ahead(const SiftColDeltaWatch *from, const SiftColDeltaWatch *s)
{
	if (from->npages < s->npages || from->npages == 0 || (s->npages > 0 && memcmp(from->blks, s->blks, sizeof(BlockNumber) * s->npages) != 0))
		return false;
	return from->npages > s->npages || (from->head.gen == s->head.gen && from->head.used > s->head.used);
}

/*
 * A slot takes the place in the chain of the part's slot of the other kind of snapshot when that one covers more of it and answers this snapshot for the attributes both ask: the records an MVCC
 * snapshot settles are settled for one that takes any row, and the other way round while none is of the backend's transaction. The two share the map, and each lays what it gains over it
 */
static void
slot_catch_up(MapSlot *s, const MapSlot *from, const SiftTblVis *vis, const SiftColDeltaAnchor *a, uint64 want)
{
	if (from == NULL || from == s || (from->own && s->mvcc) || ((s->built_bloom | want) & ~from->built_bloom) != 0 || (want & from->skipped_bloom) != 0 || !watch_ahead(&from->watch, &s->watch) ||
		!slot_answers(from, vis, a))
		return;
	sift_col_delta_part_map_unref(s->map);
	s->map = sift_col_delta_part_map_ref(from->map);
	sift_col_delta_watch_copy(&s->watch, &from->watch);
	s->anchor = from->anchor;
	s->built_bloom = from->built_bloom;
	s->skipped_bloom = from->skipped_bloom;
	s->max_xmin = from->max_xmin;
	s->has_xmin = from->has_xmin;
	s->own = from->own;
	s->cut = from->cut;
	s->cut_xmin = from->cut_xmin;
	s->counted = false;
}

/* The slot made for the attributes of this ask too: over, with no map and no page seen, when it left out a page that patches one of them */
static void
slot_widen(MapSlot *s, uint64 want)
{
	if ((want & s->skipped_bloom) == 0)
	{
		s->built_bloom |= want;
		return;
	}
	sift_col_delta_part_map_unref(s->map);
	s->map = NULL;
	sift_col_delta_watch_reset(&s->watch);
	s->built_bloom |= want;
	s->skipped_bloom = 0;
	s->own = false;
	s->max_xmin = InvalidTransactionId;
	s->has_xmin = false;
	s->cut = false;
	s->counted = false;
}

/* ---- the chain the slot covers, and what it gained ---- */

/* What a read of the chain gained: the settled records before the cut, which the slot takes, and the tail from the cut on, which only the statement does */
typedef struct News
{
	Settled		st;
	SiftColDeltaCollector *c;
	SiftColDeltaCollector *tail;
	SiftColDeltaOps ops;
	SiftColDeltaOps tail_ops;
	uint64		part_gen;
	uint32		ngranules;
	uint32		granule;
	char	   *cut_page;		/* a copy of the page the cut is on; NULL: every record is settled */
	uint32		cut_used;
} News;

static bool
collect_news(void *arg, const char *page, uint32 from_used)
{
	News	   *n = arg;
	const char *why = NULL;
	uint32		used = SiftPageGetUsed(page);

	if (n->cut_page == NULL)
	{
		uint32		cut = sift_col_delta_page_cut(page, from_used, n->part_gen, settled_keep, &n->st);

		if (!sift_col_delta_collect_page(n->c, page, from_used, cut, n->part_gen, n->ngranules, PG_UINT32_MAX, &n->ops, &why))
			return false;
		if (cut == used)
			return true;
		n->cut_page = palloc(BLCKSZ);
		memcpy(n->cut_page, page, BLCKSZ);
		n->cut_used = from_used = cut;
	}
	return sift_col_delta_collect_page(n->tail, page, from_used, used, n->part_gen, n->ngranules, n->granule, &n->tail_ops, &why);
}

static void
slot_cover(MapSlot *s, const SiftColDeltaAnchor *a, const SiftColDeltaWatchRead *r, SiftColDeltaPartMap *map, const News *n)
{
	sift_col_delta_part_map_unref(s->map);
	s->map = map;
	if (n->cut_page != NULL)
		sift_col_delta_watch_cover(&s->watch, r, sift_col_delta_page_hdr(n->cut_page)->chain_pages, n->cut_page, n->cut_used);
	else
		sift_col_delta_watch_set(&s->watch, a, r);
	s->anchor = *a;
	s->skipped_bloom |= r->skipped_bloom;
	if (n->st.any && (!s->has_xmin || TransactionIdFollows(n->st.newest, s->max_xmin)))
		s->max_xmin = n->st.newest;
	s->has_xmin |= n->st.any;
	s->own |= n->st.own;
	s->cut = n->cut_page != NULL;
	s->cut_xmin = n->st.refused;
}

/* The map with the collected records over it, in a context of its own that the cache adopts; the map itself when there are none. base_goes: the caller gives base up for it */
static SiftColDeltaPartMap *
map_with(SiftColDeltaPartMap *base, bool base_goes, SiftColDeltaCollector *c, uint64 part_gen, uint32 ngranules)
{
	MemoryContext map_cx;
	MemoryContext old;
	SiftColDeltaPartMap *map;

	if (sift_col_delta_collected(c) == 0)
		return sift_col_delta_part_map_ref(base);
	map_cx = sift_col_delta_part_map_context(CurrentMemoryContext);
	old = MemoryContextSwitchTo(map_cx);
	map = sift_col_delta_part_map_merge(base, base_goes, c, part_gen, ngranules);
	MemoryContextSwitchTo(old);
	return sift_col_delta_part_map_share(map_cx, map);
}

/* The slot made to cover the chain of the anchor up to its cut, its map the old one with the settled records over it; *map: what the snapshot sees, the tail over the slot's. False: the chain is not the
 * slot's with pages added */
static bool
slot_advance(Relation rel, const SiftPartitionEntry *entry, MapSlot *s, uint32 ngranules, uint32 granule, const SiftColDeltaAnchor *a, SiftTblVis *vis, SiftColDeltaPartMap **map)
{
	News		n = {.st = {.vis = vis},.c = sift_col_delta_collector_new(),.tail = sift_col_delta_collector_new(),.part_gen = s->part_gen,.ngranules = ngranules,.granule = granule};
	SiftColDeltaPrune prune = {.part_gen = s->part_gen,.attnum_bloom = s->built_bloom == ALL_ATTRS ? 0 : s->built_bloom | sift_cd_att_bit(SIFT_CD_ATT_TID_REMAP)};
	SiftColDeltaWatchRead r;
	bool		advanced;

	sift_col_delta_ops_make(&n.ops, &n.st, settled_visible);
	sift_col_delta_ops_init(&n.tail_ops, vis);
	advanced = sift_col_delta_watch_read(rel, entry, a, &s->watch, &prune, collect_news, &n, &r);
	if (advanced)
	{
		slot_cover(s, a, &r, map_with(s->map, true, n.c, s->part_gen, ngranules), &n);
		*map = map_with(s->map, false, n.tail, s->part_gen, ngranules);
		sift_col_delta_watch_release(&r);
	}
	if (n.cut_page != NULL)
		pfree(n.cut_page);
	sift_col_delta_collector_free(n.c);
	sift_col_delta_collector_free(n.tail);
	return advanced;
}

/* ---- the ask ---- */

typedef struct HeadStamp
{
	BlockNumber blk;
	uint64		gen;
	XLogRecPtr	lsn;
	uint32		used;
	uint32		crc;
} HeadStamp;

static HeadStamp
stamp_of(const char *page, BlockNumber blk)
{
	return (HeadStamp) {blk, SiftPageGetOpaque((Page) page)->gen, PageGetLSN((Page) page), SiftPageGetUsed((Page) page), *(const uint32 *) (SiftPageGetData((Page) page) + SIFT_PAGE_CRC_OFF)};
}

/* The newest page of the chain as the scan looked at it first: a scan asks for each part of a partition in turn, and its snapshot sees no record written after its first look. A
 * SERIALIZABLE one reads the page again: a record written since is a conflict out of the reader */
static SiftColDeltaLook *
look_of(SiftColDeltaLooks *looks, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *a, BlockNumber blk)
{
	for (int i = 0; i < SIFT_COL_DELTA_LOOKS; i++)
		if (looks->v[i].set && looks->v[i].part_id == entry->part_id && looks->v[i].blk == blk && memcmp(&looks->v[i].anchor, a, sizeof(*a)) == 0)
			return &looks->v[i];
	return NULL;
}

/* The stamp of the newest page: the one the statement saw of it, else read now (*read) */
static HeadStamp
head_now(Relation rel, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *a, const SiftTblVis *vis, SiftColDeltaLooks *looks, BlockNumber blk, bool *read)
{
	bool		scoped = looks != NULL && vis->snap->snapshot_type == SNAPSHOT_MVCC && !vis->serializable;
	SiftColDeltaLook *l = scoped ? look_of(looks, entry, a, blk) : NULL;
	Buffer		buf;
	HeadStamp	st;

	*read = l == NULL;
	if (l != NULL)
		return (HeadStamp) {l->blk, l->gen, l->lsn, l->used, l->crc};
	buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
	st = stamp_of(BufferGetPage(buf), blk);
	UnlockReleaseBuffer(buf);
	if (scoped)
	{
		looks->v[looks->next] = (SiftColDeltaLook) {.set = true,.part_id = entry->part_id,.anchor = *a,.blk = blk,.gen = st.gen,.lsn = st.lsn,.used = st.used,.crc = st.crc};
		looks->next = (looks->next + 1) % SIFT_COL_DELTA_LOOKS;
	}
	return st;
}

/*
 * The newest page of the chain is the one the slot saw, with the records it held and no more: with the same anchor, the chain is the slot's. A slot that covers the whole chain knows it
 * without reading the page while no write in place of the newest page was counted since (appends, taken before any page of the ask was read). Only a read of the page vouches for the
 * count: the stamp a statement kept of the page is as old as that statement
 */
static bool
chain_unchanged(Relation rel, const SiftPartitionEntry *entry, MapSlot *s, const SiftColDeltaAnchor *a, const SiftTblVis *vis, SiftColDeltaLooks *looks, uint64 appends)
{
	HeadStamp	seen,
				now;
	bool		read;

	if (s->watch.npages == 0 || memcmp(&s->anchor, a, sizeof(*a)) != 0)
		return false;
	if (s->counted && !s->cut && s->appends == appends)
		return true;
	seen = (HeadStamp) {s->watch.blks[s->watch.npages - 1], s->watch.head.gen, s->watch.head.lsn, s->watch.head.used, s->watch.head.crc};
	now = head_now(rel, entry, a, vis, looks, seen.blk, &read);
	if (seen.gen != now.gen || seen.lsn != now.lsn || seen.used != now.used || seen.crc != now.crc)
		return false;
	if (read)
	{
		s->appends = appends;
		s->counted = true;
	}
	return true;
}

bool
sift_col_delta_mapcache_get(Relation rel, const SiftPartitionEntry *entry, uint64 part_gen, uint32 ngranules, uint32 granule, SiftTblVis *vis, uint64 attnum_bloom, SiftColDeltaLooks *looks, SiftColDeltaPartMap **map,
							bool *settled)
{
	SiftColDeltaAnchor a;
	MapSlot    *s;
	uint64		want = attnum_bloom == 0 ? ALL_ATTRS : attnum_bloom;
	bool		mvcc = vis->snap->snapshot_type == SNAPSHOT_MVCC;
	uint64		appends;
	bool		hit;
	bool		advanced = true;

	if ((entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 || RecoveryInProgress() || !snapshot_supported(vis))
		return false;
	appends = sift_part_appends(&rel->rd_locator, (uint32) entry->part_id);
	a = sift_manifest_read_col_delta(rel, entry);
	if (!sift_col_delta_anchor_sane(&a))
		return false;
	if (mapcache_cx == NULL)
		mapcache_init();
	s = slot_find(rel, entry->part_id, part_gen, mvcc);
	if (s != NULL && s->watch.npages > a.npages)
	{
		slot_drop(s);
		return false;
	}
	if (s != NULL && !slot_settled_for(s, vis))
		return false;
	if (s != NULL)
		slot_widen(s, want);
	if (s == NULL)
		s = slot_open(rel, entry->part_id, part_gen, mvcc, want);
	slot_catch_up(s, slot_find(rel, entry->part_id, part_gen, !mvcc), vis, &a, want);
	hit = chain_unchanged(rel, entry, s, &a, vis, looks, appends);
	if (hit)
		*map = sift_col_delta_part_map_ref(s->map);
	else
		advanced = slot_advance(rel, entry, s, ngranules, granule, &a, vis, map);
	if (!advanced && s->watch.npages > 0)
	{
		want = s->built_bloom;
		slot_drop(s);
		s = slot_open(rel, entry->part_id, part_gen, mvcc, want);
		advanced = slot_advance(rel, entry, s, ngranules, granule, &a, vis, map);
	}
	if (!advanced)
	{
		slot_drop(s);
		return false;
	}
	if (!hit)
	{
		s->appends = appends;
		s->counted = true;
	}
	s->tick = sift_cache_tick();
	*settled = !s->cut;
	if ((s->map != NULL && s->map->bytes > (Size) sift_backend_cache_kb * 1024 / 2) || !sift_cache_commit())
		slot_drop(s);
	return true;
}
