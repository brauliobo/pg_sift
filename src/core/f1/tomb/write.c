/*
 * core/f1/tomb/write.c - what is written to the tombstone log (core/f1/tomb/tomb.h): the entries a statement appends, and the rewrite VACUUM makes, built beside the appenders
 */
#include "postgres.h"

#include "access/generic_xlog.h"
#include "access/transam.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "portability/instr_time.h"
#include "utils/rel.h"

#include "core/bounds.h"
#include "core/cmp.h"
#include "core/f1/tomb/tomb.h"
#include "core/f1/tomb/dv.h"
#include "core/f1/tomb/int.h"
#include "core/damage.h"
#include "core/test_phase.h"

#define corrupt(rel, ...) \
	SIFT_DAMAGE_DATA(rel, errmsg("relation \"%s\" has a corrupted tombstone log", RelationGetRelationName(rel)), errdetail(__VA_ARGS__))

/* The slots of ents[0, n) that fit room more slots of a page without cutting a deletion record: a record is on one page, so that no appender can put another between its slots */
static int
fit_whole(const SiftTomb *ents, int n, int room)
{
	int			k = 0;

	while (k < n)
	{
		int			len = ents[k].kind == SIFT_TOMB_DVEC ? (int) sift_dv_slots_of(&ents[k], n - k) : 1;

		Assert(len > 0);
		if (k + len > room)
			break;
		k += len;
	}
	return k;
}

static SiftTombAppend
tomb_prepare(Relation rel, SiftTombLog *log, const SiftSegEntry *e, BlockNumber tail, const SiftTomb *ents, int n)
{
	SiftTombAppend append;
	int			lane;
	bool		crossed;

	if (!BlockNumberIsValid(tail))
	{
		SiftWbufHeaderData hdr;

		sift_lane_read_header(rel, e, &hdr);
		tail = hdr.lanes[0].tail;
	}
	append.tail = sift_lane_lock_tail(rel, e->gen, &tail, 1, &lane);
	if (!BufferIsValid(append.tail))
		corrupt(rel, "The tombstone segment is sealed.");
	const uint32 used = SIFT_TOMB_PAGE(BufferGetPage(append.tail))->nent;

	if (used > SIFT_TOMB_CAP)
		corrupt(rel, "Tombstone page %u lists %u entries, %u fit.", BufferGetBlockNumber(append.tail), used, (uint32) SIFT_TOMB_CAP);
	append.count = fit_whole(ents, n, SIFT_TOMB_CAP - used);
	if (append.count == 0)
	{
		PairJournalPageSummaryV1 sum;
		bool		seal_dir = log == NULL || log->keys.lineage != 0 || SIFT_TOMB_IS_JOURNAL(ents->kind);

		if (seal_dir)
		{
			Page		curp = BufferGetPage(append.tail);

			sum = tomb_journal_make_summary(BufferGetBlockNumber(append.tail), InvalidBlockNumber,
											SIFT_TOMB_ENTS(curp), SIFT_TOMB_PAGE(curp)->nent);
		}
		append.tail = sift_lane_grow(rel, e->gen, e->header_blk, lane, append.tail, SIFT_TOMB_PAGE_INIT, PG_UINT32_MAX, NULL, NULL, &crossed);
		if (seal_dir)
		{
			sum.next = BufferGetBlockNumber(append.tail);
			tomb_journal_dir_append(rel, log, e->gen, e->header_blk, &sum);
		}
		append.count = fit_whole(ents, n, SIFT_TOMB_CAP);
	}
	append.head = sift_lane_read_locked(rel, e->header_blk, BUFFER_LOCK_EXCLUSIVE);
	sift_store_check_page(rel, append.head, SIFT_PT_WBUFHEADER, e->gen);
	return append;
}

