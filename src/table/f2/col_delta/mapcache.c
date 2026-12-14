/*
 * table/f2/col_delta/mapcache.c - column delta maps kept from one statement to the next.
 *
 * A part has a slot for the MVCC snapshots and one for the snapshots that take any row, which settle a writer as soon as it ends and would carry the slot past what the next MVCC snapshot
 * can use. A slot is made for the attributes of the first ask: the pages of the chain that patch none of them are not read, and the slot remembers the attributes of those pages. An ask whose attributes meet
 * them makes the slot over, for the attributes of both. The slot checks the partition's append count and reads the pages it gained for its attributes and those of the ask.
 *
 * An MVCC map settles writers before xmin and keeps the IDs of newer committed writers that its snapshot sees. To reuse the map, the next snapshot must see those writers too.
 * A snapshot that takes any row settles finished writers and the backend's own transaction. Only the newest page can grow in place. A fold or rewrite replaces pages with other generations.
 * A slot covers the chain up to the first writer the snapshot cannot settle or whose ID exceeds the cache budget. The statement lays the visible tail patches over the settled map,
 * collecting only its requested granule for a point lookup.
 *
 * check-memory: allow-allocs the budget of core/cachebudget.h bounds the slots and the maps they keep
 */
#include "postgres.h"

#include "access/transam.h"
#include "access/xact.h"
#include "storage/procarray.h"
#include "lib/ilist.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "core/cachebudget.h"
#include "core/dispatch.h"
#include "core/f2/col_delta_anchor.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/xid_cache.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/tbl.h"

#define ALL_ATTRS		(~UINT64CONST(0))

typedef struct MapWriter
{
	TransactionId xid;
	slist_node	node;
} MapWriter;

typedef struct MapWriters
{
	TransactionId settled_through;
	TransactionId min_recent;
	TransactionId max_recent;
	HTAB	   *recent;
	slist_head	list;
	MemoryContext cx;
} MapWriters;

typedef struct MapKey
{
	uint64		part_id;
	uint64		part_gen;
	RelFileLocator loc;
	uint32		granule;
	uint32		mvcc;
	uint32		pad;
} MapKey;

typedef struct PartMapEntry
{
	uint64		part_gen;
	SiftColDeltaPartMap *map;
	slist_node	node;
} PartMapEntry;

typedef struct MapSlot
{
	MapKey		key;
	dlist_node	lru;
	dlist_node	own_node;
	uint32		relhash;
	bool		own;			/* the map holds records of the backend's transaction, which its abort (or a subtransaction's, or a PREPARE) takes back */
	SiftColDeltaPartMap *map;	/* single-part_gen slot's reference; NULL when shared across part_gens (key.part_gen == 0) */
	HTAB	   *part_maps;		/* shared slot (key.part_gen == 0): per-part_gen settled maps */
	slist_head	part_maps_list;
	MemoryContext pm_cx;
	Size		part_maps_bytes;
	SiftColDeltaWatch watch;	/* the pages of the chain the map covers, the newest as far as its copy says */
	uint64		built_bloom;	/* the attributes the pages were chosen for; ALL_ATTRS: every page */
	uint64		skipped_bloom;	/* the attributes of the pages left out */
	MapWriters	writers;
	bool		cut;			/* the watch ends at a writer the snapshot could not settle */
	uint64		appends;		/* the writes in place of the partition's newest page counted before the watch read it */
	BlockNumber tail_blk;
	uint64		tail_seq;
	bool		counted;
	bool		building;		/* the rebuild is using the slot: a nested reservation must not evict it, and its map stays the sole reference so its own layers can merge */
	bool		doomed;			/* an invalidation or an abort asked to drop the slot during that rebuild */
	SiftLruHold hold;
} MapSlot;

static HTAB *slots;
static SiftPinLru eviction;
static dlist_head slot_lru = DLIST_STATIC_INIT(slot_lru);
static dlist_head own_slots = DLIST_STATIC_INIT(own_slots);

/* ---- which writers the cache can answer for ---- */

/* A serializable reader learns of every writer of a patch it cannot see from the chain itself, which a settled map has folded away */
static bool
snapshot_supported(const SiftTblVis *vis)
{
	SnapshotType t = vis->snap->snapshot_type;

	return !vis->serializable && (t == SNAPSHOT_MVCC || t == SNAPSHOT_ANY || t == SNAPSHOT_DIRTY);
}

#define ADDED_INLINE	16

typedef struct Settled
{
	SiftTblVis *vis;
	const MapWriters *base;
	MapWriters	added;
	TransactionId added_inline[ADDED_INLINE];
	int			nadded_inline;
	TransactionId settled_through;
	TransactionId last;
	bool		last_settled;
	bool		own;
} Settled;

