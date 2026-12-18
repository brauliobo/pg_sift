/*
 * core/f1/freelist/alloc.c - the free list: block allocation, release planning, recycling and the truncation of the file tail
 * (P2-P4 and P7 in core/f1/store/store.h).
 */
#include "core/f1/freelist/int.h"
#include "core/extlock.h"
#include "core/horizon.h"
#include "core/restrict.h"
#include "core/wal_conflict.h"

/* horizon: computed by the first record that needs it, InvalidFullTransactionId until then */
static bool
reusable(Relation index, FullTransactionId safexid, FullTransactionId *horizon)
{
	if (!FullTransactionIdIsValid(safexid) || space_exclusive)
		return true;
	if (!FullTransactionIdIsValid(*horizon))
		*horizon = sift_horizon(index);
	return FullTransactionIdPrecedes(safexid, *horizon);
}

static BlockNumber
take_free(Relation index, BlockNumber blk, int idx, uint32 n)
{
	Buffer		buf = read_locked(index, blk, BUFFER_LOCK_EXCLUSIVE);
	SiftXlog state = sift_xlog_start(index);
	Page		page = sift_xlog_register(&state, buf, 0);
	SiftFreeListData *fl = FL(page);
	SiftFreeExtent *e = &fl->ext[idx];
	BlockNumber start = e->start;

	if (n == e->nblocks)
		*e = fl->ext[--fl->n];
	else
	{
		e->start += n;
		e->nblocks -= n;
	}
	SiftPageSetUsed(page, FL_USED(fl->n));
	sift_xlog_finish(&state);
	UnlockReleaseBuffer(buf);
	return start;
}

/* P3: the new last block's full image restores the physical size on replay */
static Buffer
extend(Relation index, Buffer metabuf, uint32 n, SiftPageType type, uint64 gen, BlockNumber *first)
{
	SiftXlog state;
	Buffer		buf;

	*first = META(BufferGetPage(metabuf))->high_water;
	if ((uint64) *first + n > MaxBlockNumber)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("sift index \"%s\" cannot grow past %u blocks",
						RelationGetRelationName(index), MaxBlockNumber),
				 errhint("A relation holds at most 32 TB with 8 kB blocks: partition the table so that each index stays below it.")));
	buf = sift_extend_zeroed_to(index, *first + n);
	state = sift_xlog_start(index);
	META(sift_xlog_register(&state, metabuf, 0))->high_water = *first + n;
	sift_page_init(sift_xlog_register(&state, buf, GENERIC_XLOG_FULL_IMAGE), type, gen);
	sift_xlog_finish(&state);
	return buf;
}

static BlockNumber
extend_free(Relation index, Buffer metabuf, uint32 n)
{
	BlockNumber first;
	Buffer		buf = extend(index, metabuf, n, SIFT_PT_FREE, 0, &first);

	UnlockReleaseBuffer(buf);
	return first;
}

/* The reusable record to take from the free list so far */
typedef struct FreePick
{
	Relation	index;
	uint32		want;
	uint32		min;
	BlockNumber blk;			/* its free-list page */
	int			idx;			/* its place in the page, -1 if none */
	uint32		nblocks;
	BlockNumber start;			/* the record's first block (space mode picks by it) */
	FullTransactionId safexid;
	FullTransactionId horizon;
} FreePick;

static bool
pick_free(BlockNumber blk, const SiftFreeListData *fl, void *arg)
{
	FreePick   *p = arg;

	for (uint32 i = 0; i < fl->n; i++)
	{
		const SiftFreeExtent *e = &fl->ext[i];
		bool		better;

		if (e->nblocks < p->min || !reusable(p->index, e->safexid, &p->horizon))
			continue;
		if (BlockNumberIsValid(space_limit))
		{
			/* Relocation reservations: the lowest eligible run below the planned end. */
			better = space_fits(e, p->min, space_limit) && (p->idx < 0 || e->start < p->start);
		}
		else if (e->nblocks >= p->want)
			better = p->nblocks < p->want || e->start < p->start;
		else
			better = p->nblocks < p->want && e->nblocks > p->nblocks;
		if (better)
		{
			p->blk = blk;
			p->idx = i;
			p->nblocks = e->nblocks;
			p->start = e->start;
			p->safexid = e->safexid;
		}
	}
	return true;
}