void
sift_tomb_edit(const SiftTombAppend *append, const SiftTomb *ents, SiftPageEdit *ed)
{
	Page		tp;

	sift_page_edit_begin(&ed[0], append->head, SIFT_PAGE_DATA_OFFSET);
	sift_page_edit_extra(&ed[0], (char *) &SIFT_TOMB_HDR(ed[0].page)->nentries - (char *) ed[0].page, sizeof(uint64));
	sift_page_edit_begin(&ed[1], append->tail, SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_PAGE_INIT);
	tp = ed[1].page;
	memcpy(&SIFT_TOMB_ENTS(tp)[SIFT_TOMB_PAGE(tp)->nent], ents, append->count * sizeof(SiftTomb));
	__atomic_store_n(&SIFT_TOMB_PAGE(tp)->nent, SIFT_TOMB_PAGE(tp)->nent + append->count, __ATOMIC_RELAXED);
	__atomic_store_n(&((PageHeader) tp)->pd_lower, SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_PAGE_INIT + SIFT_TOMB_PAGE(tp)->nent * sizeof(SiftTomb),
					 __ATOMIC_RELAXED);
#ifdef PG_HAVE_8BYTE_SINGLE_COPY_ATOMICITY
	__atomic_store_n(&SIFT_TOMB_HDR(ed[0].page)->nentries, SIFT_TOMB_HDR(ed[0].page)->nentries + append->count, __ATOMIC_RELEASE);
#else
	SIFT_TOMB_HDR(ed[0].page)->nentries += append->count;
#endif
}

static void
tomb_release(const SiftTombAppend *append)
{
	UnlockReleaseBuffer(append->head);
	UnlockReleaseBuffer(append->tail);
}

static const SiftSegEntry *
tomb_lock_append(Relation rel, SiftTombLog *t)
{
	const SiftSegEntry *e;

	LockPage(rel, SIFT_TOMB_LOCK_BLKNO, ShareLock);
	sift_dir_reload(rel, t->dir, t->cxt);
	if ((e = sift_tomb_find_seg(*t->dir)) == NULL)
		corrupt(rel, "There is no tombstone segment.");
	return e;
}

SiftTombAppend
sift_tomb_prepare_update(Relation rel, SiftTombLog *t, const SiftTomb *ent)
{
	const SiftSegEntry *e = tomb_lock_append(rel, t);
	SiftTombAppend append = tomb_prepare(rel, t, e, t->append_gen == e->gen ? t->append_tail : InvalidBlockNumber, ent, 1);

	t->append_tail = BufferGetBlockNumber(append.tail);
	t->append_gen = e->gen;
	return append;
}

void
sift_tomb_release_update(Relation rel, const SiftTombAppend *append)
{
	tomb_release(append);
	UnlockPage(rel, SIFT_TOMB_LOCK_BLKNO, ShareLock);
}

static BlockNumber
tomb_append_seg(Relation rel, SiftTombLog *log, const SiftSegEntry *e, BlockNumber tail, const SiftTomb *ents, int n)
{
	while (n > 0)
	{
		SiftTombAppend append = tomb_prepare(rel, log, e, tail, ents, n);
		SiftPageEdit ed[2];

		sift_tomb_edit(&append, ents, ed);
		sift_page_edit_end(rel, ed, lengthof(ed));
		tail = BufferGetBlockNumber(append.tail);
		tomb_release(&append);
		ents += append.count;
		n -= append.count;
	}
	return tail;
}

void
sift_tomb_append_many(Relation rel, SiftTombLog *t, const SiftTomb *ents, int n)
{
	const SiftSegEntry *e = tomb_lock_append(rel, t);

	t->append_tail = tomb_append_seg(rel, t, e, t->append_gen == e->gen ? t->append_tail : InvalidBlockNumber, ents, n);
	t->append_gen = e->gen;
	t->written += n;
	UnlockPage(rel, SIFT_TOMB_LOCK_BLKNO, ShareLock);
}

void
sift_tomb_append(Relation rel, SiftTombLog *t, uint64 key, TransactionId xid, CommandId cid, SiftTombKind kind,
					 uint16 flags, uint64 succ)
{
	SiftTomb	ent = {.key = key,.xid = xid,.cid = cid,.succ = succ,.kind = kind,.flags = flags};

	sift_tomb_append_many(rel, t, &ent, 1);
}

typedef struct TombSwap
{
	uint64		old_gen;
	SiftSegEntry fresh;
} TombSwap;

static void
swap_tomb(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg)
{
	TombSwap   *a = arg;

	for (int i = 0; i < dir->nsegs; i++)
		if (dir->segs[i].gen == a->old_gen)
			dir->segs[i] = a->fresh;
}