static inline void xid_advance_max(TransactionId *dst, TransactionId xid) { if (!TransactionIdIsValid(*dst) || TransactionIdFollows(xid, *dst)) *dst = xid; }
static inline void xid_advance_min(TransactionId *dst, TransactionId xid) { if (!TransactionIdIsValid(*dst) || TransactionIdPrecedes(xid, *dst)) *dst = xid; }

static void
writers_clear_recent(MapWriters *w)
{
	if (w->cx != NULL)
		sift_cache_delete_context(w->cx);
	w->recent = NULL, w->cx = NULL, w->list.head.next = NULL;
	w->min_recent = w->max_recent = InvalidTransactionId;
}

static void writers_clear(MapWriters *w) { writers_clear_recent(w); w->settled_through = InvalidTransactionId; }

static void
writers_add(MapWriters *w, TransactionId xid, bool adopt)
{
	MapWriter  *writer;
	bool		found;

	if (w->recent == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(xid),.entrysize = sizeof(MapWriter),
			.hcxt = w->cx = adopt ? sift_cache_create_context("sift cache f2 column delta map writers") :
				sift_cache_create_context_in(CurrentMemoryContext, "sift cache f2 column delta map writers")};

		w->recent = hash_create("sift cache f2 column delta map writers", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	writer = hash_search(w->recent, &xid, HASH_ENTER, &found);
	if (!found)
	{
		slist_push_head(&w->list, &writer->node);
		xid_advance_min(&w->min_recent, xid);
		xid_advance_max(&w->max_recent, xid);
	}
}

static void
writers_prune(MapWriters *w, TransactionId xmin)
{
	slist_mutable_iter it;
	TransactionId min_xid = InvalidTransactionId,
				max_xid = InvalidTransactionId;

	if (!TransactionIdIsValid(w->max_recent) || !TransactionIdPrecedes(w->min_recent, xmin))
		return;
	if (TransactionIdPrecedes(w->max_recent, xmin))
	{
		xid_advance_max(&w->settled_through, w->max_recent);
		writers_clear_recent(w);
		return;
	}
	slist_foreach_modify(it, &w->list)
	{
		TransactionId xid = slist_container(MapWriter, node, it.cur)->xid;

		if (TransactionIdPrecedes(xid, xmin))
		{
			xid_advance_max(&w->settled_through, xid);
			slist_delete_current(&it);
			hash_search(w->recent, &xid, HASH_REMOVE, NULL);
		}
		else
		{
			xid_advance_min(&min_xid, xid);
			xid_advance_max(&max_xid, xid);
		}
	}
	if (!TransactionIdIsValid(max_xid))
		writers_clear_recent(w);
	else
		w->min_recent = min_xid, w->max_recent = max_xid;
}

static void
writers_merge(MapWriters *dst, Settled *st, bool mvcc, TransactionId xmin)
{
	bool		grew = false;

	if (TransactionIdIsValid(st->settled_through))
		xid_advance_max(&dst->settled_through, st->settled_through);
	if (dst->recent == NULL && st->added.recent != NULL)
	{
		*dst = (MapWriters) {.settled_through = dst->settled_through,.min_recent = st->added.min_recent,
			.max_recent = st->added.max_recent,.recent = st->added.recent,.list = st->added.list,.cx = st->added.cx};
		sift_cache_adopt(dst->cx);
		st->added = (MapWriters) {0};
	}
	else if (st->added.recent != NULL)
	{
		slist_iter	it;

		slist_foreach(it, &st->added.list)
			writers_add(dst, slist_container(MapWriter, node, it.cur)->xid, true);
		writers_clear(&st->added);
		grew = true;
	}
	else if (st->nadded_inline > 0)
	{
		for (int i = 0; i < st->nadded_inline; i++)
			writers_add(dst, st->added_inline[i], true);
		st->nadded_inline = 0;
		grew = true;
	}
	if (grew && dst->cx != NULL)
		sift_cache_resync_context(dst->cx);
	if (mvcc)
		writers_prune(dst, xmin);
}

static bool
settled_xid(Settled *s, TransactionId xid)
{
	SiftTblVis *vis = s->vis;
	Size		used;

	if (vis->snap->snapshot_type != SNAPSHOT_MVCC)
		return TransactionIdIsCurrentTransactionId(xid) || !TransactionIdIsInProgress(xid);
	if (TransactionIdPrecedes(xid, vis->snap->xmin))
		return true;
	if (sift_xid_cache_status(&vis->xc, xid) != SIFT_XSTAT_COMMITTED)
		return TransactionIdDidAbort(xid);
	if ((s->base->recent != NULL && hash_search(s->base->recent, &xid, HASH_FIND, NULL) != NULL) ||
		(s->added.recent != NULL && hash_search(s->added.recent, &xid, HASH_FIND, NULL) != NULL))
		return true;
	for (int i = 0; i < s->nadded_inline; i++)
		if (s->added_inline[i] == xid)
			return true;
	used = (s->base->cx != NULL ? MemoryContextMemAllocated(s->base->cx, true) : 0) +
		(s->added.cx != NULL ? MemoryContextMemAllocated(s->added.cx, true) : 0);
	if (sift_cache_scan_bytes() == 0 || used >= sift_cache_scan_bytes())
		return false;
	if (s->added.recent == NULL && s->nadded_inline < ADDED_INLINE)
	{
		s->added_inline[s->nadded_inline++] = xid;
		return true;
	}
	for (int i = 0; i < s->nadded_inline; i++)
		writers_add(&s->added, s->added_inline[i], false);
	s->nadded_inline = 0;
	writers_add(&s->added, xid, false);
	return true;
}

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
		s->last_settled = settled_xid(s, xmin);
	}
	if (s->last_settled && !s->own && s->vis->snap->snapshot_type != SNAPSHOT_MVCC && TransactionIdIsCurrentTransactionId(xmin))
		s->own = true;
	return s->last_settled;
}

