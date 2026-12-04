/*
 * col/f1/wbuf/batches.c - the rows of a write buffer as batches, one per superblock: built for promotion and checks, and kept by the backend
 * for the scans (a scan reads every record of the buffer, 5,000 instructions a row, on each query until the buffer is promoted)
 */
#include "postgres.h"
#include "storage/bufmgr.h"
#include "core/cmp.h"
#include "core/limits.h"
#include "core/f1/tomb/tomb.h"
#include "col/f1/wbuf/int.h"
#include "core/alloc_simd.h"
#include "core/cachebudget.h"
#include "core/memtrack.h"
#include "core/ring.h"

/* A live record kept for sorting: its payload is a copy in the arena of the read */
typedef struct Held
{
	SiftKey		key;
	ItemPointerData tid;
	uint32		seq;			/* order of reading, to keep the first record of a repeated TID */
	uint32		len;
	TransactionId xmin;
	uint8		xst;			/* XST_*: what was known of the inserter when the record was read */
	const uint8 *payload;
} Held;

typedef struct Fresh
{
	MemoryContext arena;		/* the payloads: records of any size at their size, as they come */
	Size		bytes;
	Held	   *held;
	int			nheld,
				cap;
} Fresh;

/* A page of a lane as the set read it: VACUUM flags the records of dead tuples in place, which a set that kept them cannot tell from the page it read */
typedef struct PageStamp
{
	BlockNumber blk;
	XLogRecPtr	lsn;
	Size		used;			/* the bytes of records read */
	uint32		dead;			/* the records flagged dead among them */
	uint32	   *dpos;			/* where each of them starts, ascending: the records flagged since are the ones at other places */
} PageStamp;

typedef struct StampList
{
	Relation	index;
	Size		hs;				/* the head of the pages of the buffer */
	MemoryContext cx;
	PageStamp  *p;
	int			n,
				cap;
	bool		stale;			/* a page the last read resumed had records flagged dead since its stamp */
} StampList;

#define SET_XOPEN			16

/* The batches of one write buffer and where the records they hold end in its lanes; the batches and the set are in cx */
typedef struct BatchSet
{
	MemoryContext cx;
	const SiftColSchema *schema;	/* what the batches point to: the caller's, until another scan comes */
	uint64		schema_hash;
	Oid			db;
	RelFileNumber rel;
	uint64		gen;
	uint64		serial;			/* the set among all the sets this backend made: what a cache of the scans names it by (a freed set's address can be reused, its serial not) */
	uint32		fills;			/* the times rows were added to it in place */
	uint32		dirver;			/* the version of the directory when the stamps were last checked: a VACUUM that flagged records moves it (sift_mops_bulkdelete) */
	WbufLane	lane[SIFT_LANES];
	StampList	stamp[SIFT_LANES];	/* the pages of each lane, in the order read */
	int			n,
				cap;
	SiftColBatch **b;			/* ascending superblock */
	int			refs;			/* the scans that hold the batches: the memory context that was given for them is alive */
	bool		kept;			/* in the cache of the backend */
	bool		dups;			/* a record repeated the address of another: a row the set lacks may be the one of a record that is live (set_settle) */
	uint64		used;
	Size		recbytes;		/* the bytes of records the batches were made from */
	/*
	 * Who inserted the rows of the batches: xtop the largest xid among the transactions that committed, xopen those that had not when their record
	 * was read (they may since), xbad a record that says nothing of its inserter or whose transaction did not commit. set_stamp turns that into the xid before which
	 * every inserter committed, or none.
	 */
	TransactionId xtop;
	TransactionId xlast;
	TransactionId xopen[SET_XOPEN];
	int			nopen;
	bool		xbad;
} BatchSet;

#define BATCH_SETS			4

/*
 * A set is kept for the next scan while the caches of the backend (sift.backend_cache_kb) have room for its context: the oldest sets and other cache entries go first, and a set
 * that does not fit alone is built for its scan and not kept. Not kept, a read decodes it again (11 K instructions a row).
 */
static MemoryContext sets_cxt;

static BatchSet *sets[BATCH_SETS];

static uint64 sets_serial;

#ifdef SIFT_TESTING
/* the set the last shared read used, for the tests that price the memory of a kept set */
static SiftWbufSetStats last_set;

void
sift_cwbuf_last_set(SiftWbufSetStats *out)
{
	*out = last_set;
}
#endif


static int
held_cmp(const void *a, const void *b)
{
	const Held *x = a,
			   *y = b;

	return x->key != y->key ? pg_cmp_u64(x->key, y->key) : pg_cmp_u32(x->seq, y->seq);
}