static void
tomb_collect_dir_extents(Relation rel, const SiftSegEntry *e, SiftExtent **ext, int *next)
{
	SiftWbufHeaderData hdr;
	BlockNumber blk,
				visited = 0;
	int			cap;

	sift_phase_visit(sift_resource_id(col_journal_dir, tomb_collect_dir_extents_visits, count));
	sift_lane_read_header(rel, e, &hdr);
	blk = hdr.lanes[SIFT_TOMB_DIR_LANE].head;
	if (!BlockNumberIsValid(blk))
		return;
	cap = *next + (int) hdr.lanes[SIFT_TOMB_DIR_LANE].npages;
	*ext = repalloc(*ext, Max(cap, 64) * sizeof(SiftExtent));
	while (BlockNumberIsValid(blk))
	{
		Buffer		buf = sift_lane_read_locked(rel, blk, BUFFER_LOCK_SHARE);

		sift_store_check_page(rel, buf, SIFT_PT_WBUFDATA, e->gen);
		if (++visited > 4096 && visited > RelationGetNumberOfBlocks(rel))
		{
			UnlockReleaseBuffer(buf);
			corrupt(rel, "The pair journal directory pages form a loop.");
		}
		if (*next >= cap)
		{
			UnlockReleaseBuffer(buf);
			corrupt(rel, "Pair journal directory page count exceeds its header.");
		}
		(*ext)[(*next)++] = (SiftExtent) {blk, 1};
		blk = SiftLaneHead(BufferGetPage(buf))->next;
		UnlockReleaseBuffer(buf);
	}
}

/*
 * The entries appended to the segment e since the log was read to its end, in the order of the log, appended to the segment fresh a page at a time: n of them, and the extents
 * of the pages they were on. A page of entries is all that is held, however long the tail the appenders left.
 */
static void
tomb_move_tail(Relation rel, const SiftSegEntry *e, const SiftTombLog *t, const SiftSegEntry *fresh, uint32 *n, SiftExtent **ext, int *next)
{
	BlockNumber blk = t->last,
				tail = InvalidBlockNumber;
	uint32		from = t->lastcnt;
	SiftTomb	page[SIFT_TOMB_CAP];
	BlockNumber visited = 0,
				known = t->last;

	*n = 0;
	*next = 0;
	*ext = palloc(64 * sizeof(SiftExtent));
	if (!BlockNumberIsValid(blk))
	{
		SiftWbufHeaderData hdr;

		sift_lane_read_header(rel, e, &hdr);
		blk = hdr.lanes[0].head;
		from = 0;
	}
	while (BlockNumberIsValid(blk))
	{
		Buffer		buf = sift_lane_read_locked(rel, blk, BUFFER_LOCK_SHARE);
		const SiftTombPage *tp;
		uint32		m;

		sift_store_check_page(rel, buf, SIFT_PT_WBUFDATA, e->gen);
		tp = SIFT_TOMB_PAGE(BufferGetPage(buf));
		if (tp->nent > SIFT_TOMB_CAP || from > tp->nent)
			corrupt(rel, "Tombstone page %u lists %u entries, %u fit.", blk, tp->nent, (uint32) SIFT_TOMB_CAP);
		if (++visited > 4096 && visited > RelationGetNumberOfBlocks(rel))
			corrupt(rel, "The tombstone pages form a loop.");
		if (blk != known)
		{
			if (*next >= 64 && (*next & (*next - 1)) == 0)
				*ext = repalloc(*ext, 2 * *next * sizeof(SiftExtent));
			(*ext)[(*next)++] = (SiftExtent) {blk, 1};
		}
		m = tp->nent - from;
		memcpy(page, SIFT_TOMB_ENTS(BufferGetPage(buf)) + from, m * sizeof(SiftTomb));
		blk = tp->next;
		UnlockReleaseBuffer(buf);
		tail = tomb_append_seg(rel, NULL, fresh, tail, page, m);
		*n += m;
		from = 0;
	}
	tomb_collect_dir_extents(rel, e, ext, next);
}