static bool
settled_visible(void *ctx, TransactionId xmin, CommandId cid)
{
	Settled    *s = ctx;
	Snapshot	snap = s->vis->snap;

	if (!sift_tbl_f2_delta_visible(s->vis, xmin, cid))
		return false;
	if (TransactionIdIsNormal(xmin) && (snap->snapshot_type != SNAPSHOT_MVCC || TransactionIdPrecedes(xmin, snap->xmin)))
		xid_advance_max(&s->settled_through, xmin);
	return true;
}

static bool
slot_settled_for(const MapSlot *s, const SiftTblVis *vis)
{
	Snapshot	snap = vis->snap;
	const MapWriters *w = &s->writers;
	slist_head	list;
	slist_iter	it;

	if (snap->snapshot_type != SNAPSHOT_MVCC)
		return true;
	if (TransactionIdIsValid(w->settled_through) && !TransactionIdPrecedes(w->settled_through, snap->xmin))
		return false;
	if (!TransactionIdIsValid(w->max_recent) || TransactionIdPrecedes(w->max_recent, snap->xmin))
		return true;
	if (!TransactionIdPrecedes(w->max_recent, snap->xmax))
		return false;
	if (!snap->suboverflowed)
	{
		for (uint32 i = 0; i < snap->xcnt; i++)
			if (hash_search(w->recent, &snap->xip[i], HASH_FIND, NULL) != NULL)
				return false;
		for (int32 i = 0; i < snap->subxcnt; i++)
			if (hash_search(w->recent, &snap->subxip[i], HASH_FIND, NULL) != NULL)
				return false;
		return true;
	}
	list = w->list;
	slist_foreach(it, &list)
		if (XidInMVCCSnapshot(slist_container(MapWriter, node, it.cur)->xid, snap))
			return false;
	return true;
}

/* ---- the slots ---- */

static void
slot_own(MapSlot *s, bool own)
{
	if (s->own == own)
		return;
	if (own)
		dlist_push_tail(&own_slots, &s->own_node);
	else
		dlist_delete(&s->own_node);
	s->own = own;
}

static SiftColDeltaPartMap *
slot_part_map_get(const MapSlot *s, uint64 part_gen)
{
	PartMapEntry *e;

	if (s->key.part_gen != 0)
		return s->map;
	e = s->part_maps != NULL ? hash_search(s->part_maps, &part_gen, HASH_FIND, NULL) : NULL;
	return e != NULL ? e->map : NULL;
}

static void
slot_detach(MapSlot *s, SiftColDeltaPartMap *map)
{
	if (map == NULL)
		return;
	map->owners[s->key.mvcc] = NULL;
	if (map->refcnt > 1)
		sift_lru_release(&s->hold);
	sift_col_delta_part_map_unref(map);
}

static void
slot_attach(MapSlot *s, SiftColDeltaPartMap *map)
{
	if (map == NULL)
		return;
	map->owners[s->key.mvcc] = &s->hold;
	if (map->refcnt > 1)
		sift_lru_hold(&s->hold);
}

