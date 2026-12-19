/*
 * test/unit/table/f2/lock/touched.c - an allocation of the table of the rows a transaction holds that fails (out of memory) leaves the table as it was: every row it holds is
 * found, the next row grows it, and a rollback lets them all go (S118-04). A row that a subtransaction and its parent both hold is two entries, and forgetting the one of an xid
 * leaves the other (R2-B4-09), whether the rows are scanned or, past TOUCHED_INDEXED_AT of them, found by hash. A staged row is held by the subtransaction that wrote it,
 * an outer one of the one running.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"
#include "test/common/oom.h"

#include "table/f2/lock/touched.c"

#undef MemoryContextAlloc
#undef MemoryContextAllocZero
#undef repalloc

static SubTransactionId cur_sub = TopSubTransactionId;
static TransactionId cur_xid = 100;
static uint32 next_row;

MemoryContext
sift_rowlock_txn_cx(void)
{
	return CurrentMemoryContext;
}

bool
sift_cache_room(Size need)
{
	return true;
}

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return cur_sub;
}

TransactionId
GetCurrentTransactionId(void)
{
	return cur_xid;
}

static SiftRowLockKey
row_key(uint32 row)
{
	return (SiftRowLockKey) {.locator = {.spcOid = 1663,.dbOid = 5,.relNumber = 16384},.tid = (uint64) row << 16 | 1};
}

static void
add_next(void *arg pg_attribute_unused())
{
	SiftRowLockKey k = row_key(next_row);

	SIFT_CHECK(sift_touched_add(&k, 0));
	next_row++;
}

/* The rows up to n, the last one with its allocation number fail_at failing: it is not held, and the next try holds it */
static void
add_failing(uint32 n, int fail_at, const char *what)
{
	int			before;

	while (next_row + 1 < n)
		SIFT_CHECK(pgshim_try(add_next, NULL));
	oom_after = fail_at;
	SIFT_CHECKF(!pgshim_try(add_next, NULL) && pgshim_sqlstate == ERRCODE_OUT_OF_MEMORY, "%s: the allocation fails", what);
	oom_after = -1;
	SIFT_CHECKF(sift_touched_count() == next_row, "%s: %u rows held after the failure, %u before", what, sift_touched_count(), next_row);
	for (uint32 r = 0; r < next_row; r++)
	{
		SiftRowLockKey k = row_key(r);

		SIFT_CHECKF(touched_at(&k, sift_touched_at(r).xid) >= 0, "%s: row %u is found after the failure", what, r);
	}
	before = oom_allocs;
	SIFT_CHECK(pgshim_try(add_next, NULL));
	SIFT_CHECKF(oom_allocs > before, "%s: the row after the failure grows the table again", what);
}

static void
release_sub(SubTransactionId sub)
{
	for (int32 i = sift_touched_sub_first(sub); i >= 0; i = sift_touched_sub_first(sub))
		(void) sift_touched_remove((uint32) i);
	sift_touched_sub_close(sub);
}

/*
 * The parent holds a row and another (after filler rows), a subtransaction of it the first row too: each forget takes the entry of its own xid, though the subtransaction's is the latest
 * of the row
 */
static void
forget_by_xid(uint32 filler)
{
	const SiftRowLockKey r = row_key(900001),
				s = row_key(900002);

	for (uint32 i = 0; i < filler; i++)
	{
		SiftRowLockKey f = row_key(800000 + i);

		SIFT_CHECK(sift_touched_add(&f, 0));
	}
	SIFT_CHECK(sift_touched_add(&r, 0));
	SIFT_CHECK(sift_touched_add(&s, 0));
	cur_sub++;
	cur_xid = 101;
	SIFT_CHECK(sift_touched_add(&r, 0));
	SIFT_CHECKF((ixcap > 0) == (filler + 3 >= TOUCHED_INDEXED_AT), "%u rows held, the hash index has %u slots", filler + 3, ixcap);
	sift_touched_forget(&r, 100);
	SIFT_CHECKF(touched_at(&r, 100) < 0 && touched_at(&r, 101) >= 0, "%u filler rows: forgetting the row of the parent kept the parent's entry or dropped the subtransaction's",
				filler);
	SIFT_CHECKF(touched_at(&s, 100) >= 0 && sift_touched_count() == filler + 2, "%u filler rows: forgetting a row moved another one out of the table: %u left", filler,
				sift_touched_count());
	sift_touched_forget(&r, 101);
	sift_touched_forget(&s, 100);
	SIFT_CHECKF(sift_touched_count() == filler, "%u filler rows: the forgets left %u rows", filler, sift_touched_count() - filler);
	release_sub(cur_sub--);
	release_sub(TopSubTransactionId);
	cur_xid = 100;
	sift_touched_reset();
}

/* A staged row of the parent, flushed while a subtransaction runs, is held by the parent: the rollback of the subtransaction keeps it, the parent's settles it (R1-B4) */
static void
staged_by_outer(void)
{
	const SiftRowLockKey r = row_key(900011),
				s = row_key(900012),
				t = row_key(900013),
				u = row_key(900014);

	cur_sub = 3;
	cur_xid = 103;
	SIFT_CHECK(sift_touched_add(&r, 1));
	SIFT_CHECK(sift_touched_add_by(&s, SIFT_ESC_PART_ALL, 100, TopSubTransactionId));
	SIFT_CHECK(sift_touched_add_by(&t, SIFT_ESC_PART_ALL, 102, 2));
	SIFT_CHECK(sift_touched_add_by(&u, SIFT_ESC_PART_ALL, 100, TopSubTransactionId));
	SIFT_CHECKF(sift_touched_staged_count() == 3 && touched_at(&s, 100) >= 0 && touched_at(&t, 102) >= 0, "the staged rows of outer subtransactions are held by their writers");
	release_sub(3);
	SIFT_CHECKF(sift_touched_count() == 3 && touched_at(&r, 103) < 0, "the rollback of the subtransaction let go %u rows of its parents", 3 - sift_touched_count());
	release_sub(2);
	SIFT_CHECKF(sift_touched_count() == 2 && touched_at(&t, 102) < 0, "the rollback of subtransaction 2 kept its row or took the top one's");
	release_sub(TopSubTransactionId);
	SIFT_CHECKF(sift_touched_count() == 0 && sift_touched_staged_count() == 0, "the end of the transaction left %u rows", sift_touched_count());
	cur_sub = TopSubTransactionId;
	cur_xid = 100;
	sift_touched_reset();
}

int
main(void)
{
	forget_by_xid(0);
	forget_by_xid(TOUCHED_INDEXED_AT + 8);
	staged_by_outer();
	add_failing(TOUCHED_INDEXED_AT, 0, "the first index");
	add_failing(96 + 1, 0, "a larger index");
	add_failing(TOUCHED_CHUNK + 1, 0, "a chunk of rows");
	add_failing(8 * TOUCHED_CHUNK + 1, 0, "the table of the chunks");
	for (int s = 0; s < 7; s++)
	{
		cur_sub++;
		SIFT_CHECK(pgshim_try(add_next, NULL));
	}
	cur_sub++;
	add_failing(next_row + 1, 0, "the subtransactions");
	while (cur_sub > TopSubTransactionId)
		release_sub(cur_sub--);
	release_sub(TopSubTransactionId);
	SIFT_CHECKF(sift_touched_count() == 0, "the rollbacks let every row go: %u left", sift_touched_count());
	sift_touched_reset();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_worker_paced(void) { pgshim_unreached("sift_worker_paced"); }
