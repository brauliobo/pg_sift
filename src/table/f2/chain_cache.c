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
#include "core/bounds.h"
#include "core/f2/gate.h"
#include "core/f2/walk.h"
#include "core/compat.h"
#include "core/f2/meta.h"
#include "core/f2/manifest/walk.h"
#include "core/part_lock.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "table/f2/chain_cache.h"
#include "table/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/io.h"

typedef struct RowIndex
{
	uint32		mask;
	uint64	   *key;
	int32	   *newest;			/* of a key: the record, plus one; 0 for an empty slot */
	int32	   *prev;			/* of a record: the one before it for the same key, -1 for none */
	int			room;			/* the records prev has room for */
} RowIndex;

typedef struct PendingProbe PendingProbe;

struct SiftPendDelLog
{
	PendingProbe *probe;
	int			n;
	SiftPendDelRec *recs;
	RowIndex	ix;
};

struct SiftColDeltaLog
{
	SiftColDeltaChain chain;
	int			room;			/* the pages the arena and the blocks of the chain have room for */
	int			n;
	SiftColDeltaEntryHdr *hdr;	/* of a record: its header, with room for ix.room */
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
	dlist_node	lru;
	MemoryContext cx;			/* NULL: free */
	bool		ready;			/* the log is whole: a statement that errored while it read or extended it leaves it unready, and no lookup finds it */
	Oid			relid;
	uint32		relhash;		/* sift_f2_rel_hash of the relation, taken when the slot is made */
	BlockNumber head_blk;
	uint64		manifest_gen;
	BlockNumber tail_blk;
	uint64		tail_seq;
	BlockNumber cd_head;
	uint16		cd_npages;
	PageStamp	stamp;
	uint64		appends;		/* of a column delta log: the writes in place of the newest page counted before the stamp was taken or last found the page as it is */
	bool		counted;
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

static uint32
index_slot(const RowIndex *ix, uint64 key)
{
	uint32		p = (uint32) ((key * UINT64CONST(0x9E3779B97F4A7C15)) >> 32) & ix->mask;

	while (ix->newest[p] != 0 && ix->key[p] != key)
		p = (p + 1) & ix->mask;
	return p;
}

/* A log of a chain is one allocation of each of its arrays, past 1 GB for a chain of pending deletes that decodes to tens of millions of records */
static void *
log_resize(void *p, Size bytes)
{
	/* check-memory: allow a slot of the chain cache, which the budget of core/cachebudget.h bounds (sift_cache_commit) */
	return p == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, bytes) : repalloc_huge(p, bytes);
}

/* Room for n records: the vector of the links grows by doubling and the table is made again, from its slots, when it would be more than half full */
static void
index_reserve(RowIndex *ix, int n)
{
	Size		cap = pg_nextpower2_size_t(Max((Size) n * 2, 16));

	if (n > ix->room)
	{
		ix->room = (int) Max(n, Min((int64) ix->room * 2, INT_MAX));
		ix->prev = log_resize(ix->prev, sizeof(int32) * (Size) ix->room);
	}
	if (ix->key == NULL || cap > (Size) ix->mask + 1)
	{
		uint64	   *key = ix->key;
		int32	   *newest = ix->newest;
		Size		old = key == NULL ? 0 : (Size) ix->mask + 1;

		ix->mask = (uint32) (cap - 1);
		ix->key = log_resize(NULL, sizeof(uint64) * cap);
		ix->newest = log_resize(NULL, sizeof(int32) * cap);
		memset(ix->newest, 0, sizeof(int32) * cap);
		for (Size i = 0; i < old; i++)
			if (newest[i] != 0)
			{
				uint32		p = index_slot(ix, key[i]);

				ix->key[p] = key[i];
				ix->newest[p] = newest[i];
			}
		if (key != NULL)
		{
			pfree(key);
			pfree(newest);
		}
	}
}

static void
index_add(RowIndex *ix, int rec, uint64 key)
{
	uint32		p = index_slot(ix, key);

	ix->key[p] = key;
	ix->prev[rec] = ix->newest[p] - 1;
	ix->newest[p] = rec + 1;
}

static int
index_newest(const RowIndex *ix, uint64 key)
{
	return ix->newest[index_slot(ix, key)] - 1;
}

/* ---- the slots ---- */

static void
slot_drop(Slot *s)
{
	sift_cache_delete_context(s->cx);
	dlist_delete(&s->lru);
	hash_search(slots, &s->key, HASH_REMOVE, NULL);
}

