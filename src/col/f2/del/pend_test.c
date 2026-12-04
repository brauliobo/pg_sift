/*
 * col/f2/del/pend_test.c - test-only SQL function sift._test_f2_pend_loop: the damage of a chain of pending deletes whose last page links back to its head (core/f2/walk.h).
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "col/f2/del/pend.h"
#include "col/f2/test_int.h"
#include "core/cachebudget.h"

PG_FUNCTION_INFO_V1(sift_test_f2_pend_loop);

#define PEND_PAGE(p)	((SiftPendDelPageData *) SiftPageGetData(p))

/* (index, part_id, partition lower key): the last page of the pending deletes of the partition links to the first, its checksum made again; the pages of the chain */
Datum
sift_test_f2_pend_loop(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	SiftPartitionEntry entry;
	int			n,
				pages = 1;
	BlockNumber last;
	SiftXlog	x;
	Page		pg;

	(void) f2t_find_parts(rel, fcinfo, 1, 2, &n, &entry);
	if (entry.pend_del_blk == InvalidBlockNumber)
		elog(ERROR, "partition " INT64_FORMAT " has no pending deletes", PG_GETARG_INT64(1));
	for (last = entry.pend_del_blk;; pages++)
	{
		Buffer		buf = sift_blk_read(rel, last, BUFFER_LOCK_SHARE);
		BlockNumber next = PEND_PAGE(BufferGetPage(buf))->next_blk;

		UnlockReleaseBuffer(buf);
		if (next == InvalidBlockNumber)
			break;
		last = next;
	}
	x = sift_xlog_start(rel);
	pg = sift_xlog_register(&x, sift_blk_read(rel, last, BUFFER_LOCK_EXCLUSIVE), 0);
	PEND_PAGE(pg)->next_blk = entry.pend_del_blk;
	sift_page_seal(pg);
	sift_xlog_done(&x);
	sift_cache_discard_all();
	index_close(rel, NoLock);
	PG_RETURN_INT32(pages);
}

#endif							/* SIFT_TESTING */