static void
fresh_add(void *arg, const RawRec *rec)
{
	Fresh	   *f = arg;
	uint8		st = wbuf_xst_of(rec->xmin);

	/* the tuple of a transaction that did not commit is seen by no one: VACUUM would take its entry out, and the set does not hold it */
	if (st == XST_ABORTED)
		return;
	if (f->nheld == f->cap)
		f->held = repalloc(f->held, (f->cap *= 2) * sizeof(Held));
	f->held[f->nheld] = (Held) {sift_key_from_tid((ItemPointer) &rec->tid), rec->tid, f->nheld, rec->len, rec->xmin, st, memcpy(MemoryContextAlloc(f->arena, rec->len), rec->payload, rec->len)};
	f->bytes += rec->len;
	f->nheld++;
}

/* Whether no record of the page, up to what the stamp read, was flagged dead since: its LSN is the stamp's (the pages of an index that is not WAL-logged keep theirs), or the dead are as many */
static bool
stamp_same(Relation index, Size hs, Page page, const PageStamp *st)
{
	return (PageGetLSN(page) == st->lsn && RelationNeedsWAL(index)) || wbuf_page_dead(index, hs, page, 0, st->used) == st->dead;
}

/* The records of the page that start in bytes from to upto and are flagged dead, added to those of the stamp */
static void
stamp_dead(StampList *sl, PageStamp *st, Page page, Size from, Size upto)
{
	uint32		n = wbuf_page_dead_list(sl->index, sl->hs, page, from, upto, NULL, NULL, 0);
	uint64	   *keys;

	if (n == 0)
		return;
	SIFT_REGROW_IN(sl->cx, st->dpos, (st->dead + n) * sizeof(uint32));
	keys = palloc(n * sizeof(uint64));
	(void) wbuf_page_dead_list(sl->index, sl->hs, page, from, upto, st->dpos + st->dead, keys, n);
	pfree(keys);
	st->dead += n;
}

/* A page the reader is about to read: the dead records are counted before the records are read, so one that dies in between is found by the next check */
static void
stamp_page(void *arg, BlockNumber blk, Page page, Size used)
{
	StampList  *sl = arg;
	PageStamp  *last = sl->n > 0 ? &sl->p[sl->n - 1] : NULL;

	if (last && last->blk == blk)
	{
		/* the page the last read ended in, with more records now. A read that skipped the check of the stamps (the version had not moved for its scan) has not looked at the ones before it */
		if (!stamp_same(sl->index, sl->hs, page, last))
			sl->stale = true;
		stamp_dead(sl, last, page, last->used, used);
		last->lsn = PageGetLSN(page);
		last->used = used;
		return;
	}
	if (sl->n == sl->cap)
		sift_regrow_safe(sl->cx, sl->p, sl->cap, sl->cap ? 2 * sl->cap : 16, sizeof(PageStamp));
	sl->p[sl->n] = (PageStamp) {blk, PageGetLSN(page), used, 0, NULL};
	stamp_dead(sl, &sl->p[sl->n++], page, 0, used);
}

/* The live records of the lanes after lane[], sorted by key; lane[] moves to where the reading ended, and the pages read are stamped in stamp[] (NULL: not) */
static void
fresh_read(SiftCWbufReader *r, WbufLane *lane, StampList *stamp, Fresh *f)
{
	bool		located = true;

	wbuf_xst_forget();
	f->cap = 256;
	f->nheld = 0;
	f->held = palloc(f->cap * sizeof(Held));
	f->arena = GenerationContextCreate(CurrentMemoryContext, "sift col write buffer records", 8192, 65536, 1048576);
	f->bytes = 0;
	/* a lane read before is read on from where it ended, which names its page: the header page is read only for a lane not yet located (its head is fixed at the creation of the buffer) */
	for (int l = 0; l < SIFT_LANES; l++)
		located &= BlockNumberIsValid(lane[l].blk);
	if (!located)
		wbuf_load_heads(r);
	for (int l = 0; l < SIFT_LANES; l++)
		if (BlockNumberIsValid(lane[l].blk) || BlockNumberIsValid(r->it.head[l]))
		{
			r->pagefn = stamp ? stamp_page : NULL;
			r->pagearg = stamp ? &stamp[l] : NULL;
			if (stamp)
			{
				stamp[l].index = r->cur.index;
				stamp[l].hs = r->hs;
				stamp[l].stale = false;
			}
			wbuf_read_lane(r, r->it.head[l], &lane[l], fresh_add, f);
		}
	r->pagefn = NULL;
	qsort(f->held, f->nheld, sizeof(Held), held_cmp);
}

