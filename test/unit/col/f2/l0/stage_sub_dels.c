/*
 * test/unit/col/f2/l0/stage_sub_dels.c - the deletes of a transaction stage (col/f2/l0/stage.c) at the end of a subtransaction: a column delta replayed partition by partition
 * (table/f2/col_delta/flush.c table_fallback) stages a delete of an earlier subtransaction after one of a later one, and the rollback of the later one drops exactly its deletes,
 * wherever they are, and leaves the index of the deletes naming the ones that are left. A flush of the deletes that fails while the transaction runs (col/f2/l0/stage_flush.c: the
 * partition it routes the first run to is locked) leaves them in the order and under the index they were staged with, so the rollback that follows drops the same ones.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/l0/stage.c"
#include "col/f2/l0/stage_del.c"
#include "col/f2/l0/stage_flush.c"

MemoryContext TopTransactionContext = NULL;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreate(CurrentMemoryContext, "sift stage flush", ALLOCSET_DEFAULT_SIZES);
}

bool
sift_l0_lock_range(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, SiftPartitionEntry *e)
{
	ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE), errmsg("the partition is locked")));
}

static bool
staged(const SiftTxnStage *st, uint64 tid)
{
	for (uint32 p = del_slot(st, tid); st->del_htab[p] != 0; p = (p + 1) & (st->del_htab_cap - 1))
		if (st->dels[st->del_htab[p] - 1].tid == tid)
			return true;
	return false;
}

/* subs[i] deletes address i + 1, with a key that sorts it before every earlier one */
static void
stage_deletes(SiftTxnStage *st, const SubTransactionId *subs, int n)
{
	uint8		key[SIFT_BOUND_BYTES] = {0};

	for (int i = 0; i < n; i++)
	{
		key[0] = (uint8) (UINT8_MAX - i);
		sift_stage_delete(st, key, (uint64) (i + 1) << 16, (SiftStageBy) {.xid = 100,.cid = 0,.sub = subs[i]});
	}
}

/* subs[i] stages the delete of address i + 1; the rollback of sub leaves the deletes of the others */
static void
check_rollback(const char *what, const SubTransactionId *subs, int n, SubTransactionId sub, SubTransactionId parent)
{
	SiftTxnStage st = {.cx = CurrentMemoryContext};
	int			left = 0;

	stage_deletes(&st, subs, n);
	end_sub(&st, false, sub, parent);
	for (int i = 0; i < n; i++)
	{
		bool		kept = staged(&st, (uint64) (i + 1) << 16);

		left += subs[i] != sub;
		SIFT_CHECKF(kept == (subs[i] != sub), "%s: the delete of subtransaction %u %s", what, subs[i], kept ? "is still staged" : "is gone");
	}
	SIFT_CHECKF(st.ndels == left, "%s: %d deletes staged, %d left", what, st.ndels, left);
}

/* subs[i] stages the delete of address i + 1; the commit of sub gives its deletes to parent, and none goes */
static void
check_commit(const char *what, const SubTransactionId *subs, int n, SubTransactionId sub, SubTransactionId parent)
{
	SiftTxnStage st = {.cx = CurrentMemoryContext};

	stage_deletes(&st, subs, n);
	end_sub(&st, true, sub, parent);
	for (int i = 0; i < n; i++)
	{
		SIFT_CHECKF(staged(&st, (uint64) (i + 1) << 16), "%s: the delete of address %d is gone", what, i + 1);
		SIFT_CHECKF(st.dels[i].subxid == (subs[i] == sub ? parent : subs[i]), "%s: the delete of address %d is of subtransaction %u", what, i + 1, st.dels[i].subxid);
	}
}

static void
flush_deletes(void *arg)
{
	sift_stage_flush_deletes(NULL, arg, false);
}

/* subs[i] stages the delete of address i + 1, the flush fails, and the rollback of sub leaves the deletes of the others */
static void
check_failed_flush(const char *what, const SubTransactionId *subs, int n, SubTransactionId sub, SubTransactionId parent)
{
	SiftPartitionEntry entry = {.part_id = 2};
	SiftTxnStage st = {.cx = CurrentMemoryContext,.routing = {.entries = &entry,.n = 1}};

	stage_deletes(&st, subs, n);
	SIFT_CHECKF(!pgshim_try(flush_deletes, &st), "%s: the flush of the deletes did not fail", what);
	for (int i = 0; i < n; i++)
	{
		SIFT_CHECKF(st.dels[i].subxid == subs[i], "%s: the delete in place %d is of subtransaction %u, it was staged by %u", what, i, st.dels[i].subxid, subs[i]);
		SIFT_CHECKF(staged(&st, (uint64) (i + 1) << 16), "%s: the delete of address %d is not found after the flush failed", what, i + 1);
	}
	end_sub(&st, false, sub, parent);
	for (int i = 0; i < n; i++)
		SIFT_CHECKF(staged(&st, (uint64) (i + 1) << 16) == (subs[i] != sub), "%s: after the rollback, the delete of subtransaction %u is %s", what, subs[i],
					subs[i] != sub ? "gone" : "still staged");
}

int
main(void)
{
	static const SubTransactionId ordered[] = {1, 1, 2, 2, 3};
	static const SubTransactionId replayed[] = {3, 2, 3, 1, 2, 3};

	check_rollback("deletes in the order of their subtransactions", ordered, lengthof(ordered), 3, 2);
	check_rollback("a later subtransaction's delete staged before an earlier one's", replayed, lengthof(replayed), 3, 2);
	check_rollback("the middle subtransaction of a replay", replayed, lengthof(replayed), 2, 1);
	check_commit("a replay committed into its parent", replayed, lengthof(replayed), 3, 2);
	check_failed_flush("a savepoint whose deletes failed to flush", ordered, lengthof(ordered), 3, 2);
	return sift_check_summary();
}
