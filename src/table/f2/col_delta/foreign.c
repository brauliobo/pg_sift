/*
 * table/f2/col_delta/foreign.c - what a modify asks of a column delta chain that is too long to keep whole in the cache of the chains (f2_chain_cache.h).
 *
 * The records that matter to a modify are the ones whose writer is not past every snapshot of the backend (TransactionXmin): another transaction's say that the row changed under it, and
 * the transaction's own that a later command of it meets the row it changed (TM_SelfModified, its xmin and cmin). A writer older than the oldest transaction a snapshot of the backend can
 * see is committed for all of them or never visible, and a modify finds the same without its record. The log keeps what a modify reads of the headers of those records, a run of them
 * for the records a writer wrote for rows a step apart (a statement that patches a million rows, or every fourth one, writes a few runs a page, not a million records), and follows the chain
 * from one statement to the next: it reads the pages the chain gained and merges the watched granule's records into the ones it has.
 *
 * check-memory: allow-allocs the log holds the runs of the records of the writers a snapshot may still tell apart, which is the chain written since the oldest running transaction began, and the budget of core/cachebudget.h bounds it
 */
#include "postgres.h"

#include "access/xact.h"
#include "lib/ilist.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "core/cachebudget.h"
#include "core/compat.h"
#include "core/f2/col_delta_anchor.h"
#include "core/granule_rows.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "table/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/io.h"
#include "table/f2/chain_cache.h"

/* Records a writer wrote one after the other for rows a step apart in a granule and in the addresses: record k of the run is the one of row ordinal + k * step at tid + k * step, its seq is seq + k */
typedef struct ForeignRun
{
	uint64		tid;
	uint64		seq;			/* the larger, the newer the record */
	uint64		part_gen;
	uint32		granule_id;
	TransactionId xmin;
	CommandId	cid;
	uint16		row_ordinal;
	uint16		len;
	uint16		step;			/* 0 while the run has one record */
} ForeignRun;

typedef struct ForeignKey
{
	uint64		part_id;
	uint64		part_gen;
	RelFileLocator loc;
	uint32		granule;
} ForeignKey;

typedef struct ForeignLog
{
	ForeignKey	key;
	dlist_node	lru;
	MemoryContext cx;
	SiftColDeltaWatch watch;	/* the pages of the chain the log has read */
	uint64		appends;
	TransactionId xmin;
	bool		counted;
	uint64		seq;
	bool		following;		/* a read of the chain began and did not end (a cancel, out of memory): the records and the watch are not the chain's */
	int			n;
	int			cap;
	ForeignRun *runs;			/* ascending by (tid, seq) of their first record */
	uint32		maxspan;		/* no run covers more addresses */
	uint64		tick;
} ForeignLog;

static MemoryContext foreign_cx = NULL;
static HTAB *logs;
static dlist_head foreign_lru = DLIST_STATIC_INIT(foreign_lru);
static ForeignLog *flog;		/* the log being read */

static int
run_cmp(const void *a, const void *b)
{
	const ForeignRun *x = a,
			   *y = b;

	if (x->tid != y->tid)
		return x->tid < y->tid ? -1 : 1;
	return x->seq < y->seq ? -1 : x->seq > y->seq;
}

/* ---- the log, a cache of the backend ---- */

static void
log_drop(ForeignLog *l)
{
	if (flog == l)
		flog = NULL;
	if (l->cx != NULL)
		sift_cache_delete_context(l->cx);
	dlist_delete(&l->lru);
	hash_search(logs, &l->key, HASH_REMOVE, NULL);
}

static ForeignLog *
log_lru(void)
{
	dlist_iter	it;

	dlist_foreach(it, &foreign_lru)
	{
		ForeignLog *l = dlist_container(ForeignLog, lru, it.cur);

		if (l != flog || !sift_cache_used_in_xact(l->tick))
			return l;
	}
	return NULL;
}

static uint64
foreign_oldest(void *ctx pg_attribute_unused())
{
	ForeignLog *l = log_lru();

	return l != NULL ? l->tick : UINT64_MAX;
}

static bool
foreign_evict_one(void *ctx pg_attribute_unused())
{
	ForeignLog *l = log_lru();

	if (l != NULL)
		log_drop(l);
	return l != NULL;
}