/* Where the batch of superblock sb is, or would be, in s->b: the rows of a record come by key, so it is the last batch or the end but for a record that is out of order */
static int
set_find(const BatchSet *s, uint32 sb, bool *found)
{
	int			lo = 0,
				hi = s->n;

	if (s->n > 0 && s->b[s->n - 1]->sb <= sb)
		lo = s->n - (s->b[s->n - 1]->sb == sb);
	else
		SIFT_BISECT(int, m, lo, hi, s->b[m]->sb < sb);
	*found = lo < s->n && s->b[lo]->sb == sb;
	return lo;
}

/*
 * Adds the rows of f to the batches of s, a repeated TID once (the first record). False, with s half filled, when a row does not come after
 * the last of its superblock's batch: the TID of a row that is already there (the record of a tuple VACUUM removed, flagged dead after it was
 * read, and the new tuple that took its address) or one below it, which a batch cannot take in place.
 */
/* A record is in the set: its inserter is accounted for */
static void
set_note(BatchSet *s, const Held *h)
{
	if (s->xbad)
		return;
	/* before the xlast shortcut: xlast starts as InvalidTransactionId, which the first record without an inserter would match */
	if (h->xst == XST_NONE)
	{
		s->xbad = true;
		return;
	}
	if (h->xmin == s->xlast)
		return;
	s->xlast = h->xmin;
	if (h->xst == XST_COMMITTED)
	{
		if (!TransactionIdIsValid(s->xtop) || TransactionIdFollows(h->xmin, s->xtop))
			s->xtop = h->xmin;
	}
	else if (h->xst == XST_OPEN)
	{
		for (int i = 0; i < s->nopen; i++)
			if (s->xopen[i] == h->xmin)
				return;
		if (s->nopen == SET_XOPEN)
			s->xbad = true;
		else
			s->xopen[s->nopen++] = h->xmin;
	}
	else
		s->xbad = true;
}

/* The xid before which every transaction that inserted a row of the set committed, now; InvalidTransactionId when one has not or never will, or the set has no row */
static TransactionId
set_stamp(BatchSet *s)
{
	TransactionId top;

	wbuf_xst_forget();
	for (int i = 0; i < s->nopen && !s->xbad;)
	{
		TransactionId x = s->xopen[i];

		uint8		st = wbuf_xst_of(x);

		if (st == XST_COMMITTED)
		{
			if (!TransactionIdIsValid(s->xtop) || TransactionIdFollows(x, s->xtop))
				s->xtop = x;
			s->xopen[i] = s->xopen[--s->nopen];
		}
		else if (st == XST_OPEN)
			return InvalidTransactionId;
		else
			s->xbad = true;
	}
	if (s->xbad || !TransactionIdIsValid(s->xtop))
		return InvalidTransactionId;
	top = s->xtop;
	TransactionIdAdvance(top);
	return top;
}

static void
batch_drop_image(SiftColBatch *b)
{
	if (b->image == NULL)
		return;
	pfree(b->image->buf);
	pfree(b->image->zones);
	pfree(b->image);
	b->image = NULL;
}

static bool
set_fill(BatchSet *s, SiftCWbufReader *r, const Fresh *f)
{
	SiftColRow	row;

	s->recbytes += f->bytes;
	for (int i = 0; i < f->nheld; i++)
	{
		const Held *h = &f->held[i];
		uint32		sb = sift_block_sb(sift_key_block(h->key));
		bool		found;
		int			pos;
		SiftColBatch *b;
		RawRec		rec;

		if (i > 0 && h->key == f->held[i - 1].key)
		{
			s->dups = true;
			continue;
		}
		pos = set_find(s, sb, &found);
		if (found)
		{
			b = s->b[pos];
			if (b->nrows > 0 && h->key <= b->keys[b->nrows - 1])
				return false;
		}
		else
		{
			b = sift_cbatch_create(s->cx, s->schema);
			sift_cbatch_reset(b, sb);
			if (s->n == s->cap)
				sift_regrow_safe(s->cx, s->b, s->cap, s->cap ? 2 * s->cap : 8, sizeof(SiftColBatch *));
			memmove(&s->b[pos + 1], &s->b[pos], (s->n - pos) * sizeof(SiftColBatch *));
			s->b[pos] = b;
			s->n++;
		}
		batch_drop_image(b);
		set_note(s, h);
		rec = (RawRec) {.tid = h->tid,.xmin = h->xmin,.payload = h->payload,.len = h->len};
		wbuf_decode_row(r, &rec, &row);
		sift_cbatch_add(b, &row);
	}
	return true;
}

static void
lanes_unread(WbufLane *lane)
{
	for (int l = 0; l < SIFT_LANES; l++)
		lane[l] = (WbufLane) {InvalidBlockNumber, 0};
}

