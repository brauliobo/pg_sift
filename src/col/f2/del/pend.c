/*
 * col/f2/del/pend.c - the pending deletes of a partition (col/f2/del/pend.h).
 */
#include "core/host.h"

#include "miscadmin.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"

#include "col/granule/granule.h"
#include "col/f2/del/pend.h"
#include "core/errctx.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/vm_xlog.h"
#include "core/f2/walk.h"
#include "core/page_io.h"
#include "core/sift.h"
#include "core/wal_conflict.h"

#define PD(p)	((SiftPendDelPageData *) SiftPageGetData(p))

/* The records the page holds, runs as one pair each */
static int
pd_held(Page page)
{
	return (int) ((SiftPageGetUsed(page) - offsetof(SiftPendDelPageData, recs)) / sizeof(SiftPendDelRec));
}

static void
pd_seal(Page page, int held)
{
	SiftPageSetUsed(page, offsetof(SiftPendDelPageData, recs) + held * sizeof(SiftPendDelRec));
	sift_page_seal(page);
}

/* The records the page holds, runs made pairs again, into out (room for cap): -1 when they are more than cap, or a run has no second half */
static int
pd_decode(Page page, SiftPendDelRec *out, int cap)
{
	const SiftPendDelRec *in = PD(page)->recs;
	int			held = pd_held(page),
				n = 0;

	for (int i = 0; i < held; i++)
	{
		if ((in[i].tid & SIFT_PD_TID_RUN) == 0)
		{
			if (n == cap)
				return -1;
			out[n++] = in[i];
			continue;
		}
		if (i + 1 == held || in[i + 1].xmax > (uint32) (cap - n) / 2)
			return -1;
		for (uint32 k = 0; k < in[i + 1].xmax; k++)
		{
			out[n++] = (SiftPendDelRec) {.tid = (in[i].tid & ~SIFT_PD_TID_RUN) + k,.xmax = in[i].xmax,.cmax = in[i].cmax};
			out[n++] = (SiftPendDelRec) {.tid = in[i + 1].tid + k,.xmax = InvalidTransactionId,.cmax = 0};
		}
		i++;
	}
	return n;
}

static int
pd_put(Page page, const SiftPendDelRec *recs, int n, SiftXlPdAppend *rec, SiftPendDelRec *enc)
{
	int			held;
	int			have = rec->is_new ? 0 : pd_held(page);
	int			count = rec->is_new ? 0 : PD(page)->nrecs;

	rec->take = sift_pd_encode(recs, n, SIFT_PEND_DEL_CAP - have, count, enc, &held);
	rec->held = held;
	sift_pd_range_meta(recs, rec);
	return rec->take;
}

static int
pd_room(Page page, const SiftPendDelRec *recs, int n, uint16 waiting)
{
	int			held;

	if ((PD(page)->flags & SIFT_PEND_DEL_SETTLED) != 0 || (PD(page)->flags & SIFT_PEND_DEL_WAIT_MASK) != waiting)
		return 0;
	return sift_pd_encode(recs, n, SIFT_PEND_DEL_CAP - pd_held(page), PD(page)->nrecs, NULL, &held);
}

/* The page of a chain, checked: share-locked to read it, exclusively to change it */
Buffer
sift_pd_lock_page(Relation rel, BlockNumber blk, uint32 part_id, int lockmode)
{
	Buffer		buf = sift_blk_read(rel, blk, lockmode);
	Page		page = BufferGetPage(buf);

	sift_page_expect(rel, page, blk, SIFT_PT_PEND_DEL, 0, part_id);
	if (PD(page)->magic != SIFT_PEND_DEL_MAGIC || !sift_page_sum_ok(page) || SiftPageGetUsed(page) < offsetof(SiftPendDelPageData, recs) || pd_held(page) > (int) SIFT_PEND_DEL_CAP || pd_held(page) > PD(page)->nrecs)
		SIFT_CORRUPT(rel, "Block %u: the pending deletes of partition %u are damaged.", blk, part_id);
	return buf;
}

