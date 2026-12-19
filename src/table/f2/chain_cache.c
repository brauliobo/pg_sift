/*
 * table/f2/chain_cache.c - the logs of f2_chain_cache.h: a few slots, the least recently used goes first, each slot a context of its own under the cache context so that dropping it
 * gives its bytes back.
 *
 * check-memory: allow-allocs a slot holds the log of one partition, whose length the folds of the pending deletes and the compaction of the chain bound, and the budget of core/cachebudget.h bounds the slots
 */
#include "postgres.h"

#include "access/xact.h"
#include "access/xlog.h"
#include "storage/bufmgr.h"
#include "lib/ilist.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "core/cachebudget.h"
#include "core/cache_lru.h"
#include "core/bounds.h"
#include "core/hash.h"
#include "core/f2/gate.h"
#include "core/f2/walk.h"
#include "core/compat.h"
#include "core/f2/meta.h"
#include "core/f2/manifest/walk.h"
#include "core/part_lock.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "table/f2/chain_cache.h"
#include "core/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/dir.h"

typedef struct RowIndex
{
	uint32		mask;
	int32	   *newest;
	int32	   *prev;
	SiftPendDelRec *deletes;
	SiftColDeltaEntryHdr *headers;
} RowIndex;

typedef struct PendingProbe PendingProbe;

struct SiftPendDelLog
{
	PendingProbe *probe;
	int			n;
	RowIndex	ix;
};

struct SiftColDeltaLog
{
	SiftColDeltaWatch watch;
	int			n;
	int			room;
	RowIndex	ix;
};

typedef struct PageStamp
{
	BlockNumber blk;
	uint64		gen;
	uint64		lsn;
	uint16		used;
	uint32		crc;
} PageStamp;

typedef struct ChainKey
{
	uint64		part_id;
	RelFileLocator loc;
	BlockNumber head;		/* InvalidBlockNumber for a column delta chain */
} ChainKey;

typedef struct Slot
{
	ChainKey	key;
	dlist_node	queue;
	dlist_node	lru;
	MemoryContext cx;			/* NULL: free */
	bool		ready;			/* the log is whole: a statement that errored while it read or extended it leaves it unready, and no lookup finds it */
	uint32		relhash;		/* sift_f2_rel_hash of the relation, taken when the slot is made */
	uint64		manifest_gen;
	uint64		tail_seq;
	PageStamp	stamp;
	uint64		appends;
	uint64		checked_epoch;	/* the snapshot epoch the stamp was last checked in (sift_pend_del_log) */
	uint64		tick;
	union
	{
		SiftPendDelLog pd;
		SiftColDeltaLog cd;
	}			log;
} Slot;

static MemoryContext chain_cx = NULL;
static HTAB *slots;
static SiftPinLru eviction;
static dlist_head chain_lru = DLIST_STATIC_INIT(chain_lru);

typedef struct PdHeadMemo
{
	RelFileLocator loc;
	uint64		part_id;
	uint64		manifest_gen;
	uint64		appends;
	uint32		relhash;
	BlockNumber tail_blk;
	BlockNumber pd_head;
	bool		valid;
} PdHeadMemo;

static PdHeadMemo pd_head_memo[64];

typedef struct UncachedSlot
{
	Slot		slot;
	MemoryContext cx;
	MemoryContextCallback cb;
} UncachedSlot;

static UncachedSlot uncached_pd,
			uncached_cd;

#ifdef SIFT_TESTING
uint64		sift_chain_cache_pages = 0;
#endif

/* ---- the index of a log by row ---- */

/* A log of a chain is one allocation of each of its arrays, past 1 GB for a chain of pending deletes that decodes to tens of millions of records */
static void *
log_resize(void *p, Size bytes)
{
	/* check-memory: allow a slot of the chain cache, which the budget of core/cachebudget.h bounds (sift_cache_commit) */
	return p == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, bytes) : repalloc_huge(p, bytes);
}

static uint64
index_key(const RowIndex *ix, int i)
{
	return ix->deletes ? ix->deletes[i].tid & SIFT_PD_TID_MASK : sift_col_delta_hdr_tid(&ix->headers[i]);
}

static int
index_slot(const RowIndex *ix, int i, uint64 key)
{
	while (i >= 0 && index_key(ix, i) != key)
		i = ix->prev[i];
	return i;
}