/*
 * Who inserted the records of f (col/f1/xstamp.h): the transactions that committed did so before the xid one past the largest xmin of all of them, and those that had not finished
 * when the records were read are the ones the stamp waits for. No stamp (top invalid) when a record has no xmin (the row of a speculative insertion, of an index without track_changes, of a buffer written before
 * the xmin was kept), or there are more of them than a stamp holds. A segment made of these rows says so with SIFT_SEG_XSTAMP, or SIFT_SEG_XPENDING while some have not finished.
 */
static void
fresh_stamp(const Fresh *f, SiftXWait *w)
{
	*w = (SiftXWait) {InvalidTransactionId};
	for (int i = 0; i < f->nheld; i++)
	{
		const Held *h = &f->held[i];

		if ((h->xst != XST_COMMITTED && h->xst != XST_OPEN) || (h->xst == XST_OPEN && !sift_xwait_note(w, h->xmin)))
		{
			w->top = InvalidTransactionId;
			return;
		}
		if (!TransactionIdIsValid(w->top) || TransactionIdFollows(h->xmin, w->top))
			w->top = h->xmin;
	}
}

uint64
sift_cwbuf_inserted_since(Relation index, const SiftSegEntry *entry, const SiftColSchema *schema, TransactionId x)
{
	MemoryContext tmp = AllocSetContextCreate(CurrentMemoryContext, "sift col write buffer inserters", ALLOCSET_DEFAULT_SIZES);
	MemoryContext old = MemoryContextSwitchTo(tmp);
	SiftCWbufReader *r = sift_cwbuf_open(index, entry, schema, tmp);
	WbufLane	lane[SIFT_LANES];
	Fresh		f;
	uint64		since = 0;

	lanes_unread(lane);
	fresh_read(r, lane, NULL, &f);
	for (int i = 0; i < f.nheld; i++)
		since += f.held[i].xst == XST_NONE || !TransactionIdIsValid(f.held[i].xmin) || TransactionIdFollowsOrEquals(f.held[i].xmin, x);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(tmp);
	return since;
}

typedef struct KeyRead
{
	uint64		page_recs;
	uint64		read_recs;
	uint64		decoded;
} KeyRead;

/* The records of the buffer (those on the pages that meet keys, when it is given), as batches in mcxt; *kr what the reader went through */
static SiftColBatch **
batches_read(Relation index, const SiftSegEntry *entry, const SiftColSchema *schema, const SiftCWbufKeys *keys, MemoryContext mcxt, int *n, SiftXWait *stamp, TransactionId *scan_stamp,
			 KeyRead *kr)
{
	MemoryContext tmp = AllocSetContextCreate(CurrentMemoryContext, "sift col write buffer batches", ALLOCSET_DEFAULT_SIZES);
	MemoryContext old = MemoryContextSwitchTo(tmp);
	SiftMemTracker mt_col_write_buffer;

	sift_mem_init_sub(&mt_col_write_buffer, "col_write_buffer", tmp, false, 96 * 1024 * 1024);
	SiftCWbufReader *r = sift_cwbuf_open(index, entry, schema, tmp);
	BatchSet	s = {.cx = mcxt,.schema = schema};
	WbufLane	lane[SIFT_LANES];
	Fresh		f;

	if (keys)
		wbuf_reader_keys(r, keys);
	lanes_unread(lane);
	fresh_read(r, lane, NULL, &f);
	if (!set_fill(&s, r, &f))
		SIFT_CORRUPT(index, "A write buffer record of segment %llu repeats an address.", (unsigned long long) entry->gen);
	if (stamp)
		fresh_stamp(&f, stamp);
	if (scan_stamp)
		*scan_stamp = set_stamp(&s);
	*kr = (KeyRead) {r->page_recs, r->read_recs, f.nheld};
	sift_mem_assert_within(&mt_col_write_buffer);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(tmp);
	*n = s.n;
	return s.b;
}

SiftColBatch **
sift_cwbuf_batches(Relation index, const SiftSegEntry *entry, const SiftColSchema *schema, MemoryContext mcxt, int *n, SiftXWait *stamp)
{
	KeyRead		kr;

	return batches_read(index, entry, schema, NULL, mcxt, n, stamp, NULL, &kr);
}

/* The last scan that held the set is over; a set that left the cache goes with it */
static void
set_release(void *arg)
{
	BatchSet   *s = arg;

	if (--s->refs == 0 && !s->kept)
		MemoryContextDelete(s->cx);
}

static void
set_drop(BatchSet *s)
{
	for (int i = 0; i < BATCH_SETS; i++)
		if (sets[i] == s)
			sets[i] = NULL;
	s->kept = false;
	if (s->refs == 0)
		sift_cache_delete_context(s->cx);
}