static void
slot_part_map_set(MapSlot *s, uint64 part_gen, SiftColDeltaPartMap *map)
{
	PartMapEntry *e;
	bool		found;

	if (s->key.part_gen != 0)
	{
		slot_detach(s, s->map);
		slot_attach(s, map);
		s->map = map;
		return;
	}
	if (s->part_maps == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(part_gen),.entrysize = sizeof(PartMapEntry),
			.hcxt = s->pm_cx = sift_cache_create_context("sift cache f2 column delta part map index")};

		s->part_maps = hash_create("sift cache f2 column delta part map index", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	e = hash_search(s->part_maps, &part_gen, HASH_ENTER, &found);
	if (!found)
	{
		e->map = NULL;
		slist_push_head(&s->part_maps_list, &e->node);
		sift_cache_resync_context(s->pm_cx);
	}
	if (e->map != NULL)
	{
		s->part_maps_bytes -= e->map->bytes;
		slot_detach(s, e->map);
	}
	slot_attach(s, map);
	e->map = map;
	if (map != NULL)
		s->part_maps_bytes += map->bytes;
}

static void
slot_clear_maps(MapSlot *s)
{
	slot_detach(s, s->map);
	s->map = NULL;
	if (s->part_maps != NULL)
	{
		slist_iter	it;

		slist_foreach(it, &s->part_maps_list)
			slot_detach(s, slist_container(PartMapEntry, node, it.cur)->map);
		sift_cache_delete_context(s->pm_cx);
		s->part_maps = NULL, s->pm_cx = NULL, s->part_maps_list.head.next = NULL, s->part_maps_bytes = 0;
	}
}

static Size slot_map_bytes(const MapSlot *s) { return s->key.part_gen == 0 ? s->part_maps_bytes : (s->map != NULL ? s->map->bytes : 0); }
static bool slot_is_point(const MapSlot *s) { return !s->key.mvcc && s->key.granule != PG_UINT32_MAX; }

static void
slot_drop(MapSlot *s)
{
	MapKey		key = s->key;

	slot_clear_maps(s);
	writers_clear(&s->writers);
	slot_own(s, false);
	dlist_delete(&s->hold.node);
	dlist_delete(&s->lru);
	hash_search(slots, &key, HASH_REMOVE, NULL);
}

/* The slot is dropped, or marked when the rebuild still uses it */
static void slot_retire(MapSlot *s) { if (s->building) s->doomed = true; else slot_drop(s); }

static MapSlot *
oldest_evictable(void)
{
	return sift_lru_first(&eviction, MapSlot, hold.node);
}

static uint64 mapcache_oldest(void *ctx pg_attribute_unused()) { const MapSlot *s = oldest_evictable(); return s == NULL ? UINT64_MAX : s->hold.tick; }

static void
slot_cap_evict(const MapSlot *keep, bool point_only, Size cap)
{
	Size		total = 0;
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &slot_lru)
	{
		MapSlot    *s = dlist_container(MapSlot, lru, it.cur);

		if (!point_only || slot_is_point(s))
			total += slot_map_bytes(s);
	}
	dlist_foreach_modify(it, &slot_lru)
	{
		MapSlot    *s = dlist_container(MapSlot, lru, it.cur);

		if (total <= cap)
			break;
		if (s == keep || s->hold.refs != 0 || (point_only && !slot_is_point(s)))
			continue;
		total -= slot_map_bytes(s);
		slot_drop(s);
	}
}

static bool
mapcache_evict_one(void *ctx pg_attribute_unused())
{
	MapSlot    *s = oldest_evictable();

	if (s == NULL)
		return false;
	slot_drop(s);
	return true;
}

static void mapcache_evict_all(void *ctx pg_attribute_unused()) { dlist_mutable_iter it; dlist_foreach_modify(it, &slot_lru) slot_retire(dlist_container(MapSlot, lru, it.cur)); }

static const SiftCacheKind mapcache_kind = {"table_f2_col_delta_map_cache", mapcache_oldest, mapcache_evict_one, mapcache_evict_all};

static void
own_end(bool commit)
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &own_slots)
	{
		MapSlot    *s = dlist_container(MapSlot, own_node, it.cur);

		if (commit)
			slot_own(s, false);
		else
			slot_retire(s);
	}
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
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &slot_lru)
	{
		MapSlot    *s = dlist_container(MapSlot, lru, it.cur);

		if (sift_f2_inval_hits(s->relhash, hashvalue))
			slot_retire(s);
	}
}

