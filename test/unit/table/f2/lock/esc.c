/*
 * test/unit/table/f2/lock/esc.c - an allocation of the locks of a transaction or of the undo log of its subtransactions that fails (out of memory) leaves them as they were:
 * every lock is found, the rollback of the subtransaction undoes its records, and the end of the transaction reads every lock (S118-04).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"
#include "test/common/oom.h"

#include "table/f2/lock/esc.c"

#undef MemoryContextAlloc
#undef MemoryContextAllocZero
#undef repalloc

enum { SUB = TopSubTransactionId + 1 };

static RelationData rels[65];

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return CurrentMemoryContext;
}

void
sift_cache_charge(MemoryContext cx)
{
}

int
GetCurrentTransactionNestLevel(void)
{
	return 2;
}

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return SUB;
}

TransactionId
GetCurrentTransactionId(void)
{
	return 100;
}

static TransactionId cur_top_xid = 100;

TransactionId
GetTopTransactionIdIfAny(void)
{
	return cur_top_xid;
}

static SiftRowLockShmLayout mock_shm;
static SiftPartEscEntry mock_entries[SIFT_ESC_STRIPES][4];
static bool mock_reap_frees = false;

void
LWLockInitialize(LWLock *lock, int tranche_id)
{
}

bool
LWLockAcquire(LWLock *lock, LWLockMode mode)
{
	return true;
}

void
LWLockRelease(LWLock *lock)
{
}

uint32
sift_esc_dir_cap(const SiftRowLockShmLayout *s)
{
	return 4;
}

SiftPartEscEntry *
sift_esc_entries(SiftRowLockShmLayout *s, uint32 si)
{
	return mock_entries[si];
}

void
sift_esc_dir_reap(SiftRowLockShmLayout *s, uint32 si)
{
	if (mock_reap_frees && s->esc[si].n > 0)
		s->esc[si].n--;
}

static void
lock_rel(void *arg)
{
	Relation	rel = arg;

	(void) lock_of(rel, SIFT_ESC_PART_ALL);
}

static void
note_rel(void *arg)
{
	note_transition(find_lock(&((Relation) arg)->rd_locator, SIFT_ESC_PART_ALL));
}

static void
abort_sub(void *arg pg_attribute_unused())
{
	sift_esc_subxact_event(SUBXACT_EVENT_ABORT_SUB, SUB, TopSubTransactionId);
}

static void
end_xact(void *arg pg_attribute_unused())
{
	sift_esc_xact_end(XACT_EVENT_ABORT);
}

/* The call on rels[last] with its allocation number fail_at failing, after the ones before it, and then again with none failing */
static void
fail_once(void (*fn) (void *), int last, int fail_at, const char *what)
{
	for (int i = 0; i < last; i++)
		SIFT_CHECK(pgshim_try(fn, &rels[i]));
	oom_after = fail_at;
	SIFT_CHECKF(!pgshim_try(fn, &rels[last]) && pgshim_sqlstate == ERRCODE_OUT_OF_MEMORY, "%s: the allocation fails", what);
	oom_after = -1;
	SIFT_CHECK(pgshim_try(fn, &rels[last]));
}

static void
test_dir_publish_overflow(void)
{
	RelFileLocator loc = {.spcOid = 1663, .dbOid = 5, .relNumber = 9999};
	SiftLocalLock t;
	uint32		si = sift_esc_stripe_of(&loc, SIFT_ESC_PART_ALL);

	memset(&mock_shm, 0, sizeof(mock_shm));
	memset(mock_entries, 0, sizeof(mock_entries));
	LWLockInitialize(&mock_shm.esc[si].lock, 0);
	pg_atomic_init_u64(&mock_shm.dir_overflows, 0);
	shm = &mock_shm;

	/* Fill stripe to exact cap=4 (at_limit): all 4 publish, 0 overflows. */
	for (TransactionId x = 201; x <= 204; x++)
	{
		cur_top_xid = x;
		memset(&t, 0, sizeof(t));
		t.loc = loc;
		t.part_id = SIFT_ESC_PART_ALL;
		t.esc_mode = LockTupleKeyShare;
		t.coarse_counted = true;
		SIFT_CHECK(publish(&t));
		SIFT_CHECK(t.published);
	}
	SIFT_CHECK(mock_shm.esc[si].n == 4);
	SIFT_CHECK(pg_atomic_read_u64(&mock_shm.dir_overflows) == 0);

	/* 5th entry (over_limit) when reap frees nothing: returns false, increments dir_overflows, keeps coarse_counted. */
	cur_top_xid = 205;
	mock_reap_frees = false;
	memset(&t, 0, sizeof(t));
	t.loc = loc;
	t.part_id = SIFT_ESC_PART_ALL;
	t.esc_mode = LockTupleKeyShare;
	t.coarse_counted = true;
	SIFT_CHECK(!publish(&t));
	SIFT_CHECK(!t.published && t.coarse_counted);
	SIFT_CHECK(pg_atomic_read_u64(&mock_shm.dir_overflows) == 1);

	/* Reap TOCTOU recovery: reap frees one slot and re-acquire succeeds without counting overflow. */
	mock_reap_frees = true;
	cur_top_xid = 206;
	memset(&t, 0, sizeof(t));
	t.loc = loc;
	t.part_id = SIFT_ESC_PART_ALL;
	t.esc_mode = LockTupleKeyShare;
	t.coarse_counted = true;
	SIFT_CHECK(publish(&t));
	SIFT_CHECK(t.published);
	SIFT_CHECK(pg_atomic_read_u64(&mock_shm.dir_overflows) == 1);

	cur_top_xid = 100;
	shm = NULL;
}

int
main(void)
{
	for (int i = 0; i < lengthof(rels); i++)
		rels[i].rd_locator = (RelFileLocator) {.spcOid = 1663,.dbOid = 5,.relNumber = 16384 + i};
	fail_once(lock_rel, 64, 1, "the index of the locks");
	for (int i = 0; i < lengthof(rels); i++)
		SIFT_CHECKF(find_lock(&rels[i].rd_locator, SIFT_ESC_PART_ALL) != NULL, "the lock of relation %d is found after the failure", i);
	fail_once(note_rel, 8, 1, "the buckets of the undo log");
	SIFT_CHECKF(nsub == 9, "%d records of the subtransaction", nsub);
	for (int i = 0; i <= 8; i++)
		SIFT_CHECKF(sub_find(SUB, &rels[i].rd_locator, SIFT_ESC_PART_ALL) != NULL, "the record of relation %d is found", i);
	SIFT_CHECKF(pgshim_try(abort_sub, NULL) && nsub == 0, "the rollback of the subtransaction undoes its records: %d left", nsub);
	SIFT_CHECKF(pgshim_try(end_xact, NULL) && nlocks == 0, "the end of the transaction lets every lock go");
	test_dir_publish_overflow();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_esc_coarse_leave(SiftRowLockShmLayout *s, const RelFileLocator *loc, uint64 part_id) { pgshim_unreached("sift_esc_coarse_leave"); }
void sift_fast_intent_release_all(SiftRowLockShmLayout *s) { pgshim_unreached("sift_fast_intent_release_all"); }
void sift_fast_intent_restore(SiftRowLockShmLayout *s, int slot, int mode) { pgshim_unreached("sift_fast_intent_restore"); }