static BatchSet *
set_victim(void)
{
	BatchSet   *lru = NULL;

	for (int i = 0; i < BATCH_SETS; i++)
		if (sets[i] && sets[i]->refs == 0 && (lru == NULL || sets[i]->used < lru->used))
			lru = sets[i];
	return lru;
}

static uint64
sets_oldest(void)
{
	BatchSet   *s = set_victim();

	return s ? s->used : UINT64_MAX;
}

static bool
sets_evict_one(void)
{
	BatchSet   *s = set_victim();

	if (s == NULL)
		return false;
	set_drop(s);
	return true;
}

static void
sets_evict_all(void)
{
	while (sets_evict_one())
		;
}

static const SiftCacheKind sets_kind = {"col_wbuf_batches", sets_oldest, sets_evict_one, sets_evict_all};

static BatchSet *
set_new(Relation index, const SiftSegEntry *entry, const SiftColSchema *schema, uint32 dirver)
{
	MemoryContext cx;
	BatchSet   *s;

	if (sets_cxt == NULL)
	{
		sets_cxt = sift_cache_create_context("sift cache write buffer batches");
		sift_cache_register(&sets_kind);
	}
	/* in the context of the read until it is filled (set_current): a read that fails leaves no set under the cache */
	cx = AllocSetContextCreate(CurrentMemoryContext, "sift cache write buffer batch set", 8 * 1024, 8 * 1024, 64 * 1024);
	s = MemoryContextAllocZero(cx, sizeof(BatchSet));
	s->cx = cx;
	s->schema = schema;
	s->schema_hash = schema->hash;
	s->db = index->rd_locator.dbOid;
	s->rel = index->rd_locator.relNumber;
	s->gen = entry->gen;
	s->serial = ++sets_serial;
	s->dirver = dirver;
	lanes_unread(s->lane);
	for (int l = 0; l < SIFT_LANES; l++)
		s->stamp[l].cx = cx;
	return s;
}

typedef struct DeadKeys
{
	uint64	   *k;
	int			n,
				cap;
} DeadKeys;

/*
 * The keys of the records of the page flagged dead since the stamp, added to dk, and the stamp brought up to date. False when the page lost a flag it had: the stamp tells nothing then.
 */
static bool
stamp_new_dead(Relation index, Page page, PageStamp *st, StampList *sl, DeadKeys *dk)
{
	uint32		n = wbuf_page_dead_list(index, sl->hs, page, 0, st->used, NULL, NULL, 0);
	uint32	   *pos;
	uint64	   *key;
	uint32		old = 0;

	if (n < st->dead)
		return false;
	pos = palloc(Max(n, 1) * sizeof(uint32));
	key = palloc(Max(n, 1) * sizeof(uint64));
	(void) wbuf_page_dead_list(index, sl->hs, page, 0, st->used, pos, key, n);
	for (uint32 i = 0; i < n; i++)
	{
		if (old < st->dead && st->dpos[old] == pos[i])
		{
			old++;
			continue;
		}
		if (dk->n == dk->cap)
			SIFT_REGROW_IN(CurrentMemoryContext, dk->k, (dk->cap = dk->cap ? 2 * dk->cap : 64) * sizeof(uint64));
		dk->k[dk->n++] = key[i];
	}
	pfree(key);
	if (old != st->dead)
	{
		pfree(pos);
		return false;
	}
	if (n > st->dead)
	{
		SIFT_REGROW_IN(sl->cx, st->dpos, n * sizeof(uint32));
		memcpy(st->dpos, pos, n * sizeof(uint32));
		st->dead = n;
	}
	pfree(pos);
	return true;
}

static int
key_cmp(const void *a, const void *b)
{
	return pg_cmp_u64(*(const uint64 *) a, *(const uint64 *) b);
}

/*
 * The rows of the records flagged dead since the set read them, marked dead in their batches (no scan holds the set): the batches and their unit images stay as they are, and
 * the readers skip the rows (sift_cbatch_dead). The set is another one to what is kept of it (orders made from its rows are made again).
 */
static void
set_forget(BatchSet *s, const uint64 *keys, int n)
{
	for (int i = 0; i < n;)
	{
		uint32		sb = sift_block_sb(sift_key_block(keys[i]));
		int			j = i;
		bool		found;
		int			pos;

		while (j < n && sift_block_sb(sift_key_block(keys[j])) == sb)
			j++;
		pos = set_find(s, sb, &found);
		if (found)
			sift_cbatch_mark_dead(s->b[pos], keys + i, j - i);
		i = j;
	}
	s->serial = ++sets_serial;
}