static void
mapcache_init(void)
{
	HASHCTL		ctl = {.keysize = sizeof(MapKey),.entrysize = sizeof(MapSlot),
		.hcxt = sift_cache_create_context("sift cache f2 column delta maps")};

	slots = hash_create("sift cache f2 column delta maps", 32, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	sift_cache_register(&mapcache_kind);
	sift_f2_invalidator_register(mapcache_invalidate);
	sift_xact_callback(mapcache_xact_end, NULL);
	sift_subxact_callback(mapcache_subxact_end, NULL);
}

static MapSlot *slot_find(const MapKey *key) { return hash_search(slots, key, HASH_FIND, NULL); }

static MapSlot *
slot_open(Relation rel, const MapKey *key, uint64 want)
{
	MapSlot    *s = hash_search(slots, key, HASH_ENTER, NULL);

	*s = (MapSlot) {.key = *key,.relhash = sift_f2_rel_hash(rel),.built_bloom = want};
	s->hold.queue = &eviction;
	sift_lru_add(&eviction, &s->hold.node, false);
	dlist_push_tail(&slot_lru, &s->lru);
	return s;
}

/* Whether the slot answers the snapshot on the chain of the anchor: it covers no page the chain lacks, and its records are settled for the snapshot */
static bool
slot_answers(const MapSlot *s, const SiftTblVis *vis, const SiftColDeltaAnchor *a)
{
	return s->watch.npages <= a->npages && slot_settled_for(s, vis);
}

/* A longer watch is checked against the current chain before its map is used. */
static bool
watch_ahead(const SiftColDeltaWatch *from, const SiftColDeltaWatch *s)
{
	return from->npages > s->npages || (from->npages == s->npages && from->blk == s->blk && from->head.gen == s->head.gen && from->head.used > s->head.used);
}

/*
 * A slot takes the place in the chain of the part's slot of the other kind of snapshot when that one covers more of it and answers this snapshot for the attributes both ask: the records an MVCC
 * snapshot settles are settled for one that takes any row, and the other way round while none is of the backend's transaction. The two share the map, and each lays what it gains over it
 */
static void
slot_catch_up(MapSlot *s, const MapSlot *from, const SiftTblVis *vis, const SiftColDeltaAnchor *a, uint64 want)
{
	if (from == NULL || (from->own && s->key.mvcc) || ((s->built_bloom | want) & ~from->built_bloom) != 0 || (want & from->skipped_bloom) != 0 || !watch_ahead(&from->watch, &s->watch) ||
		!slot_answers(from, vis, a))
		return;
	slot_clear_maps(s);
	if (s->key.part_gen != 0)
		slot_part_map_set(s, s->key.part_gen, sift_col_delta_part_map_ref(from->map));
	else
	{
		slist_head	list = from->part_maps_list;
		slist_iter	it;

		slist_foreach(it, &list)
		{
			const PartMapEntry *e = slist_container(PartMapEntry, node, it.cur);

			if (e->map != NULL)
				slot_part_map_set(s, e->part_gen, sift_col_delta_part_map_ref(e->map));
		}
	}
	s->watch = from->watch, s->built_bloom = from->built_bloom, s->skipped_bloom = from->skipped_bloom;
	writers_clear(&s->writers);
	s->writers.settled_through = from->writers.settled_through;
	if (TransactionIdIsValid(from->writers.max_recent))
		xid_advance_max(&s->writers.settled_through, from->writers.max_recent);
	slot_own(s, from->own);
	s->cut = from->cut, s->appends = from->appends, s->counted = from->counted;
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
	slot_clear_maps(s);
	sift_col_delta_watch_reset(&s->watch);
	s->built_bloom |= want, s->skipped_bloom = 0;
	slot_own(s, false);
	writers_clear(&s->writers);
	s->cut = false, s->counted = false;
}

/* ---- the chain the slot covers, and what it gained ---- */

#define GENS_INLINE		16

typedef struct GenCollect
{
	uint64		part_gen;
	SiftColDeltaCollector *c;
	uint32		max_granule;
} GenCollect;

/* What a read of the chain gained: the settled records before the cut, which the slot takes, and the tail from the cut on, which only the statement does */
typedef struct News
{
	Settled		st;
	SiftColDeltaCollector *c;
	GenCollect	gens_inline[GENS_INLINE];
	GenCollect *gens;
	int			ngens;
	int			gens_cap;
	int			last_gc;
	SiftColDeltaCollector *tail;
	SiftColDeltaOps ops;
	SiftColDeltaOps tail_ops;
	uint64		slot_part_gen;
	uint64		req_part_gen;
	uint32		req_ngranules;
	uint32		granule;
	uint32		settled_granule;
	char	   *cut_page;		/* a copy of the page the cut is on; NULL: every record is settled */
	BlockNumber cut_blk;
	uint32		cut_used;
} News;

static SiftColDeltaCollector *
news_for_gen(void *ctx, uint64 part_gen, uint32 granule_id)
{
	News	   *n = ctx;
	int			idx = n->last_gc;

	if (idx < 0 || idx >= n->ngens || n->gens[idx].part_gen != part_gen)
	{
		idx = -1;
		for (int i = 0; i < n->ngens; i++)
			if (n->gens[i].part_gen == part_gen)
			{
				idx = i;
				break;
			}
		if (idx < 0)
		{
			if (n->ngens == n->gens_cap)
			{
				int			new_cap = Min(n->gens_cap * 2, (int) (MaxAllocSize / sizeof(GenCollect)));
				Size		bytes = sizeof(GenCollect) * new_cap;

				if (new_cap <= n->ngens)
					ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
									errmsg("too many part generations in one column delta chain"),
									errdetail("One allocation holds at most %d part generations.", new_cap)));
				n->gens = n->gens == n->gens_inline ?
					memcpy(palloc(bytes), n->gens_inline, sizeof(n->gens_inline)) : repalloc(n->gens, bytes);
				n->gens_cap = new_cap;
			}
			idx = n->ngens;
			n->gens[idx] = (GenCollect) {.part_gen = part_gen,.c = sift_col_delta_collector_new(),.max_granule = granule_id};
			n->ngens++;
		}
		n->last_gc = idx;
	}
	if (granule_id > n->gens[idx].max_granule)
		n->gens[idx].max_granule = granule_id;
	return n->gens[idx].c;
}

