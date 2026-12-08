/*
 * col/f2/del/pend.c - the pending deletes of a partition (col/f2/del/pend.h).
 */
#include "core/host.h"

#include "miscadmin.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"

#include "col/granule/granule.h"
#include "col/f2/del/pend.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/vm_xlog.h"
#include "core/f2/walk.h"
#include "core/page_io.h"
#include "core/sift.h"
#include "core/wal_conflict.h"

#define PD(p)	((SiftPendDelPageData *) SiftPageGetData(p))
#define PD_MAX_RECS	(PG_UINT16_MAX - 1)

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

static bool
is_pair(const SiftPendDelRec *recs, int n)
{
	return n > 1 && (recs[0].tid & SIFT_PD_TID_UPDATED) != 0 && (recs[1].tid & SIFT_PD_TID_SUCC) != 0;
}

/* The pairs from recs on, at most max, whose old and new addresses follow those of the first by one each, of its deleter and command */
static int
run_pairs(const SiftPendDelRec *recs, int n, int max)
{
	int			k = 1;

	while (k < max && is_pair(recs + 2 * k, n - 2 * k) && recs[2 * k].xmax == recs[0].xmax && recs[2 * k].cmax == recs[0].cmax &&
		   recs[2 * k].tid == recs[0].tid + k && recs[2 * k + 1].tid == recs[1].tid + k)
		k++;
	return k;
}

/* The records of recs that fit room held records and the most a page stands for past have, whole pairs, runs made of the pairs that follow by one: how many (out, when not NULL, gets */
static int
pd_encode(const SiftPendDelRec *recs, int n, int room, int have, SiftPendDelRec *out, int *held)
{
	int			done = 0;

	*held = 0;
	while (done < n && *held < room)
	{
		bool		pair = is_pair(recs + done, n - done);
		int			pairs = pair ? run_pairs(recs + done, n - done, (PD_MAX_RECS - have - done) / 2) : 0;
		int			width = pair ? 2 : 1;

		if (*held + width > room || have + done + Max(2 * pairs, 1) > PD_MAX_RECS)
			break;
		if (out != NULL)
		{
			memcpy(out + *held, recs + done, width * sizeof(SiftPendDelRec));
			if (pairs > 1)
			{
				out[*held].tid |= SIFT_PD_TID_RUN;
				out[*held + 1].xmax = (TransactionId) pairs;
			}
		}
		*held += width;
		done += Max(2 * pairs, 1);
	}
	return done;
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

static void
pd_widen(Page page, const SiftPendDelRec *recs, int n)
{
	for (int i = 0; i < n; i++)
	{
		FullTransactionId f = sift_xid_to_fxid(recs[i].xmax);

		if ((recs[i].tid & SIFT_PD_TID_SUCC) != 0)
			continue;
		if ((recs[i].tid & SIFT_PD_TID_UPDATED) == 0)
			PD(page)->flags |= SIFT_PEND_DEL_PLAIN;
		if (!FullTransactionIdIsValid(PD(page)->min_xid) || FullTransactionIdPrecedes(f, PD(page)->min_xid))
			PD(page)->min_xid = f;
		if (!FullTransactionIdIsValid(PD(page)->max_xid) || FullTransactionIdFollows(f, PD(page)->max_xid))
			PD(page)->max_xid = f;
	}
}

/* As many of the records as the page has room for, after those it holds: how many */
static int
pd_put(Page page, const SiftPendDelRec *recs, int n)
{
	int			have = pd_held(page),
				held;
	int			take = pd_encode(recs, n, (int) SIFT_PEND_DEL_CAP - have, PD(page)->nrecs, PD(page)->recs + have, &held);

	PD(page)->nrecs += take;
	pd_widen(page, recs, take);
	pd_seal(page, have + held);
	return take;
}

/* How many of the records the page has room for */
static int
pd_room(Page page, const SiftPendDelRec *recs, int n)
{
	int			held;

	return (PD(page)->flags & SIFT_PEND_DEL_SETTLED) != 0 ? 0 : pd_encode(recs, n, (int) SIFT_PEND_DEL_CAP - pd_held(page), PD(page)->nrecs, NULL, &held);
}

static void
pd_init(Page page, uint64 gen, uint32 part_id, BlockNumber next)
{
	sift_page_init_part(page, SIFT_PT_PEND_DEL, gen, part_id);
	PD(page)->magic = SIFT_PEND_DEL_MAGIC;
	PD(page)->next_blk = next;
	PD(page)->min_xid = PD(page)->max_xid = InvalidFullTransactionId;
	SiftPageSetUsed(page, offsetof(SiftPendDelPageData, recs));
}

/* The page of a chain, checked: share-locked to read it, exclusively to change it */
static Buffer
lock_pd(Relation rel, BlockNumber blk, uint32 part_id, int lockmode)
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
read_chain(Relation rel, uint64 part_id, BlockNumber head, BlockNumber *settled, int *n, BlockNumber **pages, int *npages)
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
	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf;
		Page		page;

		buf = lock_pd(rel, blk, (uint32) part_id, BUFFER_LOCK_SHARE);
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
		blk = PD(page)->next_blk;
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
	return read_chain(rel, part_id, head, NULL, n, pages, npages);
}