SiftPendDelIndex *
sift_pdel_idx_build(const uint64 *tids, int n)
{
	SiftPendDelIndex *px = palloc0(sizeof(SiftPendDelIndex));
	Size		slots = pg_nextpower2_size_t(Max((Size) n * 2, 16));

	px->n = n;
	px->mask = (uint32) (slots - 1);
	/* check-memory: allow the addresses of one chain of pending deletes, as many as the chain decodes to */
	px->htab = MemoryContextAllocHuge(CurrentMemoryContext, slots * sizeof(uint64));
	memset(px->htab, 0, slots * sizeof(uint64));
	px->tid_min = PG_UINT64_MAX;
	for (int i = 0; i < n; i++)
	{
		uint32		slot = (uint32) ((tids[i] * UINT64CONST(0x9E3779B97F4A7C15)) >> 32) & px->mask;

		px->tid_min = Min(px->tid_min, tids[i]);
		px->tid_max = Max(px->tid_max, tids[i]);
		px->blk_bloom |= sift_tid_block_bit(tids[i]);
		while (px->htab[slot] != 0 && px->htab[slot] != tids[i])
			slot = (slot + 1) & px->mask;
		px->htab[slot] = tids[i];
	}
	return px;
}

SiftPendDelIndex *
sift_pdel_idx_chain(const uint64 *disk, int ndisk, const SiftPendDelIndex *parent)
{
	SiftPendDelIndex *px;

	if (ndisk == 0)
		return (SiftPendDelIndex *) parent;
	px = sift_pdel_idx_build(disk, ndisk);
	if (parent != NULL)
	{
		px->parent = parent;
		px->tid_min = Min(px->tid_min, parent->tid_min);
		px->tid_max = Max(px->tid_max, parent->tid_max);
		px->blk_bloom |= parent->blk_bloom;
	}
	return px;
}

void
sift_pdel_idx_release(SiftPendDelIndex *px, const SiftPendDelIndex *parent)
{
	if (px != parent)
		sift_pdel_idx_free(px);
}

void
sift_pdel_idx_free(SiftPendDelIndex *px)
{
	if (px == NULL)
		return;
	if (px->htab != NULL)
		pfree(px->htab);
	pfree(px);
}

static bool
pair_kept(const SiftPendDelRec *recs, int i, int n)
{
	return (recs[i].tid & SIFT_PD_TID_UPDATED) != 0 && i + 1 < n && TransactionIdIsNormal(recs[i].xmax) && !GlobalVisCheckRemovableXid(NULL, recs[i].xmax);
}

int
sift_pend_del_unpair(SiftPendDelRec *recs, int n, int spare, SiftPendDelRec **keep, int *nkeep)
{
	int			out = 0;

	*nkeep = 0;
	for (int i = 0; i < n; i++)
		*nkeep += 2 * ((recs[i].tid & SIFT_PD_TID_SUCC) == 0 && pair_kept(recs, i, n));
	/* check-memory: allow the pairs a fold keeps of one chain */
	*keep = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(*nkeep + spare, 1) * sizeof(SiftPendDelRec));
	*nkeep = 0;
	for (int i = 0; i < n; i++)
	{
		if ((recs[i].tid & SIFT_PD_TID_SUCC) != 0)
			continue;
		if (pair_kept(recs, i, n))
		{
			(*keep)[(*nkeep)++] = recs[i];
			(*keep)[(*nkeep)++] = recs[i + 1];
		}
		recs[out] = recs[i];
		recs[out++].tid &= SIFT_PD_TID_MASK;
	}
	return out;
}

#ifdef SIFT_TESTING
uint64		sift_pend_del_reads = 0;
#endif