/*
 * Whether the set still holds what the buffer does: a record it holds may have been flagged dead since it read it (VACUUM flags them in place, and the heap tuple address may then be
 * reused, so the row of the set would answer for another tuple; the fold of the marks of the log flags those whose tuple every snapshot sees as dead). Only a page whose LSN moved is
 * counted again (the pages of an index that is not WAL-logged keep theirs). The rows of the records flagged since are marked dead in the batches, unless the set cannot tell what a row
 * stands for (a repeated address), is held by a scan or holds more of the dead than of the live: false then, and the caller reads the buffer again.
 */
static bool
set_settle(BatchSet *s, Relation index)
{
	DeadKeys	dk = {0};
	uint64		rows = 0,
				dead = 0;

	for (int l = 0; l < SIFT_LANES; l++)
		for (int i = 0; i < s->stamp[l].n; i++)
		{
			PageStamp  *st = &s->stamp[l].p[i];
			Buffer		buf = sift_lane_read_locked(index, st->blk, BUFFER_LOCK_SHARE);
			Page		page;
			bool		ok = true;

			sift_store_check_page(index, buf, SIFT_PT_WBUFDATA, s->gen);
			page = BufferGetPage(buf);
			if (!stamp_same(index, s->stamp[l].hs, page, st))
				ok = stamp_new_dead(index, page, st, &s->stamp[l], &dk);
			st->lsn = PageGetLSN(page);
			UnlockReleaseBuffer(buf);
			if (!ok)
				return false;
		}
	if (dk.n == 0)
		return true;
	if (s->dups || s->refs > 0)
		return false;
	/* a set that holds more of the dead than of the live is read again: the rows are not kept for the next scan to skip */
	for (int i = 0; i < s->n; i++)
	{
		rows += s->b[i]->nrows;
		dead += s->b[i]->ndead;
	}
	if (dead + dk.n > rows / 2 + 1024)
		return false;
	qsort(dk.k, dk.n, sizeof(uint64), key_cmp);
	set_forget(s, dk.k, dk.n);
	return true;
}

/* The set of this buffer that this backend keeps */
static BatchSet *
set_kept_for(Relation index, const SiftSegEntry *entry)
{
	for (int i = 0; i < BATCH_SETS; i++)
		if (sets[i] && sets[i]->rel == index->rd_locator.relNumber && sets[i]->db == index->rd_locator.dbOid && sets[i]->gen == entry->gen)
			return sets[i];
	return NULL;
}

/* The index is built again: in its truncated file (ON COMMIT DELETE ROWS, a TRUNCATE in the transaction that made it) the generations of its buffers start again */
void
sift_cwbuf_batches_forget(Relation index)
{
	for (int i = 0; i < BATCH_SETS; i++)
		if (sets[i] && sets[i]->rel == index->rd_locator.relNumber && sets[i]->db == index->rd_locator.dbOid)
			set_drop(sets[i]);
}

/* The kept set s brought to the end of the buffer with the rows read since; false when it is to be built again (the caller drops it) */
static bool
set_refresh(BatchSet *s, SiftCWbufReader *r, Relation index, const SiftSegEntry *entry, const SiftColSchema *schema, uint32 dirver)
{
	WbufLane	lane[SIFT_LANES];
	Fresh		f;

	/* no scan holds the set but one that is over, whose schema may be gone */
	if (s->schema != schema)
	{
		for (int i = 0; i < s->n; i++)
			s->b[i]->schema = schema;
		s->schema = schema;
	}
	/* the version was read before any page of this read: a flag set after it moves the version, and one set before it is in the pages */
	if (s->dirver != dirver)
	{
		if (!set_settle(s, index))
			return false;
		s->dirver = Max(s->dirver, dirver);
	}
	memcpy(lane, s->lane, sizeof(lane));
	fresh_read(r, lane, s->stamp, &f);
	for (int l = 0; l < SIFT_LANES; l++)
		if (s->stamp[l].stale)
			return false;
	if (f.nheld == 0)
		return true;
	if (s->refs > 0 || !set_fill(s, r, &f))
		return false;
	memcpy(s->lane, lane, sizeof(lane));
	s->fills++;
	sift_cwbuf_decoded_note(index, entry->gen, f.nheld);
	return true;
}