static Slot *
chain_first_evictable(void)
{
	dlist_iter	it;

	dlist_foreach(it, &chain_lru)
	{
		Slot	   *s = dlist_container(Slot, lru, it.cur);

		if (s->ready || !sift_cache_used_in_xact(s->tick))
			return s;
	}
	return NULL;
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
	s->tick = sift_cache_tick();
	dlist_move_tail(&chain_lru, &s->lru);
}

static Slot *
slot_take(const Slot *entry)
{
	Slot	   *s = hash_search(slots, &entry->key, HASH_ENTER, NULL);

	*s = *entry;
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
		l->recs = sift_pend_del_read(rel, entry->part_id, pd_head, &l->n, &pages, &npages);
		s->stamp = stamp_read(rel, pages[npages - 1]);
		pfree(pages);
		SIFT_POINT("sift-pend-del-loaded");
		stable = sift_pend_del_stamp(rel, entry->part_id, pd_head, SIFT_PD_CHAIN_ALL).count == (uint32) l->n;
		if (stable || tries == PD_LOAD_TRIES)
			break;
		pfree(l->recs);
	}
	index_reserve(&l->ix, l->n);
	for (int i = 0; i < l->n; i++)
		if ((l->recs[i].tid & SIFT_PD_TID_SUCC) == 0)
			index_add(&l->ix, i, pd_key(&l->recs[i]));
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
		Slot		local = {.key = key,.cx = cx,.relid = RelationGetRelid(rel),.relhash = sift_f2_rel_hash(rel)};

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
	return l->probe ? pd_next(l->probe) : l->ix.prev[i];
}

int
sift_pend_del_log_count(const SiftPendDelLog *l)
{
	return l->probe ? l->probe->nresult : l->n;
}

const SiftPendDelRec *
sift_pend_del_log_rec(const SiftPendDelLog *l, int i)
{
	return l->probe ? &l->probe->pair[i] : &l->recs[i];
}

/* ---- the column delta chain ---- */

/* The records of a page from p (NULL: its first) */
static int
cd_page_records(const char *page, const uint8 *p)
{
	const uint8 *end = sift_col_delta_page_end(page);
	SiftColDeltaEntryHdr h;
	int			n = 0;

	for (p = p == NULL ? sift_col_delta_page_first(page) : p; p < end; p += h.rec_bytes)
	{
		memcpy(&h, p, sizeof(h));
		n += (int) sift_col_delta_rec_rows(p);
	}
	return n;
}

/* Room for n records in the log, taken before the records are indexed so that nothing that can fail comes between the index and its records */
static void
cd_reserve(SiftColDeltaLog *l, int n)
{
	int			room = l->ix.room;

	index_reserve(&l->ix, n);
	if (l->ix.room != room)
		l->hdr = log_resize(l->hdr, sizeof(SiftColDeltaEntryHdr) * (Size) l->ix.room);
}

/* The records of page i of the arena from p (NULL: its first), into the log, which has room for them */
static void
cd_index_page(SiftColDeltaLog *l, int i, const uint8 *p)
{
	const char *page = sift_col_delta_chain_page(&l->chain, i);
	SiftColDeltaRecs recs;
	const uint8 *rec;

	sift_col_delta_recs_init_hdrs(&recs, p == NULL ? sift_col_delta_page_first(page) : p, sift_col_delta_page_end(page));
	for (; sift_col_delta_recs_next(&recs, &rec, &l->hdr[l->n]); l->n++)
		index_add(&l->ix, l->n, sift_col_delta_hdr_tid(&l->hdr[l->n]));
}

static void
cd_index(SiftColDeltaLog *l)
{
	int			nrecs = 0;

	for (int i = 0; i < l->chain.npages; i++)
		nrecs += cd_page_records(sift_col_delta_chain_page(&l->chain, i), NULL);
	cd_reserve(l, nrecs);
	for (int i = 0; i < l->chain.npages; i++)
	{
		CHECK_FOR_INTERRUPTS();
		cd_index_page(l, i, NULL);
	}
}

static void
cd_room_pages(SiftColDeltaLog *l, int npages)
{
	if (npages <= l->room)
		return;
	l->room = Max(npages, l->room + l->room / 2);
	l->chain.arena = repalloc(l->chain.arena, (Size) l->room * BLCKSZ);
	l->chain.blks = repalloc(l->chain.blks, sizeof(BlockNumber) * l->room);
}