static void
index_add(RowIndex *ix, int rec)
{
	uint32		bucket = sift_fmix64(index_key(ix, rec)) & ix->mask;

	ix->prev[rec] = ix->newest[bucket];
	ix->newest[bucket] = rec;
}

static void
index_reserve(RowIndex *ix, int n, int room)
{
	Size		cap = pg_nextpower2_size_t(Max((Size) room, 16));

	ix->mask = (uint32) (cap - 1);
	ix->prev = log_resize(ix->prev, sizeof(int32) * (Size) room);
	ix->newest = log_resize(ix->newest, sizeof(int32) * cap);
	memset(ix->newest, 0xff, sizeof(int32) * cap);
	for (int i = 0; i < n; i++)
		index_add(ix, i);
}

static int
index_newest(const RowIndex *ix, uint64 key)
{
	return index_slot(ix, ix->newest[sift_fmix64(key) & ix->mask], key);
}

static int
index_prev(const RowIndex *ix, int i)
{
	return index_slot(ix, ix->prev[i], index_key(ix, i));
}

/* ---- the slots ---- */

static void
slot_drop(Slot *s)
{
	sift_cache_delete_context(s->cx);
	dlist_delete(&s->queue);
	dlist_delete(&s->lru);
	hash_search(slots, &s->key, HASH_REMOVE, NULL);
}

static void
chain_release_finished(void)
{
	if (!dlist_is_empty(&eviction.held) && !sift_cache_used_in_xact(dlist_head_element(Slot, queue, &eviction.held)->tick))
		sift_lru_release_all(&eviction);
}

static Slot *
chain_first_evictable(void)
{
	chain_release_finished();
	return sift_lru_first(&eviction, Slot, queue);
}

static uint64
chain_oldest(void *ctx pg_attribute_unused())
{
	Slot	   *s = chain_first_evictable();

	return s != NULL ? s->tick : UINT64_MAX;
}

static bool
chain_evict_one(void *ctx pg_attribute_unused())
{
	Slot	   *s = chain_first_evictable();

	if (s == NULL)
		return false;
	slot_drop(s);
	return true;
}

static const SiftCacheKind chain_kind = {"table_f2_chain_cache", chain_oldest, chain_evict_one, NULL};

static void
chain_invalidate(uint32 hashvalue)
{
	dlist_mutable_iter it;

	for (int i = 0; i < lengthof(pd_head_memo); i++)
		if (pd_head_memo[i].valid && sift_f2_inval_hits(pd_head_memo[i].relhash, hashvalue))
			pd_head_memo[i].valid = false;
	dlist_foreach_modify(it, &chain_lru)
	{
		Slot	   *s = dlist_container(Slot, lru, it.cur);

		if (sift_f2_inval_hits(s->relhash, hashvalue))
			slot_drop(s);
	}
}

