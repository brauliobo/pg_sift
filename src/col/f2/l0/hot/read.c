/*
 * col/f2/l0/hot/read.c - what a hot directory holds (col/f2/l0/hot/int.h).
 */
#include "col/f2/l0/hot/int.h"

bool
sift_l0_slab_is_dir(Relation rel, uint64 part_id, BlockNumber blk)
{
	Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
	bool		dir = sift_l0_page_is_dir((const char *) BufferGetPage(buf));

	UnlockReleaseBuffer(buf);
	return dir;
}

static void
scan_dir_read(SiftHrefIo *h, BlockNumber anchor, const SiftL0ScanVisitor *v)
{
	uint32		holdoff = InterruptHoldoffCount;

	PG_TRY();
	{
		sift_l0_scan(&h->io, anchor, v, true);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&h->x, holdoff, h->rd);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

void
sift_l0_dir_pages(Relation rel, uint64 part_id, BlockNumber anchor, void (*visit) (void *ctx, BlockNumber blk, const char *pg), void *ctx)
{
	SiftHrefIo	h;
	SiftL0ScanVisitor v = {.page = visit,.ctx = ctx};

	sift_href_io_init(&h, rel, (uint32) part_id);
	scan_dir_read(&h, anchor, &v);
}

void
sift_l0_slab_units(Relation rel, uint64 part_id, BlockNumber anchor, void (*visit) (void *ctx, BlockNumber head), void *ctx)
{
	SiftHrefIo	h;
	SiftL0ScanVisitor v = {.slab = visit,.ctx = ctx};

	sift_href_io_init(&h, rel, (uint32) part_id);
	scan_dir_read(&h, anchor, &v);
}

static void
count_rows(void *ctx, BlockNumber blk, const char *pg)
{
	if (SiftPageGetOpaque((Page) pg)->type == SIFT_PT_L0_SLAB && !sift_l0_page_is_dir(pg))
		*(uint64 *) ctx += SIFT_L0_SL(pg)->page_rows;
}

uint64
sift_l0_dir_rows(Relation rel, uint64 part_id, BlockNumber anchor)
{
	uint64		rows = 0;

	sift_l0_dir_pages(rel, part_id, anchor, count_rows, &rows);
	return rows;
}

static void
add_stamp(void *ctx, BlockNumber blk, const char *pg)
{
	SiftChainStamp *st = ctx;
	const SiftL0SlabPageData *sl = SIFT_L0_SL(pg);

	st->lsn += PageGetLSN((Page) pg);
	st->pages++;
	if (SiftPageGetOpaque((Page) pg)->type != SIFT_PT_L0_SLAB || sift_l0_page_is_dir(pg))
		return;
	st->count += sl->page_rows;
	if (!FullTransactionIdIsValid(st->max_xid) || FullTransactionIdFollows(sl->max_xid, st->max_xid))
		st->max_xid = sl->max_xid;
}

SiftChainStamp
sift_l0_dir_stamp(Relation rel, uint64 part_id, BlockNumber anchor)
{
	SiftChainStamp st = {0};

	sift_l0_dir_pages(rel, part_id, anchor, add_stamp, &st);
	return st;
}

#ifdef SIFT_TESTING
/* The entry of the partition held by this backend, which then exits as a FATAL error does: what a backend terminated in the middle of a flush of the directory leaves */
void
sift_l0_hot_test_hold_fatal(Relation rel, uint64 part_id)
{
	SiftL0Table *t = hot_table_try();

	if (t == NULL || hot_claim_held(t, rel, part_id) == NULL)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift: no entry of the hot partitions for partition %llu", (unsigned long long) part_id),
						errhint("Load pg_sift in shared_preload_libraries and call it while the table of hot partitions has a free entry.")));
	ereport(FATAL, (errcode(ERRCODE_ADMIN_SHUTDOWN), errmsg("sift: the backend exits holding the entry of partition %llu (test)", (unsigned long long) part_id)));
}

/* The directory that the one at anchor drains; NO_BLOCK when it drains none */
BlockNumber
sift_l0_hot_test_draining(Relation rel, uint64 part_id, BlockNumber anchor)
{
	SiftHrefIo	h;
	sift_href_io_init(&h, rel, (uint32) part_id);
	return sift_l0_dir_read(&h.io, anchor).draining_slab_blk;
}
bool
sift_l0_hot_test_promote(Relation rel, const SiftPartitionEntry *part, bool href)
{
	SiftPartitionEntry e;
	SiftL0Route route = SIFT_L0_COLD;
	if (!sift_l0_lock_range(rel, part->part_id, part->key_lo, part->key_hi, &e))
		return false;
	for (int i = 0; i < SIFT_COMB_HOT_STREAK && route != SIFT_L0_HOT; i++)
		route = sift_l0_settle(rel, e.part_id, e.key_lo, &e, href, true);
	sift_part_lock_release(rel, e.part_id, SIFT_PART_CHANGE, ExclusiveLock);
	return route == SIFT_L0_HOT;
}
uint32
sift_l0_hot_test_holders(Relation rel, uint64 part_id)
{
	SiftL0Table *t = hot_table_try();
	SiftL0ShardShm *shm = hot_find_held(t, rel, part_id);
	uint32		n;
	if (shm == NULL)
		return 0;
	n = pg_atomic_read_u32(&shm->active) - 1;
	hot_unhold(shm);
	return n;
}
#endif