static BlockNumber
reuse_blocks(Relation index, Buffer metabuf, uint32 want, uint32 min, uint32 *got)
{
	FreePick	p = {index, want, min, InvalidBlockNumber, -1, 0, 0, InvalidFullTransactionId, InvalidFullTransactionId};

	sift_freelist_walk(index, metabuf, pick_free, &p);
	SIFT_INVARIANT(!(space_exclusive && BlockNumberIsValid(space_limit) && p.idx < 0),
				   "sift: relocation reservation no longer fits below its planned end");
	if (p.idx < 0)
		return InvalidBlockNumber;
	*got = Min(want, p.nblocks);
	if (FullTransactionIdIsValid(p.safexid) && !space_exclusive)
		(void) sift_wal_snapshot_conflict(index, p.blk, p.safexid);
	return take_free(index, p.blk, p.idx, *got);
}

/*
 * Takes up to want contiguous blocks (at least min): the lowest reusable
 * free-list record holding want (the file fills from its start, and the end
 * stays free for the cut), else the largest holding min, else extends
 * by want. metabuf is locked exclusively, which also guards the free list.
 */
BlockNumber
alloc_blocks(Relation index, Buffer metabuf, uint32 want, uint32 min, uint32 *got)
{
	BlockNumber first = reuse_blocks(index, metabuf, want, min, got);

	if (BlockNumberIsValid(first))
		return first;
	*got = want;
	return extend_free(index, metabuf, want);
}

/*
 * The lowest reusable run that starts below limit (up to want blocks, at least min, none past limit), InvalidBlockNumber when none: the allocation of the
 * online shrink, which moves what lies above the limit into the holes below it and gives up, instead of extending the file, when they are gone
 */
BlockNumber
alloc_blocks_below(Relation index, Buffer metabuf, uint32 want, uint32 min, BlockNumber limit, uint32 *got)
{
	FreePick	p = {index, want, min, InvalidBlockNumber, -1, 0, 0, InvalidFullTransactionId, InvalidFullTransactionId};

	Assert(!BlockNumberIsValid(space_limit));
	space_limit = limit;
	PG_TRY();
	{
		sift_freelist_walk(index, metabuf, pick_free, &p);
	}
	PG_FINALLY();
	{
		space_limit = InvalidBlockNumber;
	}
	PG_END_TRY();
	if (p.idx < 0)
		return InvalidBlockNumber;
	*got = Min(want, Min(p.nblocks, limit - p.start));
	if (FullTransactionIdIsValid(p.safexid) && !space_exclusive)
		(void) sift_wal_snapshot_conflict(index, p.blk, p.safexid);
	return take_free(index, p.blk, p.idx, *got);
}

typedef struct FreeCountBelow
{
	Relation	index;
	BlockNumber limit;
	uint64		need;
	uint64		found;
	FullTransactionId horizon;
} FreeCountBelow;

static bool
count_free_below(BlockNumber blk, const SiftFreeListData *fl, void *arg)
{
	FreeCountBelow *c = arg;

	(void) blk;
	for (uint32 i = 0; i < fl->n; i++)
	{
		const SiftFreeExtent *e = &fl->ext[i];

		if (e->start >= c->limit || !reusable(c->index, e->safexid, &c->horizon))
			continue;
		c->found += Min(e->nblocks, c->limit - e->start);
		if (c->found >= c->need)
			return false;
	}
	return true;
}