static void
news_free_gens(News *n)
{
	for (int i = 0; i < n->ngens; i++)
		if (n->gens[i].c != NULL)
			sift_col_delta_collector_free(n->gens[i].c);
	if (n->gens != NULL && n->gens != n->gens_inline)
		pfree(n->gens);
	n->gens = NULL, n->ngens = 0;
}

static bool
collect_news(void *arg, BlockNumber blk, const char *page, uint32 from_used)
{
	News	   *n = arg;
	const char *why = NULL;
	uint32		used = SiftPageGetUsed(page);

	if (n->cut_page == NULL)
	{
		uint32		cut = sift_col_delta_page_cut(page, from_used, n->slot_part_gen, settled_keep, &n->st);

		if (n->slot_part_gen == 0)
			sift_col_delta_collect_page_by_gen(page, from_used, cut, &n->ops, news_for_gen, n);
		else if (!sift_col_delta_collect_page(n->c, page, from_used, cut, n->slot_part_gen, n->req_ngranules, n->settled_granule, &n->ops, &why))
			return false;
		if (cut == used)
			return true;
		n->cut_page = memcpy(palloc(BLCKSZ), page, BLCKSZ);
		n->cut_blk = blk, n->cut_used = from_used = cut;
	}
	return sift_col_delta_collect_page(n->tail, page, from_used, used, n->req_part_gen, n->req_ngranules, n->granule, &n->tail_ops, &why);
}