SiftPendDelRec *
sift_pend_del_read_live(Relation rel, uint64 part_id, BlockNumber head, int *n)
{
	BlockNumber settled = InvalidBlockNumber;

	return read_chain(rel, part_id, head, &settled, n, NULL, NULL);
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
		Buffer		buf = lock_pd(rel, blk, part_id, BUFFER_LOCK_SHARE);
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
	Page		pg = sift_xlog_register(&x, lock_pd(rel, blocks[keep - 1], part_id, BUFFER_LOCK_EXCLUSIVE), 0);

	PD(pg)->prev_blk = InvalidBlockNumber;
	pd_seal(pg, pd_held(pg));
	sift_xlog_done(&x);
	return head;
}

SiftPendDelRec *
sift_pend_del_read_unsettled(Relation rel, uint64 part_id, BlockNumber head, BlockNumber *settled,
							int *n, BlockNumber **pages, int *npages, BlockNumber **released, int *nreleased)
{
	SiftPendDelRec *recs = read_chain(rel, part_id, head, settled, n, pages, npages);

	if (*settled != InvalidBlockNumber)
		*settled = trim_settled(rel, (uint32) part_id, *settled, released, nreleased);
	return recs;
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

		buf = lock_pd(rel, blk, (uint32) part_id, BUFFER_LOCK_SHARE);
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
sift_meta_new(Relation rel)
{
	BlockNumber blk = sift_fsm_alloc_meta_page(rel);

	return (SiftMetaNew) {blk, sift_manifest_new_gen(rel, 1)};
}

void
sift_meta_new_release(Relation rel, SiftMetaNew page)
{
	SiftExtent	ext = {page.blk, 1};

	sift_fsm_release(rel, &ext, 1, InvalidFullTransactionId);
}

/* A page that is the newest of a chain of chain_pages (SIFT_PEND_DEL_REV, and flags), linked to the one it follows (prev), holding as many of recs as fit: how many */
static int
pd_new_page(Page pg, SiftMetaNew page, uint32 part_id, BlockNumber prev, int chain_pages, uint16 flags, const SiftPendDelRec *recs, int n)
{
	pd_init(pg, page.gen, part_id, prev);
	PD(pg)->flags = SIFT_PEND_DEL_REV | flags | sift_pd_set_chain_pages(0, chain_pages);
	return pd_put(pg, recs, n);
}

BlockNumber
sift_pend_del_first(SiftXlog *x, Relation rel, SiftMetaNew page, uint64 part_id, const SiftPendDelRec *recs, int n)
{
	int			took = pd_new_page(sift_xlog_register(x, sift_blk_new(rel, page.blk), GENERIC_XLOG_FULL_IMAGE), page, (uint32) part_id, InvalidBlockNumber, 1, 0, recs, n);

	SIFT_INVARIANT(took == n, "the first page of pending deletes holds all of its records");
	return page.blk;
}

static void
pd_range_meta(const SiftPendDelRec *recs, int n, uint16 *add_flags, FullTransactionId *min_xid, FullTransactionId *max_xid)
{
	*min_xid = *max_xid = InvalidFullTransactionId;
	for (int i = 0; i < n; i++)
	{
		FullTransactionId f = sift_xid_to_fxid(recs[i].xmax);

		if ((recs[i].tid & SIFT_PD_TID_SUCC) != 0)
			continue;
		if ((recs[i].tid & SIFT_PD_TID_UPDATED) == 0)
			*add_flags |= SIFT_PEND_DEL_PLAIN;
		if (!FullTransactionIdIsValid(*min_xid) || FullTransactionIdPrecedes(f, *min_xid))
			*min_xid = f;
		if (!FullTransactionIdIsValid(*max_xid) || FullTransactionIdFollows(f, *max_xid))
			*max_xid = f;
	}
}

/* Write new reverse-chain pages in batches of up to MAX_GENERIC_XLOG_PAGES per compact custom-RMGR WAL record. */
static void
write_new_pages_rmgr(Relation rel, uint32 part_id, BlockNumber *head, int *pages, bool inc_pages, uint16 flags, const SiftPendDelRec *recs, int n, SiftUncommittedGuard *guard, Buffer *locked, int *nlocked)
{
	SiftPendDelRec *enc_pool = palloc((Size) MAX_GENERIC_XLOG_PAGES * SIFT_PEND_DEL_CAP * sizeof(SiftPendDelRec));

	for (int done = 0; done < n;)
	{
		SiftPdBatchPage batch[MAX_GENERIC_XLOG_PAGES];
		SiftMetaNew meta[MAX_GENERIC_XLOG_PAGES];
		int			nb = 0;

		while (nb < MAX_GENERIC_XLOG_PAGES && done < n)
		{
			SiftPendDelRec *enc = enc_pool + (Size) nb * SIFT_PEND_DEL_CAP;
			int			held = 0;
			int			took = pd_encode(recs + done, n - done, (int) SIFT_PEND_DEL_CAP, 0, enc, &held);
			int			cpages = inc_pages ? ++*pages : 1;
			uint16		add_flags = SIFT_PEND_DEL_REV | flags | sift_pd_set_chain_pages(0, cpages);
			FullTransactionId min_xid,
						max_xid;

			pd_range_meta(recs + done, took, &add_flags, &min_xid, &max_xid);
			batch[nb] = (SiftPdBatchPage) {
				.part_id = part_id,
				.take = (uint16) took,
				.held = (uint16) held,
				.add_flags = add_flags,
				.min_xid = min_xid,
				.max_xid = max_xid,
				.enc = enc,
			};
			done += took;
			nb++;
		}
		/* Allocate all metadata blocks before locking any new page buffer (preserves Block 0 / FSM lock order). */
		for (int i = 0; i < nb; i++)
		{
			meta[i].blk = sift_uncommitted_guard_alloc_meta(guard, rel);
			meta[i].gen = sift_manifest_new_gen(rel, 1);
			batch[i].gen = meta[i].gen;
			batch[i].prev_blk = *head;
			*head = meta[i].blk;
		}
		for (int i = 0; i < nb; i++)
		{
			batch[i].buf = sift_blk_new(rel, meta[i].blk);
			locked[(*nlocked)++] = batch[i].buf;
		}
		sift_pd_xlog_append_batch(rel, batch, nb);
		while (*nlocked > 0)
			UnlockReleaseBuffer(locked[--*nlocked]);
	}
	pfree(enc_pool);
}

/* The page that continues a forward chain, as the chains of earlier versions are: the last page links to it, it carries no length; how many of recs it holds */
static int
write_forward_page(Relation rel, uint32 part_id, BlockNumber *blk, const SiftPendDelRec *recs, int n)
{
	SiftMetaNew page = sift_meta_new(rel);
	SiftXlog	x = sift_xlog_start(rel);
	Page		pg = sift_xlog_register(&x, sift_blk_new(rel, page.blk), GENERIC_XLOG_FULL_IMAGE);
	int			took;

	pd_init(pg, page.gen, part_id, InvalidBlockNumber);
	took = pd_put(pg, recs, n);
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
		buf = lock_pd(rel, blk, part_id, BUFFER_LOCK_SHARE);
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
	Buffer		buf = lock_pd(rel, head, part_id, BUFFER_LOCK_EXCLUSIVE);

	if (PD(BufferGetPage(buf))->flags & SIFT_PEND_DEL_REV)
	{
		*pages = sift_pd_chain_pages(PD(BufferGetPage(buf))->flags);
		return buf;
	}
	UnlockReleaseBuffer(buf);
	return lock_pd(rel, tail_of(rel, part_id, head, pages), part_id, BUFFER_LOCK_EXCLUSIVE);
}

static bool chain_foldable(Relation rel, uint32 part_id, BlockNumber head);

/* A chain that a fold is due for takes no record in place: the statement that appends them goes to the fold */
static Buffer
place_target(Relation rel, uint32 part_id, BlockNumber head, int *pages)
{
	Buffer		buf = append_target(rel, part_id, head, pages);

	if (*pages < SIFT_PEND_DEL_FOLD_PAGES)
		return buf;
	UnlockReleaseBuffer(buf);
	if (*pages >= 4 * SIFT_PEND_DEL_FOLD_PAGES || chain_foldable(rel, part_id, head))
		return InvalidBuffer;
	return append_target(rel, part_id, head, pages);
}

bool
sift_pend_del_place(SiftXlog *x, Relation rel, uint64 part_id, BlockNumber head, const SiftPendDelRec *recs, int n)
{
	int			pages;
	Buffer		buf = place_target(rel, (uint32) part_id, head, &pages);
	Page		pg;

	if (buf == InvalidBuffer)
		return false;
	pg = BufferGetPage(buf);
	if (pd_room(pg, recs, n) < n)
	{
		UnlockReleaseBuffer(buf);
		return false;
	}
	(void) pd_put(sift_xlog_register(x, buf, 0), recs, n);
	return true;
}

static BlockNumber
alloc_next_page(SiftNewPageLog *log, uint32 part_id, BlockNumber *head, int chain_pages, uint16 flags, const SiftPendDelRec *recs, int n, SiftUncommittedGuard *guard, int *took)
{
	SiftMetaNew page = sift_meta_new(log->index);
	Page		pg;

	sift_uncommitted_guard_track_blocks(guard, &page.blk, 1);
	pg = sift_newlog_page(log, page.blk);
	*took = pd_new_page(pg, page, part_id, *head, chain_pages, flags, recs, n);
	*head = page.blk;
	return page.blk;
}

static BlockNumber
write_chain_pages(Relation rel, uint64 part_id, const uint8 *key_lo, BlockNumber head, int *pages, bool count_pages, uint16 flags, const SiftPendDelRec *recs, int n, bool commit)
{
	MemoryContext old_cx = CurrentMemoryContext;
	uint32		holdoff = InterruptHoldoffCount;
	SiftNewPageLog *log = palloc(sizeof(*log));
	SiftUncommittedGuard *guard = palloc(sizeof(*guard));
	struct { Buffer v[MAX_GENERIC_XLOG_PAGES]; int n; } *locked = palloc0(sizeof(*locked));
	volatile bool committed = false;
	BlockNumber volatile cur = head;

	*log = SIFT_NEWLOG_BEGIN(rel);
	sift_uncommitted_guard_init(guard, rel);
	PG_TRY();
	{
		BlockNumber b = head;

		if (sift_vm_rmgr_active())
			write_new_pages_rmgr(rel, (uint32) part_id, &b, pages, count_pages, flags, recs, n, guard, locked->v, &locked->n);
		else
			for (int done = 0, took = 0; done < n; done += took)
				(void) alloc_next_page(log, (uint32) part_id, &b, count_pages ? ++*pages : 1, flags, recs + done, n - done, guard, &took);
		sift_newlog_end(log);
		if (commit)
			sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = part_id,.key_lo = key_lo,.set_pend_del = true,.new_pend_del_blk = b,.committed = &committed});
		sift_uncommitted_guard_disarm(guard);
		cur = b;
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		sift_xlog_catch_release(&log->x, holdoff, InvalidBuffer);
		while (locked->n > 0)
			UnlockReleaseBuffer(locked->v[--locked->n]);
		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (committed)
			sift_uncommitted_guard_disarm(guard);
		else
			sift_uncommitted_guard_abort_quiet(guard);
		RESUME_INTERRUPTS();
		pfree(log);
		ReThrowError(edata);
	}
	PG_END_TRY();
	pfree(log);
	pfree(guard);
	pfree(locked);
	return cur;
}