/* Whether at least need reusable single blocks exist below limit (metabuf is locked exclusively). */
bool
free_blocks_below(Relation index, Buffer metabuf, BlockNumber limit, uint64 need)
{
	FreeCountBelow c = {index, limit, need, 0, InvalidFullTransactionId};

	if (need == 0)
		return true;
	sift_freelist_walk(index, metabuf, count_free_below, &c);
	return c.found >= need;
}

/* Under the metapage lock, so the orphan sweep never sees them uninitialized */
static void
init_new_pages(Relation index, BlockNumber first, uint32 n, SiftPageType type, uint64 gen,
			   Buffer *bufs)
{
	PGIOAlignedBlock tmpl;
	Page		srcs[SIFT_ALLOC_MAX_LOCKED];

	sift_page_init(tmpl.data, type, gen);
	for (uint32 i = 0; i < n; i++)
	{
		bufs[i] = new_locked(index, first + i);
		srcs[i] = tmpl.data;
	}
	sift_log_pages(index, bufs, srcs, n);
}

BlockNumber
sift_alloc_extent(Relation index, uint32 nblocks, SiftPageType type, uint64 gen, Buffer *bufs)
{
	Buffer		metabuf;
	BlockNumber first;
	uint32		got;

	SIFT_INVARIANT(nblocks != 0 && !(bufs && nblocks > SIFT_ALLOC_MAX_LOCKED), "sift: cannot allocate %u locked blocks", nblocks);
	metabuf = lock_meta(index, BUFFER_LOCK_EXCLUSIVE);
	first = alloc_blocks(index, metabuf, nblocks, nblocks, &got);
	if (bufs)
		init_new_pages(index, first, nblocks, type, gen, bufs);
	UnlockReleaseBuffer(metabuf);
	return first;
}

Buffer
sift_alloc_page(Relation index, SiftPageType type, uint64 gen)
{
	Buffer		metabuf = lock_meta(index, BUFFER_LOCK_EXCLUSIVE);
	Buffer		buf;
	uint32		got;
	BlockNumber first = reuse_blocks(index, metabuf, 1, 1, &got);

	if (BlockNumberIsValid(first))
		init_new_pages(index, first, 1, type, gen, &buf);
	else
		buf = extend(index, metabuf, 1, type, gen, &first);
	UnlockReleaseBuffer(metabuf);
	return buf;
}

int
cmp_extent(const void *a, const void *b)
{
	return pg_cmp_u32(((const SiftExtent *) a)->start, ((const SiftExtent *) b)->start);
}

static int
cmp_free(const void *a, const void *b)
{
	return pg_cmp_u32(((const SiftFreeExtent *) a)->start, ((const SiftFreeExtent *) b)->start);
}

/* Logs k free-list pages in blks holding ext, the last one linking to tail */
static void
write_chain(Relation index, const BlockNumber *blks, int k, const SiftFreeExtent *ext, int n,
			BlockNumber tail)
{
	PGIOAlignedBlock tmp[MAX_GENERIC_XLOG_PAGES];
	Buffer		bufs[MAX_GENERIC_XLOG_PAGES];
	Page		pages[MAX_GENERIC_XLOG_PAGES];

	for (int base = 0; base < k; base += MAX_GENERIC_XLOG_PAGES)
	{
		int			batch = Min(k - base, MAX_GENERIC_XLOG_PAGES);

		for (int j = 0; j < batch; j++)
		{
			int			i = base + j;
			Page		page = tmp[j].data;
			SiftFreeListData *fl = FL(page);
			int			first = Min(n, i * (int) SIFT_FREELIST_CAP);

			sift_page_init(page, SIFT_PT_FREELIST, 0);
			fl->next = i + 1 < k ? blks[i + 1] : tail;
			fl->n = Min(n - first, (int) SIFT_FREELIST_CAP);
			memcpy(fl->ext, ext + first, fl->n * sizeof(SiftFreeExtent));
			SiftPageSetUsed(page, FL_USED(fl->n));
			bufs[j] = new_locked(index, blks[i]);
			pages[j] = page;
		}
		sift_log_pages(index, bufs, pages, batch);
		for (int j = 0; j < batch; j++)
			UnlockReleaseBuffer(bufs[j]);
	}
}