/* The extents of the pages of the segment e up to the page last that the cache of the log read to (the header page included): what the swap releases of the old log, found with the appenders at work */
static SiftExtent *
old_extents(Relation rel, const SiftSegEntry *e, BlockNumber last, int *n)
{
	int			nb;
	BlockNumber *blks = sift_lane_blocks(rel, e, &nb);

	for (int i = 0; i < nb; i++)
		if (blks[i] == last)
		{
			nb = i + 1;
			break;
		}
	if (!BlockNumberIsValid(last))
		nb = 0;
	return sift_blocks_to_extents(blks, nb, e->header_blk, n);
}

/*
 * The new segment without the entries keep() refuses, built from the log as it was read, with the appenders at work: they share the lock of the log, which this
 * takes only to move what they appended meanwhile into the new segment and to switch it in (the time of that is the entries appended during the build, not the length
 * of the log). The new segment is in no directory until then. Rewrites share the lock while they build, so another may switch its segment in first: the one that finds it so builds again
 * from the segment that is there (the pages it built are in no directory and are swept as orphans).
 */
uint64
sift_tomb_rewrite(Relation rel, SiftTombLog *t, SiftTombKeep keep, void *arg)
{
	return sift_tomb_rewrite_dv(rel, t, keep, NULL, arg);
}

static void
rewrite_dir_push(Relation rel, uint64 gen, const PairJournalPageSummaryV1 *sum, bool use_v2,
				 Buffer *dir_buf, BlockNumber *dir_head, BlockNumber *dir_tail, uint32 *dir_npages)
{
	sift_phase_visit(sift_resource_id(col_journal_dir, rewrite_dir_push_visits, count));
	if (BufferIsValid(*dir_buf))
	{
		bool		v2 = sift_pjdir_is_v2(BufferGetPage(*dir_buf));

		if (SiftLaneHead(BufferGetPage(*dir_buf))->nrecs < sift_pjdir_cap(v2))
		{
			SiftXlog	state = sift_xlog_start(rel);
			Page		dp = sift_xlog_register(&state, *dir_buf, 0);
			uint16		n = SiftLaneHead(dp)->nrecs;

			sift_pjdir_ents(dp)[n] = *sum;
			SiftLaneHead(dp)->nrecs = n + 1;
			SiftPageSetUsed(dp, sift_pjdir_init_bytes(v2) + (n + 1) * sizeof(PairJournalPageSummaryV1));
			sift_pjdir_seal(dp);
			sift_xlog_finish(&state);
			return;
		}
	}
	{
		Buffer		ndb = sift_alloc_page(rel, SIFT_PT_WBUFDATA, gen);
		SiftXlog	state = sift_xlog_start(rel);
		Page		np = sift_xlog_register(&state, ndb, 0);
		Page		op = BufferIsValid(*dir_buf) ? sift_xlog_register(&state, *dir_buf, 0) : NULL;

		tomb_journal_dir_init_page(np, use_v2);
		sift_pjdir_ents(np)[0] = *sum;
		SiftLaneHead(np)->nrecs = 1;
		SiftPageSetUsed(np, sift_pjdir_init_bytes(use_v2) + sizeof(PairJournalPageSummaryV1));
		sift_pjdir_seal(np);
		if (op != NULL)
			SiftLaneHead(op)->next = BufferGetBlockNumber(ndb);
		sift_xlog_finish(&state);
		if (BufferIsValid(*dir_buf))
			UnlockReleaseBuffer(*dir_buf);
		else
			*dir_head = BufferGetBlockNumber(ndb);
		*dir_tail = BufferGetBlockNumber(ndb);
		(*dir_npages)++;
		*dir_buf = ndb;
	}
}