/* The records of the chain from the oldest page: a chain made new (SIFT_PEND_DEL_REV) is walked from its newest page back, a forward one from its first; the pages are in the order of */
static SiftPendDelRec *
read_chain(Relation rel, uint64 part_id, BlockNumber head, BlockNumber *settled, int *n, BlockNumber **pages, int *npages, SiftPendDelSnap *snap, bool single_page)
{
	int			cap = 8,
				np = 0;
	int64		total = 0;
	BlockNumber *blks = palloc(cap * sizeof(BlockNumber));
	SiftPendDelRec **chunk = palloc(cap * sizeof(SiftPendDelRec *));
	int		   *nrecs = palloc(cap * sizeof(int));
	SiftPendDelRec *out;
	bool		rev = false;
	SiftWalk	w = SIFT_WALK_INIT(rel, "the pending deletes");

#ifdef SIFT_TESTING
	sift_pend_del_reads++;
#endif

	if (settled != NULL)
		*settled = InvalidBlockNumber;
	if (snap != NULL)
		*snap = (SiftPendDelSnap) {.head_blk = head,.tail_blk = InvalidBlockNumber,.tail_next_blk = InvalidBlockNumber};
	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf;
		Page		page;

		buf = sift_pd_lock_page(rel, blk, (uint32) part_id, BUFFER_LOCK_SHARE);
		page = BufferGetPage(buf);
		if (settled != NULL && (PD(page)->flags & SIFT_PEND_DEL_SETTLED) != 0)
		{
			*settled = blk;
			UnlockReleaseBuffer(buf);
			break;
		}
		if (np == cap)
		{
			cap *= 2;
			blks = repalloc(blks, cap * sizeof(BlockNumber));
			chunk = repalloc(chunk, cap * sizeof(SiftPendDelRec *));
			nrecs = repalloc(nrecs, cap * sizeof(int));
		}
		rev = np == 0 ? (PD(page)->flags & SIFT_PEND_DEL_REV) != 0 : rev;
		if (snap != NULL && (np == 0 || !rev))
		{
			snap->tail_blk = blk;
			snap->tail_next_blk = PD(page)->next_blk;
			snap->tail_lsn = PageGetLSN(page);
			snap->tail_nrecs = PD(page)->nrecs;
			snap->tail_held = (uint16) pd_held(page);
			snap->tail_wait = PD(page)->flags & SIFT_PEND_DEL_WAIT_MASK;
			snap->rev = rev;
		}
		blks[np] = blk;
		nrecs[np] = PD(page)->nrecs;
		chunk[np] = palloc(Max(nrecs[np], 1) * sizeof(SiftPendDelRec));
		if (pd_decode(page, chunk[np], nrecs[np]) != nrecs[np])
			SIFT_CORRUPT(rel, "Block %u: the pending deletes of partition %u are damaged.", blk, (uint32) part_id);
		total += nrecs[np];
		np++;
		if (total > INT_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the pending deletes of partition %u hold more than %d records", (uint32) part_id, INT_MAX),
							errhint("End the transactions that hold old snapshots, then VACUUM the table so that a fold drops the settled pairs.")));
		blk = single_page ? InvalidBlockNumber : PD(page)->next_blk;
		UnlockReleaseBuffer(buf);
	}
	/* check-memory: allow the records of the pages of one chain: the fold at SIFT_PEND_DEL_FOLD_PAGES pages bounds the unsettled ones, the horizon the settled pairs, runs that decode past 1 GB */
	out = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(total, 1) * sizeof(SiftPendDelRec));
	*n = 0;
	for (int i = 0; i < np; i++)
	{
		int			at = rev ? np - 1 - i : i;

		memcpy(out + *n, chunk[at], nrecs[at] * sizeof(SiftPendDelRec));
		*n += nrecs[at];
		pfree(chunk[at]);
	}
	if (rev)
		for (int i = 0; i < np / 2; i++)
		{
			BlockNumber t = blks[i];

			blks[i] = blks[np - 1 - i];
			blks[np - 1 - i] = t;
		}
	if (pages != NULL)
		*pages = blks;
	else
		pfree(blks);
	if (npages != NULL)
		*npages = np;
	pfree(chunk);
	pfree(nrecs);
	return out;
}

SiftPendDelRec *
sift_pend_del_read(Relation rel, uint64 part_id, BlockNumber head, int *n, BlockNumber **pages, int *npages)
{
	return read_chain(rel, part_id, head, NULL, n, pages, npages, NULL, false);
}

SiftPendDelRec *
sift_pend_del_read_live(Relation rel, uint64 part_id, BlockNumber head, int *n)
{
	BlockNumber settled = InvalidBlockNumber;

	return read_chain(rel, part_id, head, &settled, n, NULL, NULL, NULL, false);
}

static BlockNumber
trim_settled(Relation rel, uint32 part_id, BlockNumber head, BlockNumber **released, int *nreleased)
{
	int			n = 0,
				keep = 0;
	Size		cap = 8;
	BlockNumber *blocks = palloc(cap * sizeof(BlockNumber));
	FullTransactionId removed = InvalidFullTransactionId;
	SiftWalk	w = SIFT_WALK_INIT(rel, "the pending deletes");

	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = sift_pd_lock_page(rel, blk, part_id, BUFFER_LOCK_SHARE);
		const SiftPendDelPageData *pd = PD(BufferGetPage(buf));

		blocks[n++] = blk;
		if (!GlobalVisCheckRemovableFullXid(NULL, pd->max_xid))
		{
			keep = n;
			removed = InvalidFullTransactionId;
		}
		else if (FullTransactionIdFollows(pd->max_xid, removed))
			removed = pd->max_xid;
		blk = pd->prev_blk;
		UnlockReleaseBuffer(buf);
		if (n == cap)
			blocks = repalloc_extended(blocks, (cap *= 2) * sizeof(BlockNumber), MCXT_ALLOC_HUGE);
	}
	if (keep == n)
	{
		pfree(blocks);
		return head;
	}
	*released = blocks + keep;
	*nreleased = n - keep;
	(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, removed);
	if (keep == 0)
		return InvalidBlockNumber;

	SiftXlog	x = sift_xlog_start(rel);
	Page		pg = sift_xlog_register(&x, sift_pd_lock_page(rel, blocks[keep - 1], part_id, BUFFER_LOCK_EXCLUSIVE), 0);

	PD(pg)->prev_blk = InvalidBlockNumber;
	pd_seal(pg, pd_held(pg));
	sift_xlog_done(&x);
	return head;
}