/* New free-list pages holding ext, chained in front of the current head */
static BlockNumber
write_free_pages(Relation index, Buffer metabuf, const SiftFreeExtent *ext, int n)
{
	int			k = (n + SIFT_FREELIST_CAP - 1) / SIFT_FREELIST_CAP;
	BlockNumber *blks = palloc(k * sizeof(BlockNumber));
	uint32		got;

	for (int i = 0; i < k; i++)
		blks[i] = alloc_blocks(index, metabuf, 1, 1, &got);
	write_chain(index, blks, k, ext, n, META(BufferGetPage(metabuf))->freelist_head);
	return blks[0];
}

/* What prepare_free learns of the free list: every record and page (to refuse a double free) and the first page with room */
typedef struct FreeScan
{
	SiftFreeExtent *have;		/* the records, and the pages of the list as one-block records */
	int			nhave;
	int			maxhave;
	BlockNumber room;			/* the first page with room for need records */
	int			need;
} FreeScan;

static bool
scan_free(BlockNumber blk, const SiftFreeListData *fl, void *arg)
{
	FreeScan   *s = arg;

	if (!BlockNumberIsValid(s->room) && SIFT_FREELIST_CAP - fl->n >= (uint32) s->need)
		s->room = blk;
	if (s->nhave + fl->n + 1 > s->maxhave)
	{
		s->maxhave = Max(64, 2 * (s->nhave + fl->n + 1));
		SIFT_REGROW_HUGE_IN(CurrentMemoryContext, s->have, s->maxhave * sizeof(SiftFreeExtent));
	}
	memcpy(s->have + s->nhave, fl->ext, fl->n * sizeof(SiftFreeExtent));
	s->nhave += fl->n;
	s->have[s->nhave++] = (SiftFreeExtent) {blk, 1};
	return true;
}

/*
 * Sorts and coalesces the release list, rejects blocks outside the index or
 * already free (a double free would hand one block to two owners), and finds
 * room: an existing free-list page (returned locked) or new logged pages.
 */
void
prepare_free(Relation index, Buffer metabuf, const SiftExtent *release, int nrelease,
			 FullTransactionId safexid, FreePlan *plan)
{
	SiftMetaPageData *meta = META(BufferGetPage(metabuf));
	SiftExtent *rel = palloc(nrelease * sizeof(SiftExtent));
	FreeScan	scan = {.room = InvalidBlockNumber};
	int			n = 0;

	memcpy(rel, release, nrelease * sizeof(SiftExtent));
	qsort(rel, nrelease, sizeof(SiftExtent), cmp_extent);
	plan->ext = palloc(nrelease * sizeof(SiftFreeExtent));
	for (int i = 0; i < nrelease; i++)
	{
		SiftFreeExtent *last = n > 0 ? &plan->ext[n - 1] : NULL;

		if (rel[i].nblocks == 0 || rel[i].start < FIRST_DATA_BLKNO ||
			(uint64) rel[i].start + rel[i].nblocks > meta->high_water)
			corrupt(index, "Released extent %u+%u lies outside blocks %u..%u.",
					rel[i].start, rel[i].nblocks, FIRST_DATA_BLKNO, meta->high_water - 1);
		if (last && last->start + last->nblocks > rel[i].start)
			corrupt(index, "Block %u is released twice.", rel[i].start);
		if (last && last->start + last->nblocks == rel[i].start)
			last->nblocks += rel[i].nblocks;
		else
			plan->ext[n++] = (SiftFreeExtent) {rel[i].start, rel[i].nblocks, safexid};
	}
	plan->n = n;

	scan.need = n;
	sift_freelist_walk(index, metabuf, scan_free, &scan);
	for (int j = 0; j < scan.nhave; j++)
	{
		const SiftFreeExtent *h = &scan.have[j];
		int			lo = 0,
					hi = n;

		while (lo < hi)
		{
			int			mid = lo + (hi - lo) / 2;

			if (plan->ext[mid].start < h->start + h->nblocks)
				lo = mid + 1;
			else
				hi = mid;
		}
		if (lo > 0 && plan->ext[lo - 1].start + plan->ext[lo - 1].nblocks > h->start)
			corrupt(index, "Block %u is released twice.", Max(plan->ext[lo - 1].start, h->start));
	}
	if (BlockNumberIsValid(scan.room))
		plan->flbuf = read_locked(index, scan.room, BUFFER_LOCK_EXCLUSIVE);
	else
		plan->newhead = write_free_pages(index, metabuf, plan->ext, n);
}