static void
slot_cover(MapSlot *s, const SiftColDeltaAnchor *a, const SiftColDeltaWatchRead *r, News *n)
{
	if (n->cut_page != NULL)
		sift_col_delta_watch_cover(&s->watch, r, sift_col_delta_page_hdr(n->cut_page)->chain_pages, n->cut_blk, n->cut_page, n->cut_used);
	else
		sift_col_delta_watch_set(&s->watch, a, r);
	s->skipped_bloom |= r->skipped_bloom;
	writers_merge(&s->writers, &n->st, s->key.mvcc, n->st.vis->snap->xmin);
	slot_own(s, s->own || n->st.own);
	s->cut = n->cut_page != NULL;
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

static void
slot_merge_gen(MapSlot *s, const GenCollect *gc)
{
	SiftColDeltaPartMap *old = slot_part_map_get(s, gc->part_gen);
	uint32		ng = Max(old != NULL ? old->ngranules : 0, gc->max_granule + 1);
	SiftColDeltaPartMap *merged = map_with(old, old != NULL, gc->c, gc->part_gen, ng);

	slot_part_map_set(s, gc->part_gen, merged);
}

/* The slot made to cover the chain of the anchor up to its cut, its map the old one with the settled records over it; *map: what the snapshot sees, the tail over the slot's. False: the chain is not the
 * slot's with pages added */
static bool
slot_build(Relation rel, const SiftPartitionEntry *entry, MapSlot *s, uint64 req_part_gen, uint32 ngranules, uint32 granule, const SiftColDeltaAnchor *a,
			 const SiftPartTailView *view_tail, uint64 ver, SiftTblVis *vis, SiftColDeltaPartMap **map)
{
	News		n = {.st = {.vis = vis,.base = &s->writers,.settled_through = s->writers.settled_through},
		.c = s->key.part_gen != 0 ? sift_col_delta_collector_new() : NULL,.gens_cap = GENS_INLINE,.last_gc = -1,.tail = sift_col_delta_collector_new(),
		.slot_part_gen = s->key.part_gen,.req_part_gen = req_part_gen,.req_ngranules = ngranules,.granule = granule,.settled_granule = s->key.granule};
	SiftColDeltaPrune prune = {.part_gen = s->key.part_gen,.attnum_bloom = s->built_bloom == ALL_ATTRS ? 0 : s->built_bloom | sift_cd_att_bit(SIFT_CD_ATT_TID_REMAP),
		.by_granule = s->key.granule != PG_UINT32_MAX,.granule_lo = s->key.granule,.granule_hi = s->key.granule};
	SiftColDeltaWatchRead r;
	bool		advanced;

	n.gens = n.gens_inline;
	sift_col_delta_ops_make(&n.ops, &n.st, settled_visible);
	sift_col_delta_ops_init(&n.tail_ops, vis);
	if (view_tail != NULL && (ver == 0 || view_tail->cd_entries != NULL))
		advanced = sift_col_delta_watch_read(rel, entry, a, view_tail->cd_entries, ver, &s->watch, &prune, collect_news, &n, &r);
	else
		advanced = sift_col_delta_watch_read_safe(rel, entry, a, &s->watch, &prune, collect_news, &n, &r);
	if (advanced)
	{
		SiftColDeltaPartMap *base;

		if (s->key.part_gen != 0)
			slot_part_map_set(s, s->key.part_gen, map_with(s->map, s->map != NULL, n.c, s->key.part_gen, ngranules));
		else
			for (int i = 0; i < n.ngens; i++)
			{
				slot_merge_gen(s, &n.gens[i]);
				sift_col_delta_collector_free(n.gens[i].c);
				n.gens[i].c = NULL;
			}
		slot_cover(s, a, &r, &n);
		news_free_gens(&n);
		base = slot_part_map_get(s, req_part_gen);
		if (base != NULL && base->ngranules > ngranules)
			advanced = false;
		else
			*map = map_with(base, false, n.tail, req_part_gen, ngranules);
		sift_col_delta_watch_release(&r);
	}
	else
	{
		writers_clear(&n.st.added);
		news_free_gens(&n);
	}
	if (n.cut_page != NULL)
		pfree(n.cut_page);
	if (n.c != NULL)
		sift_col_delta_collector_free(n.c);
	sift_col_delta_collector_free(n.tail);
	return advanced;
}

/* Pins the slot across the rebuild. The reservation that caches a legacy anchor runs from the chain read and would otherwise evict this slot after its temporary reference is gone. */
static bool
slot_advance(Relation rel, const SiftPartitionEntry *entry, MapSlot *s, uint64 req_part_gen, uint32 ngranules, uint32 granule, const SiftColDeltaAnchor *a,
			 const SiftPartTailView *view_tail, uint64 ver, SiftTblVis *vis, SiftColDeltaPartMap **map)
{
	bool volatile advanced = false;

	sift_lru_hold(&s->hold);
	s->building = true;
	PG_TRY();
	{
		if (slot_map_bytes(s) > 0)
			(void) sift_cache_room(512 * 1024);
		advanced = slot_build(rel, entry, s, req_part_gen, ngranules, granule, a, view_tail, ver, vis, map);
		if (advanced && s->doomed)
		{
			sift_col_delta_part_map_unref(*map);
			advanced = false;
		}
	}
	PG_FINALLY();
	{
		s->building = false;
		sift_lru_release(&s->hold);
	}
	PG_END_TRY();
	return advanced;
}

/* ---- the ask ---- */

static bool
slot_hit(const MapSlot *s, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 appends)
{
	if (!s->counted || s->cut || s->appends != appends)
		return false;
	if (tail != NULL)
		return s->tail_blk == tail->tail_blk && s->tail_seq == tail->tail_seq && sift_col_delta_watch_matches(&s->watch, entry, &tail->col_delta);
	return s->tail_blk == sift_partentry_disk_tail_blk(entry) && s->watch.manifest_blk == entry->manifest_blk && s->watch.manifest_gen == entry->manifest_gen;
}

static void
slot_touch(MapSlot *s)
{
	s->hold.tick = sift_cache_tick();
	sift_lru_move(&eviction, &s->hold.node, s->hold.refs != 0);
	dlist_move_tail(&slot_lru, &s->lru);
}

static bool
slot_take_map(const MapSlot *s, uint64 part_gen, uint32 ngranules, SiftColDeltaPartMap **map)
{
	SiftColDeltaPartMap *pm = slot_part_map_get(s, part_gen);

	if (pm != NULL && pm->ngranules > ngranules)
		return false;
	*map = sift_col_delta_part_map_ref(pm);
	return true;
}

bool
sift_col_delta_mapcache_get(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *view_tail, uint64 ver, uint64 part_gen, uint32 ngranules, uint32 granule, uint32 scope,
							SiftTblVis *vis, uint64 attnum_bloom, SiftColDeltaPartMap **map, bool *settled)
{
	SiftPartTailView tv;
	SiftColDeltaAnchor a;
	MapSlot    *s;
	uint64		want = attnum_bloom == 0 ? ALL_ATTRS : attnum_bloom;
	bool		mvcc = vis->snap->snapshot_type == SNAPSHOT_MVCC;
	Size		shared_cap = sift_cache_limit_bytes() / 2;
	/* Whole-part MVCC slots share one partition-chain scan when it fits in half the cache budget; non-MVCC and oversized chains stay per-part_gen so part_gen_bloom prunes other parts. */
	bool		shared = scope == PG_UINT32_MAX && mvcc && (view_tail == NULL || (Size) view_tail->col_delta.npages * BLCKSZ <= shared_cap);
	MapKey		key = {.part_id = entry->part_id,.part_gen = shared ? 0 : part_gen,.loc = rel->rd_locator,.granule = scope,.mvcc = mvcc};
	MapKey		other = key;
	uint64		appends;
	bool		hit;
	bool		advanced = true;

	if ((view_tail == NULL && (entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0) || RecoveryInProgress() || !snapshot_supported(vis))
		return false;
	appends = sift_part_appends(&rel->rd_locator, (uint32) entry->part_id);
	s = slots != NULL ? slot_find(&key) : NULL;
	if ((view_tail != NULL || key.mvcc) && s != NULL && slot_hit(s, entry, view_tail, appends) &&
		(want & s->skipped_bloom) == 0 && slot_settled_for(s, vis))
	{
		if (!slot_take_map(s, part_gen, ngranules, map))
			return false;
		slot_widen(s, want);
		slot_touch(s);
		*settled = true;
		return true;
	}
	if (view_tail != NULL)
		tv = *view_tail;
	else
		sift_part_tail_read(rel, entry, &tv);
	a = tv.col_delta;
	if (!tv.has_col_delta || !sift_col_delta_anchor_sane(&a) || !sift_col_delta_anchor_has_chain(&a))
		return false;
	if (slots == NULL)
		mapcache_init();
	if (shared && (Size) a.npages * BLCKSZ > shared_cap)
	{
		if (s != NULL)
			slot_drop(s);
		key.part_gen = part_gen, other = key, s = slot_find(&key);
	}
	if (s != NULL && (s->watch.npages > a.npages || s->tail_blk != tv.tail_blk))
		slot_drop(s), s = NULL;
	if (s != NULL && !slot_settled_for(s, vis))
		return false;
	if (s != NULL)
		slot_widen(s, want);
	if (s == NULL)
	{
		if (!key.mvcc && key.granule != PG_UINT32_MAX)
			slot_cap_evict(NULL, true, shared_cap / 16);
		(void) sift_cache_room(512 * 1024);
		s = slot_open(rel, &key, want);
	}
	other.mvcc = !key.mvcc;
	slot_catch_up(s, slot_find(&other), vis, &a, want);
	hit = slot_hit(s, entry, &tv, appends);
	if (hit)
	{
		if (!slot_take_map(s, part_gen, ngranules, map))
			return false;
	}
	else
	{
		slot_touch(s);
		advanced = slot_advance(rel, entry, s, part_gen, ngranules, granule, &a, view_tail, ver, vis, map);
	}
	if (!advanced && s->watch.npages > 0)
	{
		want = s->built_bloom;
		slot_drop(s);
		s = slot_open(rel, &key, want);
		advanced = slot_advance(rel, entry, s, part_gen, ngranules, granule, &a, view_tail, ver, vis, map);
	}
	if (!advanced)
	{
		slot_drop(s);
		return false;
	}
	if (!hit)
		s->appends = appends, s->tail_blk = tv.tail_blk, s->tail_seq = tv.tail_seq, s->counted = true;
	slot_touch(s);
	*settled = !s->cut;
	if (slot_is_point(s))
		slot_cap_evict(s, true, shared_cap / 16);
	slot_cap_evict(s, false, shared_cap);
	if (slot_map_bytes(s) > shared_cap || !sift_cache_commit())
		slot_drop(s);
	return true;
}