SiftPendDelRec *
sift_pend_del_read_unsettled(Relation rel, uint64 part_id, BlockNumber head, BlockNumber *settled,
							int *n, BlockNumber **pages, int *npages, BlockNumber **released, int *nreleased)
{
	SiftPendDelRec *recs = read_chain(rel, part_id, head, settled, n, pages, npages, NULL, false);

	if (*settled != InvalidBlockNumber)
		*settled = trim_settled(rel, (uint32) part_id, *settled, released, nreleased);
	return recs;
}

SiftPendDelRec *
sift_pend_del_read_unsettled_ro(Relation rel, uint64 part_id, BlockNumber head, BlockNumber *settled,
								int *n, BlockNumber **pages, int *npages, SiftPendDelSnap *snap)
{
	return read_chain(rel, part_id, head, settled, n, pages, npages, snap, false);
}

BlockNumber
sift_pend_del_trim_settled(Relation rel, uint32 part_id, BlockNumber head, BlockNumber **released, int *nreleased)
{
	return trim_settled(rel, part_id, head, released, nreleased);
}

bool
sift_pend_del_tail_suffix(Relation rel, uint64 part_id, const SiftPendDelSnap *snap,
						  const SiftPendDelRec *prefix, int nprefix, SiftPendDelRec **suffix, int *nsuffix)
{
	Buffer		buf;
	Page		page;
	const SiftPendDelPageData *pd;
	uint16		nrecs, held, wait;
	BlockNumber next_blk;
	SiftPendDelRec *tmp;
	int			decoded = 0;

	*suffix = NULL;
	*nsuffix = 0;
	if (snap->tail_blk == InvalidBlockNumber)
		return true;
	buf = sift_pd_lock_page(rel, snap->tail_blk, (uint32) part_id, BUFFER_LOCK_SHARE);
	page = BufferGetPage(buf);
	pd = PD(page);
	nrecs = pd->nrecs;
	held = (uint16) pd_held(page);
	wait = pd->flags & SIFT_PEND_DEL_WAIT_MASK;
	next_blk = pd->next_blk;
	if (PageGetLSN(page) == snap->tail_lsn && nrecs == snap->tail_nrecs &&
		held == snap->tail_held && next_blk == snap->tail_next_blk && wait == snap->tail_wait)
	{
		UnlockReleaseBuffer(buf);
		return true;
	}
	if ((pd->flags & SIFT_PEND_DEL_SETTLED) != 0 || wait != snap->tail_wait ||
		next_blk != snap->tail_next_blk || nrecs < snap->tail_nrecs || held < snap->tail_held ||
		nprefix < snap->tail_nrecs)
	{
		UnlockReleaseBuffer(buf);
		return false;
	}
	UnlockReleaseBuffer(buf);
	tmp = read_chain(rel, part_id, snap->tail_blk, NULL, &decoded, NULL, NULL, NULL, true);
	if (decoded != nrecs ||
		(snap->tail_nrecs > 0 &&
		 memcmp(tmp, prefix + (nprefix - snap->tail_nrecs), (Size) snap->tail_nrecs * sizeof(SiftPendDelRec)) != 0))
		return false;
	if (nrecs > snap->tail_nrecs)
	{
		*suffix = tmp + snap->tail_nrecs;
		*nsuffix = nrecs - snap->tail_nrecs;
	}
	return true;
}