void
apply_free(SiftMetaPageData *meta, Page flpage, const FreePlan *plan)
{
	if (flpage)
	{
		SiftFreeListData *fl = FL(flpage);

		memcpy(fl->ext + fl->n, plan->ext, plan->n * sizeof(SiftFreeExtent));
		fl->n += plan->n;
		SiftPageSetUsed(flpage, FL_USED(fl->n));
	}
	else if (BlockNumberIsValid(plan->newhead))
		meta->freelist_head = plan->newhead;
}


/* Sorts by start and merges adjacent reusable records; returns the count */
static int
coalesce(SiftFreeExtent *ext, int n)
{
	int			m = 0;

	if (n > 1)
		qsort(ext, n, sizeof(SiftFreeExtent), cmp_free);
	for (int i = 0; i < n; i++)
	{
		SiftFreeExtent *last = m > 0 ? &ext[m - 1] : NULL;

		if (last && !FullTransactionIdIsValid(last->safexid) &&
			!FullTransactionIdIsValid(ext[i].safexid) && last->start + last->nblocks == ext[i].start)
			last->nblocks += ext[i].nblocks;
		else
			ext[m++] = ext[i];
	}
	return m;
}

static bool
collect_chain(BlockNumber blk, const SiftFreeListData *fl, void *arg)
{
	FreeChain  *c = arg;

	if (c->n + fl->n + c->npages + 1 > c->maxext)
	{
		c->maxext = Max(64, 2 * (c->n + (int) fl->n + c->npages + 1));
		SIFT_REGROW_HUGE_IN(CurrentMemoryContext, c->ext, c->maxext * sizeof(SiftFreeExtent));
	}
	if (c->npages + 1 > c->maxpage)
	{
		c->maxpage = Max(8, 2 * c->maxpage);
		SIFT_REGROW_HUGE_IN(CurrentMemoryContext, c->page, c->maxpage * sizeof(BlockNumber));
	}
	for (uint32 i = 0; i < fl->n; i++)
	{
		SiftFreeExtent *e = &c->ext[c->n++];

		*e = fl->ext[i];
		if (FullTransactionIdIsValid(e->safexid) && reusable(c->index, e->safexid, &c->horizon))
		{
			if (!FullTransactionIdIsValid(c->newest) || FullTransactionIdPrecedes(c->newest, e->safexid))
				c->newest = e->safexid;
			e->safexid = InvalidFullTransactionId;
			c->cleared++;
		}
	}
	c->page[c->npages++] = blk;
	return true;
}

/* metabuf is locked, which also guards the list. ext has room for the list's pages after the records */
void
read_chain(Relation index, Buffer metabuf, FreeChain *c, FullTransactionId horizon)
{
	*c = (FreeChain) {.index = index,.horizon = horizon};
	sift_freelist_walk(index, metabuf, collect_chain, c);
}

void
free_chain(FreeChain *c)
{
	if (c->ext != NULL)
		pfree(c->ext);
	if (c->page != NULL)
		pfree(c->page);
}