/* The page of the chain the log holds as its newest is still that page with records after its own: the same page (its generation, depth and link), and its records the ones it held */
static bool
cd_same_head(const char *held, const char *now)
{
	const SiftColDeltaPageData *a = sift_col_delta_page_hdr(held),
			   *b = sift_col_delta_page_hdr(now);

	return SiftPageGetOpaque((Page) held)->gen == SiftPageGetOpaque((Page) now)->gen && a->chain_pages == b->chain_pages && a->prev_blk == b->prev_blk &&
		SiftPageGetUsed(now) >= SiftPageGetUsed(held) &&
		memcmp(sift_col_delta_page_first(held), sift_col_delta_page_first(now), sift_col_delta_page_end(held) - sift_col_delta_page_first(held)) == 0;
}

/* The newest page of the log as the chain has it now and the pages after it, read and checked; false when the chain is not the log's with pages added */
static bool
cd_read_newer(SiftColDeltaLog *l, const SiftColDeltaPageReader *reader, const SiftColDeltaDirEntry *ent, int npages, char *now)
{
	SiftColDeltaChain *c = &l->chain;
	int			held = c->npages;
	bool		same = true;

	for (int i = 0; i < held && same; i++)
		same = ent[i].blkno == c->blks[i];
	same = same && reader->read(reader->ctx, c->blks[held - 1], now) == NULL && sift_col_delta_page_check(now) == NULL &&
		cd_same_head(sift_col_delta_chain_page(c, held - 1), now);
	cd_room_pages(l, npages);
	for (int i = held; i < npages && same; i++)
	{
		char	   *dst = c->arena + (Size) i * BLCKSZ;

		same = reader->read(reader->ctx, ent[i].blkno, dst) == NULL && sift_col_delta_page_check(dst) == NULL &&
			sift_col_delta_check_link(dst, i + 1, ent[i - 1].blkno) == NULL;
		c->blks[i] = ent[i].blkno;
	}
	return same;
}

/*
 * The chain of the entry is the one the log holds with its newest page grown and pages after it: of an indexed chain the directory names the pages, the ones the log holds are the
 * first of them and the newest of those is the page it was, so the records of the log stay and only what the chain gained is read and indexed. Pages are only ever added to the
 * newest end of a chain, and a chain that was folded or rewritten is made of pages of other generations. The slot is the current memory context.
 */
static bool cd_entries_fit(uint32 npages, const SiftColDeltaDirEntry *ent);

static bool
cd_extend(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, Slot *s)
{
	SiftColDeltaLog *l = &s->log.cd;
	SiftColDeltaChain *c = &l->chain;
	const SiftColDeltaAnchor a = tv->col_delta;
	SiftColDeltaDiskReader d = {.rel = rel,.part_id = (uint32) entry->part_id};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&d);
	SiftColDeltaDirEntry *ent;
	BlockNumber *dir_blks;
	char	   *now;
	char	   *head;
	int			ndir,
				held = c->npages,
				had = SiftPageGetUsed(sift_col_delta_chain_page(c, held - 1)),
				nnew;

	if (!sift_col_delta_anchor_sane(&a) || (a.flags & SIFT_CDLA_INDEXED_DIR) == 0 || a.npages < held ||
		sift_col_delta_safe_cddir_entries(rel, entry->part_id, 0, &a, &ent, &dir_blks, &ndir) != NULL)
		return false;
	if (!cd_entries_fit(a.npages, ent))
	{
		pfree(ent);
		pfree(dir_blks);
		return false;
	}
	now = palloc(BLCKSZ);
	if (!cd_read_newer(l, &reader, ent, a.npages, now))
		return false;
	head = c->arena + (Size) (held - 1) * BLCKSZ;
	nnew = cd_page_records(now, (const uint8 *) SiftPageGetData(now) + had);
	for (int i = held; i < a.npages; i++)
		nnew += cd_page_records(sift_col_delta_chain_page(c, i), NULL);
	cd_reserve(l, l->n + nnew);
	memcpy(head, now, BLCKSZ);
	cd_index_page(l, held - 1, (const uint8 *) SiftPageGetData(head) + had);
	for (int i = held; i < a.npages; i++)
		cd_index_page(l, i, NULL);
	c->npages = c->nchain = a.npages;
#ifdef SIFT_TESTING
	sift_chain_cache_pages += a.npages - held + 1;
#endif
	if (c->dir_blks != NULL)
		pfree(c->dir_blks);
	c->dir_blks = dir_blks;
	c->ndir = ndir;
	s->stamp = stamp_of_page(sift_col_delta_chain_page(c, a.npages - 1), c->blks[a.npages - 1]);
	s->head_blk = entry->manifest_blk;
	s->manifest_gen = entry->manifest_gen;
	s->tail_blk = tv->tail_blk;
	s->tail_seq = tv->tail_seq;
	s->cd_head = a.delta_head_blkno;
	s->cd_npages = a.npages;
	pfree(now);
	pfree(ent);
	return true;
}