SiftChainStamp
sift_pend_del_stamp(Relation rel, uint64 part_id, BlockNumber head, SiftPendDelScope scope)
{
	SiftChainStamp st = {0};
	SiftWalk	w = SIFT_WALK_INIT(rel, "the pending deletes");

	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf;
		const SiftPendDelPageData *pd;

		buf = sift_pd_lock_page(rel, blk, (uint32) part_id, BUFFER_LOCK_SHARE);
		pd = PD(BufferGetPage(buf));
		if (scope == SIFT_PD_CHAIN_UNSETTLED && (pd->flags & SIFT_PEND_DEL_SETTLED) != 0)
		{
			UnlockReleaseBuffer(buf);
			break;
		}
		st.lsn += PageGetLSN(BufferGetPage(buf));
		st.count += pd->nrecs;
		st.pages++;
		if (!FullTransactionIdIsValid(st.max_xid) || FullTransactionIdFollows(pd->max_xid, st.max_xid))
			st.max_xid = pd->max_xid;
		blk = pd->next_blk;
		UnlockReleaseBuffer(buf);
	}
	return st;
}

SiftMetaNew
sift_meta_new(Relation rel, SiftUncommittedGuard *guard)
{
	BlockNumber blk = sift_uncommitted_guard_alloc_meta(guard, rel);

	return (SiftMetaNew) {blk, sift_manifest_new_gen(rel, 1)};
}

void
sift_meta_new_release(Relation rel, SiftMetaNew page)
{
	int			n = 1;

	sift_fsm_release_unpublished_blocks(rel, &page.blk, &n);
}

BlockNumber
sift_pend_del_first(SiftXlog *x, Relation rel, SiftMetaNew page, uint64 part_id, const SiftPendDelRec *recs, int n)
{
	SiftPendDelRec enc[SIFT_PEND_DEL_CAP];
	Page		pg = sift_xlog_register(x, sift_blk_new(rel, page.blk), GENERIC_XLOG_FULL_IMAGE);
	SiftXlPdAppend rec = {.gen = page.gen,.part_id = (uint32) part_id,.prev_blk = InvalidBlockNumber,
		.add_flags = sift_pd_set_chain_pages(SIFT_PEND_DEL_REV, 1),.is_new = 1};
	int			took = pd_put(pg, recs, n, &rec, enc);

	sift_pd_apply(pg, &rec, enc);
	SIFT_INVARIANT(took == n, "the first page of pending deletes holds all of its records");
	return page.blk;
}

/* Forward chains link the new page in a second record, after initializing it. */
static int
write_forward_page(Relation rel, uint32 part_id, BlockNumber *blk, const SiftPendDelRec *recs, int n, uint16 waiting)
{
	SiftMetaNew page = sift_meta_new(rel, NULL);
	SiftXlog	x = sift_xlog_start(rel);
	Page		pg = sift_xlog_register(&x, sift_blk_new(rel, page.blk), GENERIC_XLOG_FULL_IMAGE);
	SiftPendDelRec enc[SIFT_PEND_DEL_CAP];
	SiftXlPdAppend rec = {.gen = page.gen,.part_id = part_id,.prev_blk = InvalidBlockNumber,.add_flags = waiting,.is_new = 1};
	int			took = pd_put(pg, recs, n, &rec, enc);

	sift_pd_apply(pg, &rec, enc);
	sift_xlog_done(&x);
	*blk = page.blk;
	return took;
}

static BlockNumber
tail_of(Relation rel, uint32 part_id, BlockNumber head, int *pages)
{
	BlockNumber blk = head;
	SiftWalk	w = SIFT_WALK_INIT(rel, "the pending deletes");

	*pages = 0;
	for (;;)
	{
		Buffer		buf;
		BlockNumber next;

		sift_walk_step(&w, blk);
		buf = sift_pd_lock_page(rel, blk, part_id, BUFFER_LOCK_SHARE);
		next = PD(BufferGetPage(buf))->next_blk;
		UnlockReleaseBuffer(buf);
		(*pages)++;
		if (next == InvalidBlockNumber)
			return blk;
		blk = next;
	}
}

/* The page an append goes to, locked exclusively: the newest of a chain made new, and the last of a forward one (walked to); *pages is the length of the chain */
static Buffer
append_target(Relation rel, uint32 part_id, BlockNumber head, int *pages)
{
	Buffer		buf = sift_pd_lock_page(rel, head, part_id, BUFFER_LOCK_EXCLUSIVE);

	if (PD(BufferGetPage(buf))->flags & SIFT_PEND_DEL_REV)
	{
		*pages = sift_pd_chain_pages(PD(BufferGetPage(buf))->flags);
		return buf;
	}
	UnlockReleaseBuffer(buf);
	return sift_pd_lock_page(rel, tail_of(rel, part_id, head, pages), part_id, BUFFER_LOCK_EXCLUSIVE);
}