/* One build of the new segment; *replaced is set, and nothing switched in, when another rewrite replaced the segment while this one was built */
static uint64
rewrite_once(Relation rel, SiftTombLog *t, SiftTombKeep keep, SiftTombKeepDv keep_dv, void *arg, bool *replaced)
{
	const SiftSegEntry *old;
	TombSwap	sw;
	uint64		gen,
				kept = 0;
	Buffer		hbuf,
				prev = InvalidBuffer,
				dir_buf = InvalidBuffer;
	BlockNumber head = InvalidBlockNumber,
				last,
				dir_head = InvalidBlockNumber,
				dir_tail = InvalidBlockNumber;
	uint32		npages = 0,
				dir_npages = 0,
				ntail;
	SiftExtent *rel_ext;
	int			nrel,
				nbuilt,
				ntail_ext;
	SiftExtent *built,
			   *tail_ext;
	SiftTombWalk wk;
#ifdef SIFT_TESTING
	instr_time	hold,
				done;
#endif
	SiftTomb   *ent;
	SiftTomb	rec[SIFT_TOMB_CAP];
	uint32		nrec;
	bool		decided = false,
				keeping = false,
				dir_v2 = false;

	LockPage(rel, SIFT_TOMB_LOCK_BLKNO, ShareLock);
	sift_dir_reload(rel, t->dir, t->cxt);
	if ((old = sift_tomb_find_seg(*t->dir)) == NULL)
		corrupt(rel, "There is no tombstone segment.");
	sw.old_gen = old->gen;
	tomb_reset(t, NULL);			/* the cache is rebuilt from the segment */
	sift_tomb_sync_all(rel, t);
	tomb_flatten(t);
	gen = sift_store_new_gen(rel);
	if (t->keys.lineage != 0)
	{
		if (sift_format_version >= SIFT_F2_FMT_2_4)
			(void) sift_store_meta_upgrade_minor(rel, SIFT_FORMAT_MINOR_PJDIR_CRC);
		dir_v2 = sift_store_meta_minor(rel) >= SIFT_FORMAT_MINOR_PJDIR_CRC;
	}
#ifdef SIFT_TESTING
	sift_test_phase_wait(SIFT_TEST_PHASE_TOMB);
#endif
	hbuf = sift_alloc_page(rel, SIFT_PT_WBUFHEADER, gen);
	sift_tomb_walk_begin(&wk, t);
	for (ent = sift_tomb_walk_next_rec(&wk, rec, &nrec); ent != NULL;)
	{
		Buffer		nb = sift_alloc_page(rel, SIFT_PT_WBUFDATA, gen);
		SiftXlog state = sift_xlog_start(rel);
		Page		np,
					pp = NULL;
		SiftTombPage *tp;

		if (BufferIsValid(prev))
			pp = sift_xlog_register(&state, prev, 0);
		np = sift_xlog_register(&state, nb, 0);
		sift_lane_init_page(np, SIFT_TOMB_PAGE_INIT);
		tp = SIFT_TOMB_PAGE(np);
		/* a record is kept or dropped whole and lies on one page: one that does not fit what is left of this one is the first of the next, with the decision taken */
		for (; ent != NULL; ent = sift_tomb_walk_next_rec(&wk, rec, &nrec))
		{
			if (!decided)
				keeping = nrec > 1 ? (keep_dv == NULL || keep_dv(ent, nrec, arg)) : keep(ent, arg);
			if (keeping && tp->nent + nrec > SIFT_TOMB_CAP)
			{
				decided = true;
				break;
			}
			decided = false;
			if (keeping)
			{
				memcpy(&SIFT_TOMB_ENTS(np)[tp->nent], ent, nrec * sizeof(SiftTomb));
				tp->nent += nrec;
				kept += nrec;
			}
		}
		SiftPageSetUsed(np, SIFT_TOMB_PAGE_INIT + tp->nent * sizeof(SiftTomb));
		if (pp)
			SIFT_TOMB_PAGE(pp)->next = BufferGetBlockNumber(nb);
		sift_xlog_finish(&state);
		if (BufferIsValid(prev))
		{
			if (t->keys.lineage != 0)
			{
				Page		prevp = BufferGetPage(prev);
				PairJournalPageSummaryV1 sum = tomb_journal_make_summary(BufferGetBlockNumber(prev), BufferGetBlockNumber(nb),
																		 SIFT_TOMB_ENTS(prevp), SIFT_TOMB_PAGE(prevp)->nent);

				rewrite_dir_push(rel, gen, &sum, dir_v2, &dir_buf, &dir_head, &dir_tail, &dir_npages);
			}
			UnlockReleaseBuffer(prev);
		}
		else
			head = BufferGetBlockNumber(nb);
		prev = nb;
		npages++;
	}
	sift_tomb_walk_end(&wk);
	if (!BufferIsValid(prev))		/* nothing kept: one empty page, a lane always has a head */
	{
		prev = sift_alloc_page(rel, SIFT_PT_WBUFDATA, gen);
		head = BufferGetBlockNumber(prev);
		{
			SiftXlog state = sift_xlog_start(rel);
			Page		np = sift_xlog_register(&state, prev, 0);

			sift_lane_init_page(np, SIFT_TOMB_PAGE_INIT);
			sift_xlog_finish(&state);
		}
		npages = 1;
	}
	last = BufferGetBlockNumber(prev);
	UnlockReleaseBuffer(prev);
	if (BufferIsValid(dir_buf))
		UnlockReleaseBuffer(dir_buf);
	{
		SiftXlog state = sift_xlog_start(rel);
		Page		hp = sift_xlog_register(&state, hbuf, 0);

		sift_lane_init_header(hp, gen, head, 1);
		SiftLaneHdr(hp)->lanes[0].tail = last;
		SiftLaneHdr(hp)->lanes[0].npages = npages;
		SiftLaneHdr(hp)->lanes[SIFT_TOMB_DIR_LANE] = (SiftLaneData) {dir_head, dir_tail, dir_npages};
		SIFT_TOMB_HDR(hp)->magic = SIFT_TOMB_MAGIC;
		SIFT_TOMB_HDR(hp)->nentries = kept;
		SIFT_TOMB_HDR(hp)->chan = t->chan;
		SIFT_TOMB_HDR(hp)->keys = t->keys;
		SiftPageSetUsed(hp, MAXALIGN(sizeof(SiftWbufHeaderData)) + sizeof(SiftTombHdr));
		sift_xlog_finish(&state);
	}
	sw.fresh = (SiftSegEntry) {.gen = gen,.kind = old->kind,.flags = old->flags,.format = old->format,
	.header_blk = BufferGetBlockNumber(hbuf)};
	UnlockReleaseBuffer(hbuf);
	built = old_extents(rel, old, t->last, &nbuilt);
	UnlockPage(rel, SIFT_TOMB_LOCK_BLKNO, ShareLock);

	LockPage(rel, SIFT_TOMB_LOCK_BLKNO, ExclusiveLock);
#ifdef SIFT_TESTING
	INSTR_TIME_SET_CURRENT(hold);
#endif
	sift_dir_reload(rel, t->dir, t->cxt);
	if ((old = sift_tomb_find_seg(*t->dir)) == NULL)
		corrupt(rel, "There is no tombstone segment.");
	if (old->gen != sw.old_gen)
	{
		UnlockPage(rel, SIFT_TOMB_LOCK_BLKNO, ExclusiveLock);
		pfree(built);
		*replaced = true;
		return 0;
	}
	tomb_move_tail(rel, old, t, &sw.fresh, &ntail, &tail_ext, &ntail_ext);
	kept += ntail;
	nrel = nbuilt + ntail_ext;
	rel_ext = palloc(nrel * sizeof(SiftExtent));
	memcpy(rel_ext, built, nbuilt * sizeof(SiftExtent));
	memcpy(rel_ext + nbuilt, tail_ext, ntail_ext * sizeof(SiftExtent));
	sift_dir_update(rel, &(SiftDirChange) {.fn = swap_tomb,.arg = &sw,.release = rel_ext,.nrelease = nrel,.extra = InvalidBuffer});
	UnlockPage(rel, SIFT_TOMB_LOCK_BLKNO, ExclusiveLock);
#ifdef SIFT_TESTING
	INSTR_TIME_SET_CURRENT(done);
	INSTR_TIME_SUBTRACT(done, hold);
	elog(LOG, "sift tomb rewrite: exclusive hold %lld us, %u entries appended meanwhile, %llu kept",
		 (long long) INSTR_TIME_GET_MICROSEC(done), ntail, (unsigned long long) kept);
	sift_test_phase_wait(SIFT_TEST_PHASE_TOMB_SWAPPED);
#endif
	pfree(rel_ext);
	pfree(built);
	pfree(tail_ext);
	return kept;
}

uint64
sift_tomb_rewrite_dv(Relation rel, SiftTombLog *t, SiftTombKeep keep, SiftTombKeepDv keep_dv, void *arg)
{
	bool		replaced;
	uint64		kept;

	do
	{
		replaced = false;
		kept = rewrite_once(rel, t, keep, keep_dv, arg, &replaced);
	} while (replaced);
	return kept;
}