/* The log is the chain's as it is now: the same entry of the manifest, the same PartTail anchor (on standby / in-place), and the newest page as the stamp has it */
static bool
cd_hit(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, Slot *s, uint64 appends)
{
	PageStamp	now;

	if (s->head_blk != entry->manifest_blk || s->manifest_gen != entry->manifest_gen ||
		s->tail_blk != tv->tail_blk || s->tail_seq != tv->tail_seq ||
		tv->col_delta.delta_head_blkno != s->cd_head || tv->col_delta.npages != s->cd_npages)
		return false;
	if (s->counted && s->appends == appends && !RecoveryInProgress())
		return true;
	now = stamp_read(rel, s->stamp.blk);
	if (!stamp_same(&now, &s->stamp))
		return false;
	s->appends = appends;
	s->counted = true;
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
	if (anchor->npages <= SIFT_CDDIR_FLAT_PAGES)
		return true;
	if ((uint64) anchor->npages * BLCKSZ > budget)
		return false;
	if (anchor->npages <= budget / LOG_BYTES_PER_PAGE)
		return true;
	if ((anchor->flags & SIFT_CDLA_INDEXED_DIR) == 0)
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
	if (sift_col_delta_safe_cddir_entries(rel, entry->part_id, 0, anchor, &ent, &dir_blks, &ndir) != NULL)
		return false;
	fits = cd_entries_fit(anchor->npages, ent);
	pfree(ent);
	pfree(dir_blks);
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
	if (s != NULL && cd_hit(rel, entry, tv, s, appends))
	{
		SIFT_F2_GATE(SIFT_F2_GATE_CD_LOG);
		slot_touch(s);
		return &s->log.cd;
	}
	if (s != NULL)
	{
		s->ready = false;
		slot_touch(s);
		old = MemoryContextSwitchTo(s->cx);
		extended = cd_extend(rel, entry, tv, s);
		MemoryContextSwitchTo(old);
		if (extended)
		{
			s->ready = true;
			s->appends = appends;
			s->counted = true;
			slot_touch(s);
			sift_cache_resync_context(s->cx);
			if (sift_cache_limit_bytes() > 0 && sift_cache_commit())
				return &s->log.cd;
			{
				Slot		tmp = *s;

				dlist_delete(&s->lru);
				hash_search(slots, &tmp.key, HASH_REMOVE, NULL);
				return &uncached_install(&uncached_cd, &tmp)->log.cd;
			}
		}
		slot_drop(s);
	}
	SIFT_F2_GATE(SIFT_F2_GATE_CD_LOG);
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift cache f2 chain log");
	local = (Slot) {.key = key,.cx = cx,.relid = RelationGetRelid(rel),.relhash = sift_f2_rel_hash(rel)};
	SIFT_POINT("sift-col-delta-log-load");
	old = MemoryContextSwitchTo(cx);
	(void) sift_col_delta_read_captured_chain(rel, entry, tv, 0, NULL, &local.log.cd.chain);
	local.log.cd.room = local.log.cd.chain.npages;
#ifdef SIFT_TESTING
	sift_chain_cache_pages += local.log.cd.chain.npages;
#endif
	local.stamp = stamp_of_page(sift_col_delta_chain_page(&local.log.cd.chain, local.log.cd.chain.npages - 1),
								local.log.cd.chain.blks[local.log.cd.chain.npages - 1]);
	cd_index(&local.log.cd);
	MemoryContextSwitchTo(old);
	local.head_blk = entry->manifest_blk;
	local.manifest_gen = entry->manifest_gen;
	local.tail_blk = tv->tail_blk;
	local.tail_seq = tv->tail_seq;
	local.cd_head = tv->col_delta.delta_head_blkno;
	local.cd_npages = tv->col_delta.npages;
	local.appends = appends;
	local.counted = true;
	local.ready = true;
	s = chain_commit_or_uncached(&uncached_cd, &local);
	return &s->log.cd;
}

int
sift_col_delta_log_newest(const SiftColDeltaLog *l, uint64 tid)
{
	return index_newest(&l->ix, tid);
}

int
sift_col_delta_log_prev(const SiftColDeltaLog *l, int i)
{
	return l->ix.prev[i];
}

const SiftColDeltaEntryHdr *
sift_col_delta_log_hdr(const SiftColDeltaLog *l, int i)
{
	return &l->hdr[i];
}