static bool
place_target(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, const SiftPendDelRec *recs, int n)
{
	int			pages;
	Buffer		buf;
	Page		pg;
	bool		ok;

	buf = append_target(rel, (uint32) e->part_id, tv->pd_head, &pages);
	pg = BufferGetPage(buf);
	if (pd_room(pg, recs, n, 0) != n)
	{
		UnlockReleaseBuffer(buf);
		return false;
	}
	if (BufferGetBlockNumber(buf) == tv->pd_head)
	{
		ok = !sift_pend_del_chain_ready_at(rel, e, tv, pg, SIFT_PEND_DEL_FOLD_PAGES, 0, false, false, NULL);
		UnlockReleaseBuffer(buf);
		return ok;
	}
	UnlockReleaseBuffer(buf);
	return !sift_pend_del_chain_ready_at(rel, e, tv, NULL, SIFT_PEND_DEL_FOLD_PAGES, 0, false, false, NULL);
}

bool
sift_pend_del_can_place(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, const SiftPendDelRec *recs, int n)
{
	int			held;

	return tv->pd_head == InvalidBlockNumber ? sift_pd_encode(recs, n, SIFT_PEND_DEL_CAP, 0, NULL, &held) == n :
		place_target(rel, e, tv, recs, n);
}

Buffer
sift_pend_del_try_lock(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, const SiftPendDelRec *recs, int n, bool *legacy_forward)
{
	Buffer		buf;
	Page		pg;

	*legacy_forward = false;
	if (tv->pd_head == InvalidBlockNumber)
		return InvalidBuffer;
	buf = sift_pd_lock_page(rel, tv->pd_head, (uint32) e->part_id, BUFFER_LOCK_EXCLUSIVE);
	pg = BufferGetPage(buf);
	if ((PD(pg)->flags & SIFT_PEND_DEL_REV) == 0)
	{
		UnlockReleaseBuffer(buf);
		*legacy_forward = true;
		return InvalidBuffer;
	}
	if (pd_room(pg, recs, n, 0) != n ||
		sift_pend_del_chain_ready_at(rel, e, tv, pg, SIFT_PEND_DEL_FOLD_PAGES, 0, false, false, NULL))
	{
		UnlockReleaseBuffer(buf);
		return InvalidBuffer;
	}
	return buf;
}

Page
sift_pend_del_place(SiftXlog *x, Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, Buffer locked_buf, const SiftPendDelRec *recs, int n)
{
	int			pages;
	Buffer		buf = locked_buf != InvalidBuffer ? locked_buf : append_target(rel, (uint32) e->part_id, tv->pd_head, &pages);
	SiftPendDelRec enc[SIFT_PEND_DEL_CAP];
	SiftXlPdAppend rec = {0};
	Page		pg = sift_xlog_register(x, buf, 0);
	int			took = pd_put(pg, recs, n, &rec, enc);

	sift_pd_apply(pg, &rec, enc);
	SIFT_INVARIANT(took == n, "pending deletes fit after the preflight under the partition lock");
	return pg;
}