static void
chain_init(void)
{
	HASHCTL		ctl = {.keysize = sizeof(ChainKey),.entrysize = sizeof(Slot)};

	chain_cx = sift_cache_create_context("sift cache f2 table chains");
	ctl.hcxt = chain_cx;
	slots = hash_create("sift f2 table chains", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	sift_cache_register(&chain_kind);
	sift_f2_invalidator_register(chain_invalidate);
}

static Slot *
slot_find(const ChainKey *key)
{
	Slot	   *s = hash_search(slots, key, HASH_FIND, NULL);

	if (s != NULL && !s->ready)
	{
		slot_drop(s);
		return NULL;
	}
	return s;
}

static void
slot_touch(Slot *s)
{
	chain_release_finished();
	s->tick = sift_cache_tick();
	sift_lru_move(&eviction, &s->queue, !s->ready);
	dlist_move_tail(&chain_lru, &s->lru);
}

static Slot *
slot_take(const Slot *entry)
{
	Slot	   *s = hash_search(slots, &entry->key, HASH_ENTER, NULL);

	*s = *entry;
	chain_release_finished();
	sift_lru_add(&eviction, &s->queue, !s->ready);
	dlist_push_tail(&chain_lru, &s->lru);
	s->tick = sift_cache_tick();
	return s;
}

static void
uncached_gone(void *arg)
{
	UncachedSlot *u = arg;

	u->cx = NULL;
}

static void
uncached_drop(UncachedSlot *u)
{
	if (u->cx != NULL)
	{
		MemoryContext cx = u->cx;

		u->cx = NULL;
		sift_cache_delete_context(cx);
	}
}

static Slot *
uncached_install(UncachedSlot *u, const Slot *entry)
{
	uncached_drop(u);
	u->slot = *entry;
	u->cx = entry->cx;
	u->cb = (MemoryContextCallback) {uncached_gone, u, NULL};
	MemoryContextRegisterResetCallback(u->cx, &u->cb);
	sift_cache_adopt_in(u->cx, TopTransactionContext);
	return &u->slot;
}

static Slot *
chain_commit_or_uncached(UncachedSlot *u, const Slot *entry)
{
	const Size	limit = sift_cache_limit_bytes();
	const Size	bytes = MemoryContextMemAllocated(entry->cx, true);

	if (limit > 0 && bytes <= limit && sift_cache_room(bytes))
	{
		Slot	   *s;

		if (chain_cx == NULL)
			chain_init();
		sift_cache_adopt_in(entry->cx, chain_cx);
		s = slot_take(entry);
		sift_cache_resync_context(s->cx);
		if (sift_cache_commit())
			return s;
		{
			Slot		tmp = *s;

			dlist_delete(&s->queue);
			dlist_delete(&s->lru);
			hash_search(slots, &tmp.key, HASH_REMOVE, NULL);
			return uncached_install(u, &tmp);
		}
	}
	return uncached_install(u, entry);
}

static PageStamp
stamp_of_page(const char *page, BlockNumber blk)
{
	return (PageStamp) {blk, SiftPageGetOpaque((Page) page)->gen, PageGetLSN((Page) page), (uint16) SiftPageGetUsed((Page) page),
		*(const uint32 *) (SiftPageGetData((Page) page) + SIFT_PAGE_CRC_OFF)};
}

static PageStamp
stamp_read(Relation rel, BlockNumber blk)
{
	Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
	PageStamp	st = stamp_of_page(BufferGetPage(buf), blk);

	UnlockReleaseBuffer(buf);
	return st;
}

static bool
stamp_same(const PageStamp *a, const PageStamp *b)
{
	return a->blk == b->blk && a->gen == b->gen && a->lsn == b->lsn && a->used == b->used && a->crc == b->crc;
}

/* ---- the pending deletes ---- */

static uint64
pd_key(const SiftPendDelRec *r)
{
	return r->tid & SIFT_PD_TID_MASK;
}

#include "table/f2/pending_probe.h"

#define PD_LOAD_TRIES	4

/*
 * The records, then the stamp of the last page, then the count of the records the pages hold: when it is the count read nothing was appended since the records were, so the stamp is the one of
 * the records. Writers that append at every try leave the records of the last one, whole for this read but not the ones of its stamp: false, the slot is not found again.
 */
static bool
pd_load(Relation rel, const SiftPartitionEntry *entry, BlockNumber pd_head, Slot *s)
{
	SiftPendDelLog *l = &s->log.pd;
	BlockNumber *pages;
	int			npages;
	bool		stable = false;

	const Size	per_record = sizeof(SiftPendDelRec) + sizeof(int32) + 4 * (sizeof(uint64) + sizeof(int32));
	const Size	limit = sift_cache_limit_bytes() / per_record;

	if (!limit || sift_pend_del_stamp(rel, entry->part_id, pd_head, SIFT_PD_CHAIN_ALL).count > limit)
		return pd_pages(rel, entry, pd_head, s);
	for (int tries = 1;; tries++)
	{
		CHECK_FOR_INTERRUPTS();
		l->ix.deletes = sift_pend_del_read(rel, entry->part_id, pd_head, &l->n, &pages, &npages);
		s->stamp = stamp_read(rel, pages[npages - 1]);
		pfree(pages);
		SIFT_POINT("sift-pend-del-loaded");
		stable = sift_pend_del_stamp(rel, entry->part_id, pd_head, SIFT_PD_CHAIN_ALL).count == (uint32) l->n;
		if (stable || tries == PD_LOAD_TRIES)
			break;
		pfree(l->ix.deletes);
	}
	index_reserve(&l->ix, 0, l->n);
	for (int i = 0; i < l->n; i++)
		if ((l->ix.deletes[i].tid & SIFT_PD_TID_SUCC) == 0)
			index_add(&l->ix, i);
		else
			l->ix.prev[i] = -1;
	return stable;
}

static BlockNumber
cached_pd_head(Relation rel, const SiftPartitionEntry *entry, uint64 captured_version)
{
	BlockNumber tail_blk;
	uint64		appends;
	PdHeadMemo *m;
	SiftPartTailView tv;

	if (!sift_partentry_is_tail_backed(entry))
		return entry->pend_del_blk;
	tail_blk = sift_partentry_disk_tail_blk(entry);
	if (tail_blk == InvalidBlockNumber)
		return InvalidBlockNumber;
	appends = RecoveryInProgress() ? 0 : sift_part_appends(&rel->rd_locator, (uint32) entry->part_id);
	m = &pd_head_memo[((uint64) entry->part_id ^ rel->rd_locator.relNumber) & (lengthof(pd_head_memo) - 1)];
	if (!RecoveryInProgress() && m->valid && RelFileLocatorEquals(m->loc, rel->rd_locator) && m->part_id == entry->part_id &&
		m->tail_blk == tail_blk && m->manifest_gen == entry->manifest_gen && m->appends == appends)
		return m->pd_head;
	if (captured_version != 0)
		sift_part_tail_read_captured(rel, entry, captured_version, &tv);
	else
		sift_part_tail_read(rel, entry, &tv);
	if (RecoveryInProgress())
		return tv.pd_head;
	*m = (PdHeadMemo) {
		.loc = rel->rd_locator,.part_id = entry->part_id,.manifest_gen = entry->manifest_gen,
		.appends = appends,.relhash = sift_f2_rel_hash(rel),.tail_blk = tail_blk,
		.pd_head = tv.pd_head,.valid = true
	};
	return tv.pd_head;
}

const SiftPendDelLog *
sift_pend_del_log(Relation rel, const SiftPartitionEntry *entry, uint64 captured_version, uint64 epoch)
{
	Slot	   *s;
	MemoryContext old;
	BlockNumber pd_head = cached_pd_head(rel, entry, captured_version);
	ChainKey	key = {.part_id = entry->part_id,.loc = rel->rd_locator,.head = pd_head};

	if (pd_head == InvalidBlockNumber)
		return NULL;
	s = slots != NULL ? slot_find(&key) : NULL;
	if (s == NULL && uncached_pd.cx != NULL && uncached_pd.slot.ready &&
		uncached_pd.slot.manifest_gen == entry->manifest_gen &&
		memcmp(&uncached_pd.slot.key, &key, sizeof(key)) == 0)
		s = &uncached_pd.slot;
	if (s != NULL && s->log.pd.probe != NULL)
		s->log.pd.probe->rel = rel;
	if (s != NULL && epoch != 0 && s->checked_epoch == epoch)
	{
		if (s != &uncached_pd.slot) slot_touch(s);
		return &s->log.pd;
	}
	if (s != NULL)
	{
		PageStamp now = stamp_read(rel, s->stamp.blk);

		if (stamp_same(&now, &s->stamp))
		{
			s->checked_epoch = epoch;
			if (s != &uncached_pd.slot) slot_touch(s);
			return &s->log.pd;
		}
		if (s == &uncached_pd.slot) uncached_drop(&uncached_pd);
		else slot_drop(s);
	}
	{
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift cache f2 chain log");
		Slot		local = {.key = key,.cx = cx,.relhash = sift_f2_rel_hash(rel)};

		old = MemoryContextSwitchTo(cx);
		local.manifest_gen = entry->manifest_gen;
		local.ready = pd_load(rel, entry, pd_head, &local);
		MemoryContextSwitchTo(old);
		local.checked_epoch = epoch;
		if (!local.ready || local.log.pd.probe != NULL)
			return &uncached_install(&uncached_pd, &local)->log.pd;
		s = chain_commit_or_uncached(&uncached_pd, &local);
		return &s->log.pd;
	}
}

int
sift_pend_del_log_newest(const SiftPendDelLog *l, uint64 tid)
{
	if (l->probe != NULL)
	{
		l->probe->tid = tid & SIFT_PD_TID_MASK;
		l->probe->page = 1;
		l->probe->at = 0;
		return pd_next(l->probe);
	}
	return index_newest(&l->ix, tid & SIFT_PD_TID_MASK);
}

int
sift_pend_del_log_prev(const SiftPendDelLog *l, int i)
{
	return l->probe ? pd_next(l->probe) : index_prev(&l->ix, i);
}

int
sift_pend_del_log_count(const SiftPendDelLog *l)
{
	return l->probe ? l->probe->nresult : l->n;
}

const SiftPendDelRec *
sift_pend_del_log_rec(const SiftPendDelLog *l, int i)
{
	return l->probe ? &l->probe->pair[i] : &l->ix.deletes[i];
}

/* ---- the column delta chain ---- */

static void
cd_add(SiftColDeltaLog *l, const SiftColDeltaEntryHdr *h)
{
	if (l->n == l->room)
	{
		l->room = Max(16, l->room * 2);
		l->ix.headers = log_resize(l->ix.headers, sizeof(*l->ix.headers) * (Size) l->room);
		index_reserve(&l->ix, l->n, l->room);
	}
	l->ix.headers[l->n] = *h;
	index_add(&l->ix, l->n++);
}

static bool
cd_index_page(void *arg, BlockNumber blk pg_attribute_unused(), const char *page, uint32 from_used)
{
	SiftColDeltaLog *l = arg;
	const uint8 *p = from_used ? (const uint8 *) SiftPageGetData(page) + from_used : sift_col_delta_page_first(page);
	SiftColDeltaRecs recs;
	SiftColDeltaEntryHdr h;
	const uint8 *rec;

	sift_col_delta_recs_init_hdrs(&recs, p, sift_col_delta_page_end(page));
	while (sift_col_delta_recs_next(&recs, &rec, &h))
		cd_add(l, &h);
#ifdef SIFT_TESTING
	sift_chain_cache_pages++;
#endif
	CHECK_FOR_INTERRUPTS();
	return true;
}

static bool
cd_follow(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, Slot *s)
{
	SiftColDeltaLog *l = &s->log.cd;
	SiftColDeltaWatchRead r;

	if (!sift_col_delta_watch_read(rel, entry, &tv->col_delta, tv->cd_entries, 0, &l->watch, NULL, cd_index_page, l, &r))
		return false;
	sift_col_delta_watch_set(&l->watch, &tv->col_delta, &r);
	sift_col_delta_watch_release(&r);
	s->tail_seq = tv->tail_seq;
	return true;
}

#define LOG_ROWS_PER_PAGE		(BLCKSZ / 3)	/* a row of a batch takes 3 bytes at the least */
#define LOG_BYTES_PER_ROW		100				/* its place, its links, its slot of the index and the record it was */
#define LOG_BYTES_PER_PAGE		(BLCKSZ + LOG_ROWS_PER_PAGE * LOG_BYTES_PER_ROW)

typedef struct FitsMemo
{
	RelFileLocator loc;
	uint64		part_id;
	BlockNumber head_blk;
	uint32		npages;
	uint64		appends;
	uint64		budget;
	bool		fits;
	bool		valid;
} FitsMemo;

static FitsMemo fits_memo[4];
static uint32 fits_memo_next = 0;

static bool
cd_entries_fit(uint32 npages, const SiftColDeltaDirEntry *ent)
{
	uint64		budget = (uint64) sift_cache_limit_bytes() / 4;
	uint64		rows = 0;

	if (budget == 0)
		return false;
	for (uint32 i = 0; i < npages; i++)
		rows += ent[i].nrecs;
	return (uint64) npages * BLCKSZ + rows * LOG_BYTES_PER_ROW <= budget;
}

static void
cd_count_page_rows(void *arg, const char *page, int depth pg_attribute_unused())
{
	uint64	   *rows = arg;
	SiftColDeltaBatch seen;

	sift_col_delta_page_summary(page, &seen);
	*rows += seen.nentries;
}

bool
sift_col_delta_log_fits(Relation rel, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *anchor)
{
	uint64		budget = (uint64) sift_cache_limit_bytes() / 4;
	uint64		appends;
	SiftColDeltaDirEntry *ent;
	BlockNumber *dir_blks;
	int			ndir;
	bool		fits;

	if (budget == 0)
		return false;
	if ((uint64) anchor->npages * BLCKSZ > budget)
		return false;
	if (anchor->npages <= budget / LOG_BYTES_PER_PAGE)
		return true;
	if ((anchor->flags & SIFT_CDLA_INDEXED_DIR) == 0 && anchor->npages > SIFT_CDDIR_FLAT_PAGES)
		return false;
	appends = !RecoveryInProgress() ? sift_part_appends(&rel->rd_locator, (uint32) entry->part_id) : 0;
	if (!RecoveryInProgress())
	{
		for (int i = 0; i < 4; i++)
		{
			const FitsMemo *m = &fits_memo[i];

			if (m->valid && RelFileLocatorEquals(m->loc, rel->rd_locator) && m->part_id == entry->part_id &&
				m->head_blk == anchor->delta_head_blkno && m->npages == anchor->npages &&
				m->appends == appends && m->budget == budget)
				return m->fits;
		}
	}
	if ((anchor->flags & SIFT_CDLA_INDEXED_DIR) == 0)
	{
		SiftColDeltaDiskReader d = {.rel = rel,.part_id = (uint32) entry->part_id};
		SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&d);
		uint64		rows = 0;

		if (sift_col_delta_walk_reverse(anchor, &reader, cd_count_page_rows, &rows) != NULL)
			return false;
		fits = (uint64) anchor->npages * BLCKSZ + rows * LOG_BYTES_PER_ROW <= budget;
	}
	else
	{
		if (sift_col_delta_safe_cddir_entries(rel, entry->part_id, 0, anchor, &ent, &dir_blks, &ndir) != NULL)
			return false;
		fits = cd_entries_fit(anchor->npages, ent);
		pfree(ent);
		pfree(dir_blks);
	}
	if (!RecoveryInProgress())
		fits_memo[fits_memo_next++ & 3] = (FitsMemo) {
			.loc = rel->rd_locator,.part_id = entry->part_id,.head_blk = anchor->delta_head_blkno,
			.npages = anchor->npages,.appends = appends,.budget = budget,.fits = fits,.valid = true
		};
	return fits;
}