/* The records past the end of a chain made new, as new pages that each name the one before: MAX_GENERIC_XLOG_PAGES of them to a record of the log, and one commit of the manifest for the newest */
static void
grow_chain(Relation rel, uint64 part_id, const uint8 *key_lo, BlockNumber *head, int *pages, const SiftPendDelRec *recs, int n)
{
	*head = write_chain_pages(rel, part_id, key_lo, *head, pages, true, 0, recs, n, true);
}

/* The records after the last page of the chain, which is full, are all placed (a chain made new) or one page of them is (a forward one: the last page links to it); how many */
static int
extend_chain(Relation rel, uint64 part_id, const uint8 *key_lo, BlockNumber *head, Buffer buf, int *pages, const SiftPendDelRec *recs, int n)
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
		grow_chain(rel, part_id, key_lo, head, pages, recs, n);
		return n;
	}
	take = write_forward_page(rel, (uint32) part_id, (BlockNumber *) &blk, recs, n);
	holdoff = InterruptHoldoffCount;
	x = palloc0(sizeof(*x));
	PG_TRY();
	{
		locked_buf = lock_pd(rel, old, (uint32) part_id, BUFFER_LOCK_EXCLUSIVE);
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
		ReThrowError(edata);
	}
	PG_END_TRY();
	pfree(x);
	(*pages)++;
	return take;
}