static BlockNumber
write_chain_pages(Relation rel, uint64 part_id, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const uint8 *key_lo,
				  BlockNumber head, int *pages, bool count_pages, uint16 flags, const SiftPendDelRec *recs, int n, bool commit)
{
	MemoryContext old_cx = CurrentMemoryContext;
	SiftUncommittedGuard *guard = palloc(sizeof(*guard));
	volatile bool committed = false;
	BlockNumber volatile cur = head;

	sift_uncommitted_guard_init(guard, rel);
	PG_TRY();
	{
		BlockNumber b = head;

		sift_pd_write_new_pages(rel, (uint32) part_id, &b, pages, count_pages, flags, recs, n, guard);
		if (commit)
		{
			SiftChainStamp st = b != InvalidBlockNumber ? sift_pend_del_stamp(rel, part_id, b, SIFT_PD_CHAIN_ALL) : (SiftChainStamp) {0};

			sift_part_tail_commit_heads(rel, entry, tv, &(SiftManifestEdit) {
				.part_id = part_id,.key_lo = key_lo,.set_pend_del = true,
				.new_pend_del_blk = b,.new_pend_del_pages = st.pages,.new_pend_del_recs = st.count,.committed = &committed
			});
		}
		sift_uncommitted_guard_disarm(guard);
		cur = b;
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (committed)
			sift_uncommitted_guard_disarm(guard);
		else
			sift_uncommitted_guard_abort_quiet(guard);
		RESUME_INTERRUPTS();
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	pfree(guard);
	return cur;
}

/* The records past the end of a chain made new, as new pages that each name the one before: MAX_GENERIC_XLOG_PAGES of them to a record of the log, and one commit of the manifest for the newest */
static void
grow_chain(Relation rel, uint64 part_id, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const uint8 *key_lo,
		   BlockNumber *head, int *pages, const SiftPendDelRec *recs, int n, uint16 waiting)
{
	*head = write_chain_pages(rel, part_id, entry, tv, key_lo, *head, pages, true, waiting, recs, n, true);
}

/* The records after the last page of the chain, which is full, are all placed (a chain made new) or one page of them is (a forward one: the last page links to it); how many */
static int
extend_chain(Relation rel, uint64 part_id, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const uint8 *key_lo,
			 BlockNumber *head, Buffer buf, int *pages, const SiftPendDelRec *recs, int n, uint16 waiting)
{
	BlockNumber old = BufferGetBlockNumber(buf);
	bool		rev = (PD(BufferGetPage(buf))->flags & SIFT_PEND_DEL_REV) != 0;
	int			take;
	MemoryContext old_cx = CurrentMemoryContext;
	uint32		holdoff;
	SiftXlog   *x;
	Buffer volatile locked_buf = InvalidBuffer;
	Page		pg;
	BlockNumber volatile blk = InvalidBlockNumber;

	UnlockReleaseBuffer(buf);
	if (rev)
	{
		grow_chain(rel, part_id, entry, tv, key_lo, head, pages, recs, n, waiting);
		return n;
	}
	take = write_forward_page(rel, (uint32) part_id, (BlockNumber *) &blk, recs, n, waiting);
	holdoff = InterruptHoldoffCount;
	x = palloc0(sizeof(*x));
	PG_TRY();
	{
		locked_buf = sift_pd_lock_page(rel, old, (uint32) part_id, BUFFER_LOCK_EXCLUSIVE);
		*x = sift_xlog_start(rel);
		pg = sift_xlog_register(x, locked_buf, 0);
		locked_buf = InvalidBuffer;
		PD(pg)->next_blk = blk;
		PD(pg)->flags |= SIFT_PEND_DEL_SEALED;
		pd_seal(pg, pd_held(pg));
		sift_xlog_done(x);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		sift_xlog_catch_release(x, holdoff, locked_buf);
		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		if (blk != InvalidBlockNumber)
		{
			HOLD_INTERRUPTS();
			sift_fsm_release_blocks_quiet(rel, (const BlockNumber *) &blk, 1);
			RESUME_INTERRUPTS();
		}
		sift_fsm_note_orphans(&rel->rd_locator);
		pfree(x);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	pfree(x);
	(*pages)++;
	return take;
}

BlockNumber
sift_pend_del_settle(Relation rel, uint64 part_id, BlockNumber settled, const SiftPendDelRec *recs, int n)
{
	return write_chain_pages(rel, part_id, NULL, NULL, NULL, settled, NULL, false, SIFT_PEND_DEL_SETTLED, recs, n, false);
}

BlockNumber
sift_pend_del_chain(Relation rel, uint64 part_id, BlockNumber below, const SiftPendDelRec *recs, int n, uint16 waiting)
{
	int			pages = 0;

	return write_chain_pages(rel, part_id, NULL, NULL, NULL, below, &pages, true, waiting, recs, n, false);
}

typedef struct PendAllocVec
{
	BlockNumber *v;
	int			n;
	int			cap;
} PendAllocVec;

void
sift_pend_del_release_until(Relation rel, uint64 part_id, BlockNumber head, BlockNumber stop)
{
	PendAllocVec *vec = palloc0(sizeof(*vec));

	if (head == InvalidBlockNumber || head == stop)
	{
		pfree(vec);
		return;
	}
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		SiftWalk	w = SIFT_WALK_INIT(rel, "pending deletes rollback");

		for (BlockNumber blk = head; blk != stop && sift_walk_on(&w, blk);)
		{
			Buffer		buf = sift_pd_lock_page(rel, blk, (uint32) part_id, BUFFER_LOCK_SHARE);
			BlockNumber next_blk = PD(BufferGetPage(buf))->next_blk;

			UnlockReleaseBuffer(buf);
			if (vec->n == vec->cap)
			{
				int			ncap = (int) Min((uint64) Max(8, vec->cap * 2), MaxAllocSize / sizeof(BlockNumber));

				vec->v = vec->v != NULL ? repalloc(vec->v, (Size) ncap * sizeof(BlockNumber))
					: palloc((Size) ncap * sizeof(BlockNumber));
				vec->cap = ncap;
			}
			vec->v[vec->n++] = blk;
			blk = next_blk;
		}
		if (vec->n > 0)
			sift_fsm_release_blocks_quiet(rel, vec->v, vec->n);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		sift_fsm_note_orphans(&rel->rd_locator);
	}
	SIFT_PG_END_TRY_QUIET();
	if (vec->v != NULL)
		pfree(vec->v);
	pfree(vec);
	RESUME_INTERRUPTS();
}

void
sift_pend_del_release_trimmed(Relation rel, uint64 part_id, const uint8 *key_lo, BlockNumber settled, const BlockNumber *pages, int n, bool quiet)
{
	SiftExtent * volatile ext = NULL;

	if (settled == InvalidBlockNumber || n <= 0)
		return;
	if (quiet)
		HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		ext = palloc((Size) n * sizeof(SiftExtent));
		for (int i = 0; i < n; i++)
			ext[i] = (SiftExtent) {pages[i], 1};
		sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = part_id,.key_lo = key_lo,.release = ext,.nrelease = n});
	}
	SIFT_PG_CATCH_QUIET();
	{
		if (!quiet)
			PG_RE_THROW();
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
	if (ext != NULL)
		pfree(ext);
	if (quiet)
		RESUME_INTERRUPTS();
}