/* The batches of the write buffer at its end now. Built with the rows read since the last scan of this backend when nothing else holds them, else built again. */
static BatchSet *
set_current(Relation index, const SiftSegEntry *entry, const SiftColSchema *schema, uint32 dirver, MemoryContext tmp)
{
	SiftCWbufReader *r = wbuf_open_lazy(index, entry, schema, tmp);
	BatchSet   *s = set_kept_for(index, entry);
	Fresh		f;

	if (s && (s->schema_hash != schema->hash || (s->refs > 0 && s->schema != schema)))
	{
		set_drop(s);
		s = NULL;
	}
	if (s)
	{
		volatile bool kept = false;

		/* a read that fails halfway leaves the set half brought up to date: it goes */
		PG_TRY();
		{
			kept = set_refresh(s, r, index, entry, schema, dirver);
		}
		PG_CATCH();
		{
			set_drop(s);
			PG_RE_THROW();
		}
		PG_END_TRY();
		if (kept)
			return s;
		set_drop(s);
	}
	s = set_new(index, entry, schema, dirver);
	fresh_read(r, s->lane, s->stamp, &f);
	if (!set_fill(s, r, &f))
		SIFT_CORRUPT(index, "A write buffer record of segment %llu repeats an address.", (unsigned long long) entry->gen);
	sift_cwbuf_decoded_note(index, entry->gen, f.nheld);
	MemoryContextSetParent(s->cx, sets_cxt);
	return s;
}

/*
 * The rows of the write buffer, for a scan: the batches of sift_cwbuf_batches, kept by this backend, so that a later scan reads only the records appended
 * since (the lanes are append-only) and a scan with nothing new reads no record. The batches are the cache's, not mcxt's, and are not to be changed; they
 * live until the last scan that was given them is over (mcxt is reset or deleted). A set that holds a record VACUUM flagged dead since is built again (the
 * address of the dead tuple may be reused); a scan that holds a set keeps its copy, which it checks against the heap.
 */
SiftColBatch **
sift_cwbuf_batches_shared(Relation index, const SiftSegEntry *entry, const SiftColSchema *schema, uint32 dirver, MemoryContext mcxt, int *n, SiftCWbufToken *tok,
						  TransactionId *stamp)
{
	MemoryContextCallback *cb = MemoryContextAlloc(mcxt, sizeof(MemoryContextCallback));	/* first: nothing fails between the set's coming under the cache and its release callback */
	MemoryContext tmp = AllocSetContextCreate(CurrentMemoryContext, "sift col write buffer batches", ALLOCSET_DEFAULT_SIZES);
	MemoryContext old = MemoryContextSwitchTo(tmp);
	BatchSet   *s = set_current(index, entry, schema, dirver, tmp);
	SiftColBatch **out;

	MemoryContextSwitchTo(old);
	MemoryContextDelete(tmp);
	if (!s->kept && s->n > 0)
	{
		int			slot = 0;

		for (int i = 0; i < BATCH_SETS; i++)
			if (sets[i] == NULL)
			{
				slot = i;
				break;
			}
			else if (sets[slot] != NULL && sets[i]->used < sets[slot]->used)
				slot = i;
		if (sets[slot])
			set_drop(sets[slot]);
		sets[slot] = s;
		s->kept = true;
		s->refs++;
		if (!sift_cache_commit())
		{
			sets[slot] = NULL;
			s->kept = false;
		}
		s->refs--;
	}
	*cb = (MemoryContextCallback) {set_release, s};
	MemoryContextRegisterResetCallback(mcxt, cb);
	s->refs++;
#ifdef SIFT_TESTING
	{
		int64		rows = 0;

		for (int i = 0; i < s->n; i++)
			rows += s->b[i]->nrows;
		last_set = (SiftWbufSetStats) {rows, (int64) MemoryContextMemAllocated(s->cx, true), (int64) MemoryContextMemAllocated(s->cx, true), (int64) s->recbytes, s->kept, s->n};
	}
#endif
	s->used = sift_cache_tick();
	if (stamp)
		*stamp = set_stamp(s);
	*n = s->n;
	if (tok)
		*tok = (SiftCWbufToken) {s->serial, s->fills};
	out = MemoryContextAlloc(mcxt, Max(s->n, 1) * sizeof(SiftColBatch *));
	/* b is NULL until the first batch is added: memcpy takes no NULL source, not even for zero bytes */
	if (s->n > 0)
		memcpy(out, s->b, s->n * sizeof(SiftColBatch *));
	return out;
}

/*
 * The buffers this backend has read for some keys, and what those reads decoded, in records of the pages they read: the rule that says when the whole buffer is worth reading for the next. A read
 * of keys decodes the rows of the pages that meet them each time it is made (the set it builds is not kept), a read of the whole buffer decodes all of them once and the kept set serves the
 * reads after it, so the reads of keys stay while what they have decoded, and the next as much as the last, is less than the buffer holds (what is paid on them is never more than one whole
 * read), and a buffer whose pages the first read finds half or more of to hold the keys is read whole at once.
 */