void
sift_col_delta_foreign_forget(const RelFileLocator *loc)
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &foreign_lru)
	{
		ForeignLog *l = dlist_container(ForeignLog, lru, it.cur);

		if (RelFileLocatorEquals(l->key.loc, *loc))
			log_drop(l);
	}
}

static const SiftCacheKind foreign_kind = {"table_f2_col_delta_foreign_log", foreign_oldest, foreign_evict_one, NULL};

static void
log_open(Relation rel, uint64 part_id, const SiftColDeltaTarget *t)
{
	ForeignKey	key = {.part_id = part_id,.part_gen = t->part_gen,.loc = rel->rd_locator,.granule = t->granule_id};
	bool		found;

	if (foreign_cx == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(ForeignKey),.entrysize = sizeof(ForeignLog)};

		foreign_cx = sift_cache_create_context("sift cache f2 column delta foreign log");
		ctl.hcxt = foreign_cx;
		logs = hash_create("sift f2 column delta foreign logs", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		sift_cache_register(&foreign_kind);
	}
	flog = hash_search(logs, &key, HASH_ENTER, &found);
	if (!found)
	{
		*flog = (ForeignLog) {.key = key};
		dlist_push_tail(&foreign_lru, &flog->lru);
	}
	if (flog->cx == NULL)
		flog->cx = sift_cache_create_context_in(foreign_cx, "sift cache f2 column delta foreign log entry");
	dlist_move_tail(&foreign_lru, &flog->lru);
}

static void
log_reset(void)
{
	flog->n = 0;
	flog->seq = 0;
	flog->maxspan = 0;
	sift_col_delta_watch_reset(&flog->watch);
}

/* ---- what the log keeps of a record ---- */

/* RecentXmin is the xmin of the newest snapshot, a catalog one included: past it, a writer may still be running for the snapshot of a REPEATABLE READ transaction */
static bool
writer_settled(TransactionId xmin)
{
	return TransactionIdPrecedes(xmin, TransactionXmin);
}

/* The list of runs that grows asks the budget for the room first: the other caches give theirs back before the log passes the limit, which it does alone for the statement that needs it */
static void
runs_push(const ForeignRun *r)
{
	if (flog->n == flog->cap)
	{
		Size		had = sizeof(ForeignRun) * flog->cap;

		flog->cap = Max(64, flog->cap * 2);
		(void) sift_cache_room(sizeof(ForeignRun) * flog->cap - had);
		flog->runs = flog->runs == NULL ? MemoryContextAlloc(flog->cx, sizeof(ForeignRun) * flog->cap) : repalloc(flog->runs, sizeof(ForeignRun) * flog->cap);
	}
	flog->runs[flog->n++] = *r;
}

/* The step of record h after the first of run r: the run's, or the distance of the two when the run has one record (0 when h is not after it) */
static uint64
run_step_to(const ForeignRun *r, const SiftColDeltaEntryHdr *h)
{
	uint64		tid = sift_col_delta_hdr_tid(h);

	return r->step > 0 ? r->step : tid > r->tid ? tid - r->tid : 0;
}

/* Whether record h, number seq of the chain, is the next one of run r: its start key stays, so the order of the runs holds */
static bool
run_continues(const ForeignRun *r, const SiftColDeltaEntryHdr *h, uint64 seq)
{
	uint64		step = run_step_to(r, h);

	return r->len < PG_UINT16_MAX && step > 0 && (uint64) r->len * step < SIFT_GRANULE_ROWS && r->seq + r->len == seq && r->tid + r->len * step == sift_col_delta_hdr_tid(h) &&
		r->row_ordinal + r->len * step == h->row_ordinal && r->part_gen == h->part_gen && r->granule_id == h->granule_id && r->xmin == h->xmin && r->cid == h->cid;
}

static void
log_keep(const SiftColDeltaEntryHdr *h, uint64 seq)
{
	ForeignRun *last = flog->n > 0 ? &flog->runs[flog->n - 1] : NULL;

	if (last != NULL && run_continues(last, h, seq))
	{
		last->step = (uint16) run_step_to(last, h);
		last->len++;
	}
	else
		runs_push(&(ForeignRun) {.tid = sift_col_delta_hdr_tid(h),.seq = seq,.part_gen = h->part_gen,.granule_id = h->granule_id,.xmin = h->xmin,.cid = h->cid,
								.row_ordinal = h->row_ordinal,.len = 1});
	last = &flog->runs[flog->n - 1];
	flog->maxspan = Max(flog->maxspan, (uint32) (last->len - 1) * last->step + 1);
}