static bool
pairs_all_kept(const SiftPendDelRec *recs, int n)
{
	for (int i = 0; i < n; i++)
		if ((recs[i].tid & SIFT_PD_TID_SUCC) == 0 && !pair_kept(recs, i, n))
			return false;
	return true;
}

int
sift_pend_del_settleable(Relation rel, uint64 part_id, const BlockNumber *pages, int npages, int nsettle, int *nrecs)
{
	int			k = 0;

	*nrecs = 0;
	for (; k < npages; k++)
	{
		Buffer		buf = sift_pd_lock_page(rel, pages[k], (uint32) part_id, BUFFER_LOCK_SHARE);
		const SiftPendDelPageData *pd = PD(BufferGetPage(buf));
		bool		ok = (pd->flags & (SIFT_PEND_DEL_REV | SIFT_PEND_DEL_WAITING)) == SIFT_PEND_DEL_REV && *nrecs + pd->nrecs < nsettle && pairs_all_kept(pd->recs, pd_held(BufferGetPage(buf)));

		*nrecs += ok ? pd->nrecs : 0;
		UnlockReleaseBuffer(buf);
		if (!ok)
			break;
	}
	return k;
}

int
sift_pend_del_append(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPendDelRec *recs, int n, uint16 waiting)
{
	SiftPartitionEntry entry;
	SiftPartTailView tv;
	BlockNumber head;
	int			pages = 0;

	sift_manifest_lock_part(rel, &part_id, &key_lo, &entry);
	PG_TRY();
	{
		sift_part_tail_read(rel, &entry, &tv);
		head = tv.pd_head;
		while (n > 0)
		{
			int			take;

			if (head == InvalidBlockNumber)
			{
				grow_chain(rel, part_id, &entry, &tv, key_lo, &head, &pages, recs, n, waiting);
				take = n;
			}
			else
			{
				Buffer		buf = append_target(rel, (uint32) part_id, head, &pages);

				if (pd_room(BufferGetPage(buf), recs, n, waiting) > 0)
				{
					SiftPendDelRec enc[SIFT_PEND_DEL_CAP];
					SiftXlPdAppend rec = {.part_id = (uint32) part_id,.add_flags = waiting,.prev_blk = InvalidBlockNumber};

					take = pd_put(BufferGetPage(buf), recs, n, &rec, enc);
					if (sift_vm_rmgr_active())
					{
						sift_pd_xlog_append(rel, buf, &rec, enc);
						UnlockReleaseBuffer(buf);
					}
					else
					{
						SiftXlog	x = sift_xlog_start(rel);

						sift_pd_apply(sift_xlog_register(&x, buf, 0), &rec, enc);
						sift_xlog_done(&x);
					}
				}
				else
					take = extend_chain(rel, part_id, &entry, &tv, key_lo, &head, buf, &pages, recs, n, waiting);
			}
			tv.pd_head = head;
			recs += take;
			n -= take;
		}
	}
	PG_FINALLY();
	{
		sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	}
	PG_END_TRY();
	return pages;
}