static void
coalesce_chain(FreeChain *c)
{
	c->n = coalesce(c->ext, c->n);
}

/* The pages of the list itself as free records, for when the list that holds them is replaced */
static void
free_own_pages(FreeChain *c)
{
	for (int i = 0; i < c->npages; i++)
		c->ext[c->n++] = (SiftFreeExtent) {c->page[i], 1};
	coalesce_chain(c);
}

/* Where the reusable blocks at the end of the relation start: the last of the sorted, coalesced records if it ends at hwm, else hwm */
static BlockNumber
free_tail(const FreeChain *c, BlockNumber hwm)
{
	const SiftFreeExtent *last = c->n > 0 ? &c->ext[c->n - 1] : NULL;

	return last && !FullTransactionIdIsValid(last->safexid) && last->start + last->nblocks == hwm ?
		last->start : hwm;
}

/* The records the new pages of the list used up leave it: one pass, however many there are */
static void
drop_empty(FreeChain *c)
{
	int			kept = 0;

	for (int i = 0; i < c->n; i++)
		if (c->ext[i].nblocks > 0)
			c->ext[kept++] = c->ext[i];
	c->n = kept;
}

/*
 * Writes the free list anew as one sorted, coalesced chain in blocks that are free now, then switches
 * the head in one record; the old chain pages become free records. A crash before the switch leaves
 * the old chain intact. trim: the free run at the end of the relation also leaves the list and the
 * high-water mark moves to its start (the caller then truncates the file, after this record: a
 * relation longer than the mark is harmless, one shorter is not). With trim, returns the new mark, or
 * InvalidBlockNumber when there is nothing to give back (nothing is written then).
 */
static BlockNumber
rewrite_chain(Relation index, Buffer metabuf, FreeChain *c, bool trim)
{
	BlockNumber hwm = META(BufferGetPage(metabuf))->high_water;
	BlockNumber newhwm = hwm;
	SiftMetaPageData *meta;
	BlockNumber *blks;
	SiftXlog state;
	int			k;

	coalesce_chain(c);
	k = (c->n + c->npages + SIFT_FREELIST_CAP - 1) / SIFT_FREELIST_CAP;
	blks = palloc(k * sizeof(BlockNumber));
	/* New pages come from free records, never from the live old chain; a trim never extends the relation */
	for (int i = 0, j = 0; i < k; i++)
	{
		while (j < c->n && (FullTransactionIdIsValid(c->ext[j].safexid) || c->ext[j].nblocks == 0))
			j++;
		if (j == c->n && trim)
		{
			drop_empty(c);
			return InvalidBlockNumber;
		}
		if (j == c->n)
			blks[i] = extend_free(index, metabuf, 1);
		else
		{
			blks[i] = c->ext[j].start++;
			c->ext[j].nblocks--;
		}
	}
	drop_empty(c);
	free_own_pages(c);
	if (trim && (newhwm = free_tail(c, hwm)) == hwm)
		return InvalidBlockNumber;
	if (trim)
		c->n--;
	if (c->cleared > 0 && !space_exclusive)
		(void) sift_wal_snapshot_conflict(index, InvalidBlockNumber, c->newest);
	write_chain(index, blks, k, c->ext, c->n, InvalidBlockNumber);
	state = sift_xlog_start(index);
	meta = META(sift_xlog_register(&state, metabuf, 0));
	meta->freelist_head = blks[0];
	if (trim)
		meta->high_water = newhwm;
	sift_xlog_finish(&state);
	return newhwm;
}

/*
 * What the cut of the file counts as reusable (InvalidFullTransactionId: what the horizon says). A lazy VACUUM releases with the next xid
 * (xid_safexid) and cuts under AccessExclusiveLock, which keeps every reader out, so for it every record is reusable.
 */
