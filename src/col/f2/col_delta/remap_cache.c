/*
 * col/f2/col_delta/remap_cache.c - per-backend bounded cache of per-partition column delta TID remap maps.
 *
 * Each entry is keyed by (RelFileLocator, part_id) and validated by (manifest_gen, cd_appends) plus the visibility verdicts of any open concurrent writers seen during the build.
 * L0-only PartTail updates do not bump cd_appends, so autocommit UPDATEs on L0 rows skip PartTail and col_delta chain reads in O(1) via (new_tid_min, new_tid_max, new_tid_bloom).
 *
 * check-memory: allow-allocs the budget of core/cachebudget.h bounds the slots and the remap maps they keep
 */
#include "postgres.h"

#include "access/subtrans.h"
#include "access/transam.h"
#include "access/twophase.h"
#include "access/xact.h"
#include "lib/ilist.h"
#include "miscadmin.h"
#include "storage/procarray.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/col_delta/remap_cache.h"
#include "col/f2/store/store.h"
#include "core/cachebudget.h"
#include "core/dispatch.h"
#include "core/f2/manifest/walk.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/part_lock.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/tbl.h"

#define CD_REMAP_CACHE_MAX	64

typedef struct RemapWriters
{
	int			n;
	int			cap;
	TransactionId *xid;
	bool	   *visible;
	bool		untracked;		/* more writers came and went during the build than transactions can be open at once: the remaps are not kept */
	bool		own;			/* the remap map holds records of the current transaction, which abort / prepare / subxact abort withdraws */
	TransactionId last;
	bool		last_visible;
} RemapWriters;

typedef struct CdRemapKey
{
	RelFileLocator locator;
	uint32		pad;
	uint64		part_id;
} CdRemapKey;

StaticAssertDecl(sizeof(CdRemapKey) == sizeof(RelFileLocator) + sizeof(uint32) + sizeof(uint64),
				 "CdRemapKey must have no implicit padding");

typedef struct CdRemapSlot
{
	CdRemapKey	key;
	uint32		relhash;
	bool		own;
	bool		has_col_delta;
	uint64		manifest_gen;
	uint64		cd_appends;
	uint64		new_tid_min;
	uint64		new_tid_max;
	uint64		new_tid_bloom;
	MemoryContext cx;
	SiftCdRemapMap *remap;
	RemapWriters writers;
	Size		bytes;
	uint64		tick;
	dlist_node	lru_node;
	dlist_node	own_node;
} CdRemapSlot;

static struct
{
	HTAB	   *by_key;
	MemoryContext cx;
	dlist_head	lru;
	dlist_head	own_list;
} cd_remaps;

static inline uint64
tid_bloom_bits(uint64 tid)
{
	uint64		h = sift_fmix64(tid);

	return (UINT64CONST(1) << (h & 63)) | (UINT64CONST(1) << ((h >> 6) & 63));
}

static bool
committed_or_current(void *ctx pg_attribute_unused(), TransactionId xmin, CommandId cid pg_attribute_unused())
{
	return TransactionIdIsCurrentTransactionId(xmin) || TransactionIdDidCommit(xmin);
}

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