BlockNumber
sift_pend_del_settle(Relation rel, uint64 part_id, BlockNumber settled, const SiftPendDelRec *recs, int n)
{
	return write_chain_pages(rel, part_id, NULL, settled, NULL, false, SIFT_PEND_DEL_SETTLED, recs, n, false);
}

BlockNumber
sift_pend_del_chain(Relation rel, uint64 part_id, BlockNumber below, const SiftPendDelRec *recs, int n)
{
	int			pages = 0;

	return write_chain_pages(rel, part_id, NULL, below, &pages, true, 0, recs, n, false);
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
			Buffer		buf = lock_pd(rel, blk, (uint32) part_id, BUFFER_LOCK_SHARE);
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

/* A page above the settled ones has a delete a fold takes: the settled pages below, which only a fold drops (sift_pend_del_read_unsettled), are not walked by every statement that appends */
static bool
chain_foldable(Relation rel, uint32 part_id, BlockNumber head)
{
	SiftWalk	w = SIFT_WALK_INIT(rel, "the pending deletes");

	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = lock_pd(rel, blk, part_id, BUFFER_LOCK_SHARE);
		const SiftPendDelPageData *pd = PD(BufferGetPage(buf));
		bool		settled = (pd->flags & SIFT_PEND_DEL_SETTLED) != 0,
					due = !settled && ((pd->flags & SIFT_PEND_DEL_PLAIN) != 0 || GlobalVisCheckRemovableFullXid(NULL, pd->min_xid));

		blk = settled ? InvalidBlockNumber : pd->next_blk;
		UnlockReleaseBuffer(buf);
		if (due)
			return true;
	}
	return false;
}