/*
 * The online cut (P7a): while a standby streams, the free end of the file goes under an ExclusiveLock, which a standby does not replay, and no reader is kept
 * out. It is safe only for blocks that no snapshot can read any more: the cut counts as reusable what the horizon says (the oldest snapshot of the server, with
 * the feedback of a standby when hot_standby_feedback is on) and not every record, which the AccessExclusiveLock cut of a VACUUM may do because it keeps every
 * reader out. A record released after the oldest snapshot stays in the file until that snapshot ends. With sift.standby_conflicts the records the cut clears
 * are logged as a recovery conflict (rewrite_chain), so a standby without feedback waits for or cancels the snapshots that may still read them.
 */
static bool cut_online = false;

void
sift_store_cut_online(bool on)
{
	cut_online = on;
}

static FullTransactionId
cut_horizon(void)
{
	if (cut_online)
		return InvalidFullTransactionId;
	return sift_in_vacuum() ? FullTransactionIdFromU64(PG_UINT64_MAX) : InvalidFullTransactionId;
}

/* Clears the safexid of free-list records past the horizon and coalesces adjacent reusable records */
int
sift_recycle(Relation index)
{
	Buffer		metabuf = lock_meta(index, BUFFER_LOCK_EXCLUSIVE);
	FreeChain	c;
	int			raw;

	read_chain(index, metabuf, &c, InvalidFullTransactionId);
	raw = c.n;
	coalesce_chain(&c);
	if (c.npages == 0 || (c.cleared == 0 && c.n == raw && c.npages == 1))
		c.cleared = 0;
	else
		rewrite_chain(index, metabuf, &c, false);
	UnlockReleaseBuffer(metabuf);
	free_chain(&c);
	return c.cleared;
}

BlockNumber
sift_store_tail_blocks(Relation index)
{
	Buffer		metabuf = lock_meta(index, BUFFER_LOCK_SHARE);
	BlockNumber hwm = META(BufferGetPage(metabuf))->high_water;
	FreeChain	c;
	BlockNumber tail = hwm;

	read_chain(index, metabuf, &c, cut_horizon());
	if (c.npages > 0)
	{
		coalesce_chain(&c);
		free_own_pages(&c);
		tail = free_tail(&c, hwm);
	}
	UnlockReleaseBuffer(metabuf);
	free_chain(&c);
	return RelationGetNumberOfBlocks(index) - tail;
}

/*
 * No backend uses the index (the caller holds AccessExclusiveLock), so none holds a directory copy, a
 * scan or a cached block number (see below) that the truncation could outdate; a standby replays
 * the lock first and cancels what holds one there.
 */
/* STOR[STOR-F2-08]: F1 freelist truncate floor and min-run blindness (8 MB / 128 KB holes) */
BlockNumber
sift_store_truncate(Relation index)
{
	Buffer		metabuf = lock_meta(index, BUFFER_LOCK_EXCLUSIVE);
	BlockNumber hwm = META(BufferGetPage(metabuf))->high_water;
	BlockNumber newhwm = InvalidBlockNumber;
	BlockNumber nblocks;
	FreeChain	c;

	read_chain(index, metabuf, &c, cut_horizon());
	if (c.npages > 0)
		newhwm = rewrite_chain(index, metabuf, &c, true);
	UnlockReleaseBuffer(metabuf);
	free_chain(&c);
	/* a crash between the record and the truncation left a file longer than the mark: it ends there too */
	if (!BlockNumberIsValid(newhwm))
		newhwm = hwm;
	if ((nblocks = RelationGetNumberOfBlocks(index)) <= newhwm)
		return 0;
	if (space_exclusive || cut_online)
		SIFT_SPACE_TEST_POINT(3);
	RelationTruncate(index, newhwm);
	/*
	 * A backend appending to the write buffer keeps the blocks of its lane tails in the relcache
	 * entry (sift_wbuf_append), validated by reading them, and a block past the new end cannot be
	 * read. Their next lock on the index happens after ours is released, and takes this message first.
	 */
	invalidate_mapping(index);
	return nblocks - newhwm;
}