typedef struct KeyReads
{
	Oid			db;
	RelFileNumber rel;
	uint64		gen;
	uint64		spent;
	uint64		last;
	uint64		recs;
	uint64		used;
} KeyReads;

#define KEY_READS	4

static KeyReads key_reads[KEY_READS];

static uint64 key_reads_clock;

static KeyReads *
key_reads_find(Relation index, const SiftSegEntry *entry)
{
	for (int i = 0; i < KEY_READS; i++)
		if (key_reads[i].gen == entry->gen && key_reads[i].rel == index->rd_locator.relNumber && key_reads[i].db == index->rd_locator.dbOid)
			return &key_reads[i];
	return NULL;
}

static void
key_reads_add(Relation index, const SiftSegEntry *entry, const KeyRead *kr)
{
	KeyReads   *k = key_reads_find(index, entry);

	if (k == NULL)
	{
		k = &key_reads[0];
		for (int i = 1; i < KEY_READS; i++)
			if (key_reads[i].used < k->used)
				k = &key_reads[i];
		*k = (KeyReads) {.db = index->rd_locator.dbOid,.rel = index->rd_locator.relNumber,.gen = entry->gen};
	}
	k->spent += kr->read_recs;
	k->last = kr->read_recs;
	k->recs = kr->page_recs;
	k->used = ++key_reads_clock;
}


/* The buffers this backend has written last: it is a session that reads them again, and its set is kept up to date by its own appends, so it reads them whole */
typedef struct Written
{
	Oid			db;
	RelFileNumber rel;
	uint64		gen;
} Written;

#define WRITTEN	4

static Written written[WRITTEN];

static SiftRing written_ring;

void
wbuf_note_written(Relation index, uint64 gen)
{
	Written		w = {index->rd_locator.dbOid, index->rd_locator.relNumber, gen};

	for (int i = 0; i < WRITTEN; i++)
		if (memcmp(&written[i], &w, sizeof(w)) == 0)
			return;
	written[SIFT_RING_SLOT(written_ring, WRITTEN)] = w;
}

static bool
written_here(Relation index, const SiftSegEntry *entry)
{
	for (int i = 0; i < WRITTEN; i++)
		if (written[i].gen == entry->gen && written[i].rel == index->rd_locator.relNumber && written[i].db == index->rd_locator.dbOid)
			return true;
	return false;
}

#ifdef SIFT_TESTING
void
sift_cwbuf_key_reads_reset(void)
{
	memset(key_reads, 0, sizeof(key_reads));
	memset(written, 0, sizeof(written));
}
#endif

/* Whether the read of keys the buffer is to have is whole: the pages that meet the keys hold more than half of the records (the first read: a read of keys that decodes that much is followed by a whole one that costs the rest, and the two cost more than the whole read), or the reads of keys have spent what a whole read would */
static bool
key_read_whole(Relation index, const SiftSegEntry *entry, const SiftColSchema *schema, const SiftCWbufKeys *keys)
{
	const KeyReads *k = key_reads_find(index, entry);
	MemoryContext tmp;
	MemoryContext old;
	SiftCWbufReader *r;
	bool		whole;

	if (k != NULL)
		return k->spent + k->last >= k->recs;
	tmp = AllocSetContextCreate(CurrentMemoryContext, "sift col write buffer plan", ALLOCSET_DEFAULT_SIZES);
	old = MemoryContextSwitchTo(tmp);
	r = sift_cwbuf_open(index, entry, schema, tmp);
	wbuf_reader_keys(r, keys);
	wbuf_keys_plan(r);
	whole = r->read_recs * 2 > r->page_recs;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(tmp);
	return whole;
}

SiftColBatch **
sift_cwbuf_batches_keys(Relation index, const SiftSegEntry *entry, const SiftColSchema *schema, uint32 dirver, const SiftCWbufKeys *keys, MemoryContext mcxt, int *n,
						SiftCWbufToken *tok, TransactionId *stamp, bool *partial)
{
	SiftColBatch **out;
	KeyRead		kr;

	*partial = false;
	if (keys == NULL || entry->format < SIFT_COL_FORMAT_WBUFKEY || set_kept_for(index, entry) != NULL || written_here(index, entry) || key_read_whole(index, entry, schema, keys))
		return sift_cwbuf_batches_shared(index, entry, schema, dirver, mcxt, n, tok, stamp);
	*partial = true;
	out = batches_read(index, entry, schema, keys, mcxt, n, NULL, stamp, &kr);
	sift_cwbuf_decoded_note(index, entry->gen, kr.decoded);
	key_reads_add(index, entry, &kr);
	if (tok)
		*tok = (SiftCWbufToken) {0, 0};
	return out;
}