const SiftColDeltaLog *
sift_col_delta_log(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 appends)
{
	Slot	   *s;
	Slot		local;
	MemoryContext cx,
				old;
	bool		extended;
	ChainKey	key = {.part_id = entry->part_id,.loc = rel->rd_locator,.head = InvalidBlockNumber};

	s = slots != NULL ? slot_find(&key) : NULL;
	if (s == NULL && uncached_cd.cx != NULL && uncached_cd.slot.ready &&
		memcmp(&uncached_cd.slot.key, &key, sizeof(key)) == 0)
		s = &uncached_cd.slot;
	if (s != NULL && s->tail_seq == tv->tail_seq && s->appends == appends && !RecoveryInProgress() &&
		sift_col_delta_watch_matches(&s->log.cd.watch, entry, &tv->col_delta))
	{
		SIFT_F2_GATE(SIFT_F2_GATE_CD_LOG);
		if (s != &uncached_cd.slot)
			slot_touch(s);
		return &s->log.cd;
	}
	if (s != NULL)
	{
		bool		uncached = (s == &uncached_cd.slot);

		s->ready = false;
		if (!uncached)
			slot_touch(s);
		old = MemoryContextSwitchTo(s->cx);
		extended = cd_follow(rel, entry, tv, s);
		MemoryContextSwitchTo(old);
		if (extended)
		{
			s->ready = true;
			s->appends = appends;
			if (uncached)
				return &s->log.cd;
			slot_touch(s);
			sift_cache_resync_context(s->cx);
			if (sift_cache_limit_bytes() > 0 && sift_cache_commit())
				return &s->log.cd;
			{
				Slot		tmp = *s;

				dlist_delete(&s->queue);
				dlist_delete(&s->lru);
				hash_search(slots, &tmp.key, HASH_REMOVE, NULL);
				return &uncached_install(&uncached_cd, &tmp)->log.cd;
			}
		}
		if (uncached)
			uncached_drop(&uncached_cd);
		else
			slot_drop(s);
	}
	uncached_drop(&uncached_cd);
	SIFT_F2_GATE(SIFT_F2_GATE_CD_LOG);
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift cache f2 chain log");
	local = (Slot) {.key = key,.cx = cx,.relhash = sift_f2_rel_hash(rel)};
	SIFT_POINT("sift-col-delta-log-load");
	old = MemoryContextSwitchTo(cx);
	if (!cd_follow(rel, entry, tv, &local))
		SIFT_CORRUPT(rel, "the column delta chain of partition %llu cannot be read.", (unsigned long long) entry->part_id);
	MemoryContextSwitchTo(old);
	local.appends = appends;
	local.ready = true;
	s = chain_commit_or_uncached(&uncached_cd, &local);
	return &s->log.cd;
}

int
sift_col_delta_log_newest(const SiftColDeltaLog *l, uint64 tid)
{
	return l->n == 0 ? -1 : index_newest(&l->ix, tid);
}

int
sift_col_delta_log_prev(const SiftColDeltaLog *l, int i)
{
	return index_prev(&l->ix, i);
}

const SiftColDeltaEntryHdr *
sift_col_delta_log_hdr(const SiftColDeltaLog *l, int i)
{
	return &l->ix.headers[i];
}
