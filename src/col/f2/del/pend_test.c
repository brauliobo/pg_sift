/*
 * col/f2/del/pend_test.c - test-only SQL functions of damage that keeps the checksum of its page: sift._test_f2_pend_loop, a chain of pending deletes whose last page links back to its
 * head (core/f2/walk.h), and sift._test_f2_poke_sealed, any value written into a page of a table or an index.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "col/f2/del/pend.h"
#include "col/f2/test_int.h"
#include "core/cachebudget.h"

PG_FUNCTION_INFO_V1(sift_test_f2_pend_loop);
PG_FUNCTION_INFO_V1(sift_test_f2_poke_sealed);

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

	BlockNumber pd_head;

	(void) f2t_find_parts(rel, fcinfo, 1, 2, &n, &entry);
	pd_head = sift_part_pd_head(rel, &entry);
	if (pd_head == InvalidBlockNumber)
		elog(ERROR, "partition " INT64_FORMAT " has no pending deletes", PG_GETARG_INT64(1));
	for (last = pd_head;; pages++)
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
	PEND_PAGE(pg)->next_blk = pd_head;
	sift_page_seal(pg);
	sift_xlog_done(&x);
	sift_cache_discard_all();
	index_close(rel, NoLock);
	PG_RETURN_INT32(pages);
}

/* (relation, block, offset, value, width): width bytes at offset set to the little-endian value and the checksum of the page made again, without WAL */
Datum
sift_test_f2_poke_sealed(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock);
	int32		off = PG_GETARG_INT32(2);
	int64		value = PG_GETARG_INT64(3);
	int32		width = PG_GETARG_INT32(4);
	Buffer		buf;

	if (off < 0 || width < 1 || width > 8 || off + width > BLCKSZ)
		elog(ERROR, "invalid poke");
	buf = ReadBuffer(rel, (BlockNumber) PG_GETARG_INT64(1));
	LockBuffer(buf, BUFFER_LOCK_EXCLUSIVE);
	memcpy(BufferGetPage(buf) + off, &value, width);
	sift_page_seal(BufferGetPage(buf));
	MarkBufferDirty(buf);
	UnlockReleaseBuffer(buf);
	relation_close(rel, NoLock);
	sift_cache_discard_all();
	PG_RETURN_VOID();
}

#endif							/* SIFT_TESTING */