/* The record of run r at tid: its place in the run, or -1 when the run has none there */
static int
run_rec_at(const ForeignRun *r, uint64 tid)
{
	uint64		d = tid - r->tid,
				step = Max(r->step, 1);

	return tid >= r->tid && d % step == 0 && d / step < r->len ? (int) (d / step) : -1;
}

/* The header of record k of run r, as much of it as a modify asks (sift_col_delta_rec_is_of_row, sift_col_delta_writers_add) */
static SiftColDeltaEntryHdr
run_hdr(const ForeignRun *r, int k)
{
	uint64		tid = r->tid + (uint64) k * r->step;

	return (SiftColDeltaEntryHdr) {.part_gen = r->part_gen,.granule_id = r->granule_id,.tid_blk = (BlockNumber) (tid >> 16),.tid_off = (OffsetNumber) (tid & 0xFFFF),
		.row_ordinal = (uint16) (r->row_ordinal + k * r->step),.xmin = r->xmin,.cid = r->cid};
}

static bool
log_visit(void *arg pg_attribute_unused(), BlockNumber blk pg_attribute_unused(), const char *page, uint32 from_used)
{
	const uint8 *p = from_used > 0 ? (const uint8 *) SiftPageGetData(page) + from_used : sift_col_delta_page_first(page);
	const uint8 *end = sift_col_delta_page_end(page);

	for (SiftColDeltaEntryHdr h; p < end; p += h.rec_bytes)
	{
		SiftColDeltaRecs recs;
		SiftColDeltaEntryHdr row;
		const uint8 *rec;

		memcpy(&h, p, sizeof(h));
		if (h.part_gen != flog->key.part_gen || h.granule_id != flog->key.granule || writer_settled(h.xmin))
		{
			flog->seq += sift_col_delta_rec_rows(p);
			continue;
		}
		sift_col_delta_recs_init_hdrs(&recs, p, p + h.rec_bytes);
		while (sift_col_delta_recs_next(&recs, &rec, &row))
			log_keep(&row, flog->seq++);
	}
#ifdef SIFT_TESTING
	sift_chain_cache_pages++;
#endif
	SIFT_POINT("sift-col-delta-foreign-visit");
	CHECK_FOR_INTERRUPTS();
	return true;
}

static void
log_forget_settled(void)
{
	int			kept = 0;

	for (int i = 0; i < flog->n; i++)
		if (!writer_settled(flog->runs[i].xmin))
			flog->runs[kept++] = flog->runs[i];
	flog->n = kept;
}

/* ---- following the chain ---- */

/* The runs from sorted on, the ones the pages the log read last added, sorted and merged into the ones before them: the newer run of a first record comes after the older one */
static void
log_merge(int sorted)
{
	int			k = flog->n - sorted;
	ForeignRun *tail;

	if (k > 1)
		qsort(flog->runs + sorted, k, sizeof(ForeignRun), run_cmp);
	if (k == 0 || sorted == 0 || run_cmp(&flog->runs[sorted - 1], &flog->runs[sorted]) <= 0)
		return;
	tail = MemoryContextAlloc(flog->cx, sizeof(ForeignRun) * k);
	memcpy(tail, flog->runs + sorted, sizeof(ForeignRun) * k);
	for (int i = sorted - 1, j = k - 1, o = flog->n - 1; j >= 0; o--)
		flog->runs[o] = i >= 0 && run_cmp(&flog->runs[i], &tail[j]) > 0 ? flog->runs[i--] : tail[j--];
	pfree(tail);
}

/* A read of the chain that did not end: the chain is read again */
static void
log_settle(void)
{
	if (flog->following)
		log_reset();
}