static bool
committed_or_current_noted(void *ctx, TransactionId xmin, CommandId cid)
{
	RemapWriters *w = ctx;
	TransactionId top;
	bool		top_visible;

	if (TransactionIdIsValid(w->last) && w->last == xmin)
		return w->last_visible;
	w->last = xmin;
	if (TransactionIdIsCurrentTransactionId(xmin))
	{
		w->own = true;
		w->last_visible = true;
		return true;
	}
	if (!TransactionIdIsInProgress(xmin))
	{
		w->last_visible = TransactionIdDidCommit(xmin);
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

static void
cd_remap_drop(CdRemapSlot *slot)
{
	CdRemapKey	key = slot->key;

	if (slot->own)
		dlist_delete(&slot->own_node);
	dlist_delete(&slot->lru_node);
	if (slot->cx != NULL)
		sift_cache_delete_context(slot->cx);
	hash_search(cd_remaps.by_key, &key, HASH_REMOVE, NULL);
}

static CdRemapSlot *
cd_remap_victim(void)
{
	if (cd_remaps.by_key == NULL || dlist_is_empty(&cd_remaps.lru))
		return NULL;
	return dlist_head_element(CdRemapSlot, lru_node, &cd_remaps.lru);
}

static uint64
cd_remap_oldest(void *ctx pg_attribute_unused())
{
	CdRemapSlot *v = cd_remap_victim();

	return v != NULL ? v->tick : UINT64_MAX;
}

static bool
cd_remap_evict_one(void *ctx pg_attribute_unused())
{
	CdRemapSlot *v = cd_remap_victim();

	if (v == NULL)
		return false;
	cd_remap_drop(v);
	return true;
}

static Size
cd_remap_bytes(void *ctx pg_attribute_unused())
{
	return cd_remaps.cx != NULL ? sift_cache_cx_bytes(cd_remaps.cx) : 0;
}

static const SiftCacheKind cd_remap_kind = {
	"f2_col_delta_remaps", cd_remap_oldest, cd_remap_evict_one, NULL, NULL, cd_remap_bytes
};

static void
cd_remap_own_end(bool commit)
{
	dlist_mutable_iter it;

	if (cd_remaps.by_key == NULL)
		return;
	dlist_foreach_modify(it, &cd_remaps.own_list)
	{
		CdRemapSlot *s = dlist_container(CdRemapSlot, own_node, it.cur);

		if (commit)
		{
			dlist_delete(&s->own_node);
			s->own = false;
		}
		else
			cd_remap_drop(s);
	}
}

void
sift_cdi_remap_drop_own(void)
{
	cd_remap_own_end(false);
}

static void
cd_remap_xact_end(XactEvent event, void *arg pg_attribute_unused())
{
	if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_ABORT ||
		event == XACT_EVENT_PARALLEL_COMMIT || event == XACT_EVENT_PARALLEL_ABORT ||
		event == XACT_EVENT_PREPARE)
		cd_remap_own_end(event == XACT_EVENT_COMMIT || event == XACT_EVENT_PARALLEL_COMMIT);
}

static void
cd_remap_subxact_end(SubXactEvent event, SubTransactionId mySubid pg_attribute_unused(),
					 SubTransactionId parentSubid pg_attribute_unused(), void *arg pg_attribute_unused())
{
	if (event == SUBXACT_EVENT_ABORT_SUB)
		cd_remap_own_end(false);
}

static void
cd_remap_invalidate(uint32 hashvalue)
{
	dlist_mutable_iter it;

	if (cd_remaps.by_key == NULL)
		return;
	dlist_foreach_modify(it, &cd_remaps.lru)
	{
		CdRemapSlot *s = dlist_container(CdRemapSlot, lru_node, it.cur);

		if (sift_f2_inval_hits(s->relhash, hashvalue))
			cd_remap_drop(s);
	}
}

static void
cd_remap_init(void)
{
	HASHCTL		ctl = {.keysize = sizeof(CdRemapKey),.entrysize = sizeof(CdRemapSlot),
		.hcxt = sift_cache_create_context("sift cache f2 col delta remaps")};

	cd_remaps.cx = ctl.hcxt;
	cd_remaps.by_key = hash_create("sift cache f2 col delta remaps", CD_REMAP_CACHE_MAX,
								   &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	dlist_init(&cd_remaps.lru);
	dlist_init(&cd_remaps.own_list);
	sift_cache_register(&cd_remap_kind);
	sift_f2_invalidator_register(cd_remap_invalidate);
	sift_xact_callback(cd_remap_xact_end, NULL);
	sift_subxact_callback(cd_remap_subxact_end, NULL);
}

static CdRemapKey
cd_remap_key(Relation rel, uint64 part_id)
{
	return (CdRemapKey) {.locator = rel->rd_locator,.pad = 0,.part_id = part_id};
}

static CdRemapSlot *
cd_remap_find_current(Relation rel, const SiftPartitionEntry *entry, uint64 cd_appends)
{
	CdRemapKey	key;
	CdRemapSlot *s;

	if (cd_remaps.by_key == NULL)
		return NULL;
	key = cd_remap_key(rel, entry->part_id);
	s = hash_search(cd_remaps.by_key, &key, HASH_FIND, NULL);
	if (s == NULL)
		return NULL;
	if (s->manifest_gen == entry->manifest_gen && s->cd_appends == cd_appends && writers_hold(&s->writers))
	{
		s->tick = sift_cache_tick();
		dlist_move_tail(&cd_remaps.lru, &s->lru_node);
		return s;
	}
	return NULL;
}

static void
cd_remap_store(Relation rel, const SiftPartitionEntry *entry, uint64 cd_appends, bool has_col_delta,
			   MemoryContext cx, SiftCdRemapMap *map, const RemapWriters *writers,
			   uint64 tid_min, uint64 tid_max, uint64 tid_bloom)
{
	Size		limit = sift_cache_limit_bytes();
	Size		bytes = cx != NULL ? MemoryContextMemAllocated(cx, true) : 0;
	CdRemapKey	key;
	CdRemapSlot *s;

	if (limit == 0 || (writers != NULL && writers->untracked))
	{
		if (cx != NULL)
			sift_cache_delete_context(cx);
		return;
	}
	if (cd_remaps.by_key == NULL)
		cd_remap_init();
	if (bytes > 0 && (bytes > limit / 4 || !sift_cache_room(bytes)))
	{
		sift_cache_delete_context(cx);
		return;
	}
	key = cd_remap_key(rel, entry->part_id);
	s = hash_search(cd_remaps.by_key, &key, HASH_FIND, NULL);
	if (s != NULL)
		cd_remap_drop(s);
	while (hash_get_num_entries(cd_remaps.by_key) >= CD_REMAP_CACHE_MAX && cd_remap_evict_one(NULL))
		;
	if (cx != NULL)
		sift_cache_adopt_in(cx, cd_remaps.cx);
	s = hash_search(cd_remaps.by_key, &key, HASH_ENTER, NULL);
	*s = (CdRemapSlot) {
		.key = key,
		.relhash = sift_f2_rel_hash(rel),
		.own = writers != NULL && writers->own,
		.has_col_delta = has_col_delta,
		.manifest_gen = entry->manifest_gen,
		.cd_appends = cd_appends,
		.new_tid_min = tid_min,
		.new_tid_max = tid_max,
		.new_tid_bloom = tid_bloom,
		.cx = cx,
		.remap = map,
		.writers = writers != NULL ? *writers : (RemapWriters) {0},
		.bytes = bytes,
		.tick = sift_cache_tick(),
	};
	dlist_push_tail(&cd_remaps.lru, &s->lru_node);
	if (s->own)
		dlist_push_tail(&cd_remaps.own_list, &s->own_node);
	if (!sift_cache_commit())
		cd_remap_drop(s);
}

static SiftCdRemap
indexed_point_lookup(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 ver, uint64 tid)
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

static void
remap_tid_bounds(const SiftCdRemapMap *map, uint64 *tid_min, uint64 *tid_max, uint64 *tid_bloom)
{
	uint64		bloom = 0;

	if (map == NULL || map->n == 0)
	{
		*tid_min = 0;
		*tid_max = 0;
		*tid_bloom = 0;
		return;
	}
	*tid_min = map->by_new[0].new_tid;
	*tid_max = map->by_new[map->n - 1].new_tid;
	for (int i = 0; i < map->n; i++)
		bloom |= tid_bloom_bits(map->by_new[i].new_tid);
	*tid_bloom = bloom;
}

typedef struct RemapBuild
{
	MemoryContext cx;
	RemapWriters writers;
	SiftCdRemapMap *map;
	uint64		tid_min;
	uint64		tid_max;
	uint64		tid_bloom;
} RemapBuild;

static void
cd_remap_build(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 ver,
			   bool *rebuilt, RemapBuild *b)
{
	MemoryContext old;
	SiftColDeltaOps ops;

	*b = (RemapBuild) {0};
	if (rebuilt != NULL)
		*rebuilt = true;
	b->cx = sift_mem_allocset_create(CurrentMemoryContext, "sift partition TID remaps");
	old = MemoryContextSwitchTo(b->cx);
	sift_col_delta_ops_make(&ops, &b->writers, committed_or_current_noted);
	b->map = sift_cdi_remap_load_ops(rel, entry, tv, ver, &ops);
	MemoryContextSwitchTo(old);
	remap_tid_bounds(b->map, &b->tid_min, &b->tid_max, &b->tid_bloom);
}

SiftCdRemap
sift_cdi_remap_lookup(Relation rel, const SiftPartitionEntry *entry, uint64 ver, uint64 tid, SiftPartTailView *tail_out, bool *rebuilt)
{
	uint64		cd_appends = sift_part_cd_appends(&rel->rd_locator, (uint32) entry->part_id);
	CdRemapSlot *slot = cd_remap_find_current(rel, entry, cd_appends);
	SiftPartTailView tv;
	RemapBuild	b;
	const SiftCdRemap *hit;
	SiftCdRemap result;

	if (rebuilt != NULL)
		*rebuilt = false;
	if (slot != NULL)
	{
		uint64		bits;

		if (!slot->has_col_delta || slot->remap == NULL || tid < slot->new_tid_min || tid > slot->new_tid_max)
			return (SiftCdRemap) {0};
		bits = tid_bloom_bits(tid);
		if ((slot->new_tid_bloom & bits) != bits)
			return (SiftCdRemap) {0};
		hit = sift_cd_remap_by_new(slot->remap, tid);
		if (hit == NULL)
			return (SiftCdRemap) {0};
		result = *hit;
		if (tail_out != NULL)
			sift_part_tail_read_captured(rel, entry, ver, tail_out);
		return result;
	}
	sift_part_tail_read_captured(rel, entry, ver, &tv);
	if (!tv.has_col_delta)
	{
		cd_remap_store(rel, entry, cd_appends, false, NULL, NULL, NULL, 0, 0, 0);
		return (SiftCdRemap) {0};
	}
	if ((tv.col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0)
	{
		if (cd_remaps.by_key != NULL)
		{
			CdRemapKey	key = cd_remap_key(rel, entry->part_id);
			CdRemapSlot *stale = hash_search(cd_remaps.by_key, &key, HASH_FIND, NULL);

			if (stale != NULL)
				cd_remap_drop(stale);
		}
		result = indexed_point_lookup(rel, entry, &tv, ver, tid);
		if (result.part_gen != 0 && tail_out != NULL)
			*tail_out = tv;
		return result;
	}
	cd_remap_build(rel, entry, &tv, ver, rebuilt, &b);
	hit = sift_cd_remap_by_new(b.map, tid);
	result = hit == NULL ? (SiftCdRemap) {0} : *hit;
	if (result.part_gen != 0 && tail_out != NULL)
		*tail_out = tv;
	cd_remap_store(rel, entry, cd_appends, true, b.cx, b.map, &b.writers, b.tid_min, b.tid_max, b.tid_bloom);
	return result;
}

bool
sift_cdi_remap_is_current(Relation rel, const SiftPartitionEntry *entry,
						  uint64 part_gen, uint32 granule_id, uint16 row,
						  uint64 raw_tid, SiftPartTailView *tail_out, bool *rebuilt)
{
	uint64		cd_appends = sift_part_cd_appends(&rel->rd_locator, (uint32) entry->part_id);
	CdRemapSlot *slot = cd_remap_find_current(rel, entry, cd_appends);
	SiftPartTailView tv;
	RemapBuild	b;
	bool		current;

	if (rebuilt != NULL)
		*rebuilt = false;
	if (slot != NULL)
	{
		current = !slot->has_col_delta || slot->remap == NULL ||
			!sift_cd_remap_supersedes(slot->remap, part_gen, granule_id, row, raw_tid);
		if (current && tail_out != NULL)
			sift_part_tail_read_captured(rel, entry, 0, tail_out);
		return current;
	}
	sift_part_tail_read_captured(rel, entry, 0, &tv);
	if (!tv.has_col_delta)
	{
		cd_remap_store(rel, entry, cd_appends, false, NULL, NULL, NULL, 0, 0, 0);
		if (tail_out != NULL)
			*tail_out = tv;
		return true;
	}
	if ((tv.col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0)
	{
		SiftColDeltaOps ops;
		SiftColDeltaTarget target = {part_gen, granule_id, row, 0};

		sift_col_delta_ops_make(&ops, NULL, committed_or_current);
		sift_col_delta_point(rel, entry->part_id, &tv, 0, &target, &ops, NULL);
		current = target.tid == 0 || target.tid == raw_tid;
		if (current && tail_out != NULL)
			*tail_out = tv;
		return current;
	}
	cd_remap_build(rel, entry, &tv, 0, rebuilt, &b);
	current = !sift_cd_remap_supersedes(b.map, part_gen, granule_id, row, raw_tid);
	if (current && tail_out != NULL)
		*tail_out = tv;
	cd_remap_store(rel, entry, cd_appends, true, b.cx, b.map, &b.writers, b.tid_min, b.tid_max, b.tid_bloom);
	return current;
}