bool
sift_pend_del_foldable(Relation rel, uint64 part_id, const uint8 *key_lo)
{
	SiftPartitionEntry e;

	return sift_manifest_find_entry(rel, part_id, key_lo, &e) && chain_foldable(rel, (uint32) part_id, e.pend_del_blk);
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
		Buffer		buf = lock_pd(rel, pages[k], (uint32) part_id, BUFFER_LOCK_SHARE);
		const SiftPendDelPageData *pd = PD(BufferGetPage(buf));
		bool		ok = (pd->flags & SIFT_PEND_DEL_REV) != 0 && *nrecs + pd->nrecs < nsettle && pairs_all_kept(pd->recs, pd_held(BufferGetPage(buf)));

		*nrecs += ok ? pd->nrecs : 0;
		UnlockReleaseBuffer(buf);
		if (!ok)
			break;
	}
	return k;
}

int
sift_pend_del_append(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPendDelRec *recs, int n)
{
	SiftPartitionEntry entry;
	BlockNumber head;
	int			pages = 0;

	sift_manifest_lock_part(rel, &part_id, &key_lo, &entry);
	head = entry.pend_del_blk;
	while (n > 0)
	{
		int			take;

		if (head == InvalidBlockNumber)
		{
			grow_chain(rel, part_id, key_lo, &head, &pages, recs, n);
			take = n;
		}
		else
		{
			Buffer		buf = append_target(rel, (uint32) part_id, head, &pages);

			if (pd_room(BufferGetPage(buf), recs, n) > 0)
			{
				if (sift_vm_rmgr_active())
				{
					Page		pg = BufferGetPage(buf);
					int			have = pd_held(pg),
								held = 0;
					SiftPendDelRec enc[SIFT_PEND_DEL_CAP];
					uint16		add_flags = 0;
					FullTransactionId min_xid,
								max_xid;

					take = pd_encode(recs, n, (int) SIFT_PEND_DEL_CAP - have, PD(pg)->nrecs, enc, &held);
					pd_range_meta(recs, take, &add_flags, &min_xid, &max_xid);
					sift_pd_xlog_append(rel, buf, 0, (uint32) part_id, InvalidBlockNumber, (uint16) take, (uint16) held, add_flags, false, min_xid, max_xid, enc);
					UnlockReleaseBuffer(buf);
				}
				else
				{
					SiftXlog	x = sift_xlog_start(rel);

					take = pd_put(sift_xlog_register(&x, buf, 0), recs, n);
					sift_xlog_done(&x);
				}
			}
			else
				take = extend_chain(rel, part_id, key_lo, &head, buf, &pages, recs, n);
		}
		recs += take;
		n -= take;
	}
	UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
	return pages;
}