/* The caller holds the structural read guard that captured the entry and anchor. */
static void
log_follow(Relation rel, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *a)
{
	SiftColDeltaWatchRead r;
	SiftColDeltaPrune prune = {.part_gen = flog->key.part_gen,.by_granule = true,.granule_lo = flog->key.granule,.granule_hi = flog->key.granule};
	int			sorted;

	flog->following = true;
	sorted = flog->n;
	if (!sift_col_delta_watch_read(rel, entry, a, NULL, 0, &flog->watch, &prune, log_visit, NULL, &r))
	{
		bool		had_watch = flog->watch.npages > 0;

		log_reset();
		sorted = 0;
		if (!had_watch || !sift_col_delta_watch_read(rel, entry, a, NULL, 0, &flog->watch, &prune, log_visit, NULL, &r))
			SIFT_CORRUPT(rel, "the column delta chain of partition %llu cannot be read.", (unsigned long long) entry->part_id);
	}
	sift_col_delta_watch_set(&flog->watch, a, &r);
	sift_col_delta_watch_release(&r);
	log_merge(sorted);
	flog->following = false;
}

static const ForeignLog *
log_of(Relation rel, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *anchor, const SiftColDeltaTarget *t, uint64 appends)
{
	bool		primary = !RecoveryInProgress();
	bool		changed;

	log_open(rel, entry->part_id, t);
	log_settle();
	if (flog->xmin != TransactionXmin)
	{
		if (TransactionIdPrecedes(TransactionXmin, flog->xmin))
			log_reset();
		else
			log_forget_settled();
		flog->xmin = TransactionXmin;
	}
	changed = !primary || !flog->counted || flog->appends != appends || !sift_col_delta_watch_matches(&flog->watch, entry, anchor);
	flog->tick = sift_cache_tick();
	if (changed)
		log_follow(rel, entry, anchor);
	flog->appends = appends;
	flog->counted = primary;
	if (changed)
	{
		flog->tick = sift_cache_tick();
		sift_cache_resync_context(flog->cx);
		sift_cache_commit();
	}
	return flog;
}

/* The first run that begins at tid or after it */
static int
runs_from(const ForeignLog *l, uint64 tid)
{
	int			lo = 0,
				hi = l->n;

	while (lo < hi)
	{
		int			mid = (lo + hi) / 2;

		if (l->runs[mid].tid < tid)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

/* The record of a tid in a run that began before it */
typedef struct RunRec
{
	uint64		seq;
	int			run;
	int			k;
} RunRec;

static int
seq_desc(const void *a, const void *b)
{
	uint64		x = ((const RunRec *) a)->seq,
				y = ((const RunRec *) b)->seq;

	return x > y ? -1 : x < y;
}

/*
 * The records of tid, newest first: the runs that begin at it come in the order of their records, and the runs that began before it and have a record at it (at most maxspan - 1
 * addresses before) are merged into them by the seq of their record of tid.
 */
SiftColDeltaWriters
sift_col_delta_foreign_writers(Relation rel, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *anchor, const SiftColDeltaTarget *t, const SiftColDeltaOps *ops, uint64 appends)
{
	const ForeignLog *l = log_of(rel, entry, anchor, t, appends);
	SiftColDeltaWriters w = {0};
	int			at = runs_from(l, t->tid),
				end = runs_from(l, t->tid + 1),
				from = runs_from(l, t->tid - Min(t->tid, (uint64) Max(l->maxspan, 1) - 1)),
				nb = 0;
	RunRec	   *before = at > from ? palloc(sizeof(RunRec) * (at - from)) : NULL;

	for (int i = from; i < at; i++)
	{
		int			k = run_rec_at(&l->runs[i], t->tid);

		if (k >= 0)
			before[nb++] = (RunRec) {l->runs[i].seq + k, i, k};
	}
	if (nb > 1)
		qsort(before, nb, sizeof(RunRec), seq_desc);
	for (int i = end - 1, j = 0; i >= at || j < nb;)
	{
		bool		run_at = i >= at && (j == nb || l->runs[i].seq > before[j].seq);
		int			k = run_at ? 0 : before[j].k;
		const ForeignRun *r = run_at ? &l->runs[i--] : &l->runs[before[j++].run];
		SiftColDeltaEntryHdr h = run_hdr(r, k);

		if (sift_col_delta_rec_is_of_row(&h, t) && sift_col_delta_writers_add(&w, &h, ops))
			break;
	}
	if (before != NULL)
		pfree(before);
	return w;
}
