/*
 * test/unit/col/f2/scope/probe_cache_oom.c - an allocation that fails inside the member cache of probe_keys() (col/f2/scope/probe_cache.c) leaves nothing
 * behind: a table the hash could not make takes its context with it, and a put that fails at any allocation (its bytes or the hash slot) leaves no
 * bytes that no entry owns, and no entry a get answers from. A snapshot of a hot standby lists every xid in progress in subxip, overflowed or not: a
 * get under one that differs from the put's only there, or only in being taken in recovery, misses. A get pins its members: no eviction, invalidation or put frees
 * them before the reader unpins, and an entry dropped while pinned goes at the last unpin.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

static void *test_alloc(MemoryContext c, Size n);
static void test_free(void *p);
static void test_delete_context(MemoryContext cx);

#define MemoryContextAlloc			test_alloc
#define sift_cache_free				test_free
#define sift_cache_delete_context	test_delete_context
#include "col/f2/scope/probe_cache.c"
#undef sift_cache_delete_context
#undef sift_cache_free
#undef MemoryContextAlloc

#define NSLOT		8
#define NLIVE		32
#define CACHE_CX	((MemoryContext) 2)

int			sift_backend_cache_kb = 1024;

Size
sift_cache_limit_bytes(void)
{
	return (Size) sift_backend_cache_kb * 1024;
}
int			XactIsoLevel = XACT_READ_COMMITTED;
sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;

static ProbeEnt slots[NSLOT];
static bool slot_used[NSLOT];
static void *live[NLIVE];
static int	contexts;
static bool fail_table,
			fail_enter;
static int	fail_alloc_at,
			nalloc;

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

MemoryContext
sift_cache_create_context(const char *name)
{
	contexts++;
	return CACHE_CX;
}

static void
test_delete_context(MemoryContext cx)
{
	contexts--;
	memset(live, 0, sizeof(live));
	memset(slot_used, 0, sizeof(slot_used));
}

void
sift_cache_register(const SiftCacheKind *kind)
{
}

void
sift_syscache_register(int cacheid, SyscacheCallbackFunction func, Datum arg)
{
}

bool
sift_cache_room(Size need)
{
	return true;
}

bool
sift_cache_commit(void)
{
	return true;
}

uint64
sift_cache_tick(void)
{
	return 1;
}

uint32
sift_f2_rel_hash(Relation rel)
{
	return 7;
}

CommandId
GetCurrentCommandId(bool used)
{
	return 1;
}

int
GetCurrentTransactionNestLevel(void)
{
	return 1;
}

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return 1;
}

TransactionId
GetTopTransactionIdIfAny(void)
{
	return InvalidTransactionId;
}

HTAB *
hash_create(const char *tabname, long nelem, const HASHCTL *info, int flags)
{
	if (fail_table)
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory: hash table")));
	return (HTAB *) slots;
}

long
hash_get_num_entries(HTAB *hashp)
{
	long		n = 0;

	for (int i = 0; i < NSLOT; i++)
		n += slot_used[i];
	return n;
}

void *
hash_search(HTAB *hashp, const void *keyPtr, HASHACTION action, bool *foundPtr)
{
	int			free_slot = -1;

	for (int i = 0; i < NSLOT; i++)
		if (slot_used[i] && memcmp(&slots[i].k, keyPtr, sizeof(ProbeKey)) == 0)
		{
			slot_used[i] = action != HASH_REMOVE;
			if (foundPtr != NULL)
				*foundPtr = true;
			return &slots[i];
		}
		else if (!slot_used[i] && free_slot < 0)
			free_slot = i;
	if (action != HASH_ENTER)
		return NULL;
	if (fail_enter)
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory: hash entry")));
	slot_used[free_slot] = true;
	memcpy(&slots[free_slot].k, keyPtr, sizeof(ProbeKey));
	*foundPtr = false;
	return &slots[free_slot];
}

void
hash_seq_init(HASH_SEQ_STATUS *status, HTAB *hashp)
{
	status->curBucket = 0;
}

void *
hash_seq_search(HASH_SEQ_STATUS *status)
{
	while (status->curBucket < NSLOT)
		if (slot_used[status->curBucket++])
			return &slots[status->curBucket - 1];
	return NULL;
}

static void *
test_alloc(MemoryContext c, Size n)
{
	void	   *p;

	if (++nalloc == fail_alloc_at)
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory: entry bytes")));
	p = palloc(n);
	for (int i = 0; i < NLIVE; i++)
		if (live[i] == NULL)
		{
			live[i] = p;
			break;
		}
	return p;
}

static void
test_free(void *p)
{
	for (int i = 0; i < NLIVE; i++)
		if (live[i] == p)
			live[i] = NULL;
	pfree(p);
}

static RelationData rel = {.rd_id = 10},
			ix = {.rd_id = 11};
static TransactionId xip[2] = {100, 101},
			subxip[1] = {102};
static SnapshotData snap = {.xmin = 100,.xmax = 103,.xip = xip,.xcnt = 2,.subxip = subxip,.subxcnt = 1};
static const int64 vals[3] = {1, 2, 3};

/* Whether a get of key under s answers: its count and last member, read while it is pinned */
static bool
get(int64 key, Snapshot s, uint32 *n, int64 *last)
{
	const int64 *got;
	SiftCachePin *pin;

	if (!sift_f2s_probe_cache_get(&rel, &ix, 1, 2, key, s, &got, n, &pin))
		return false;
	*last = *n > 0 ? got[*n - 1] : 0;
	sift_pin_cache_unpin(pin);
	return true;
}

/* Does a get under b answer the put of key under a */
static bool
answers(int64 key, Snapshot a, Snapshot b)
{
	uint32		n;
	int64		last;

	sift_f2s_probe_cache_put(&rel, &ix, 1, 2, key, a, vals, lengthof(vals));
	return get(key, b, &n, &last);
}

static void
check_recovery(void)
{
	static TransactionId sub_a[1] = {102},
				sub_b[1] = {104};
	SnapshotData a = {.xmin = 100,.xmax = 105,.subxip = sub_a,.subxcnt = 1,.suboverflowed = true,.takenDuringRecovery = true};
	SnapshotData b = a;
	SnapshotData primary = a;

	b.subxip = sub_b;
	primary.takenDuringRecovery = false;
	SIFT_CHECKF(answers(10, &a, &a), "a get under the snapshot of the put answers it");
	SIFT_CHECKF(!answers(11, &a, &b), "a get under a standby snapshot whose overflowed subxip differs answers the put");
	SIFT_CHECKF(!answers(12, &a, &primary), "a get under a snapshot taken outside recovery answers the put of one taken in it");
	b.takenDuringRecovery = false;
	SIFT_CHECKF(answers(13, &primary, &b), "outside recovery the subxids of an overflowed snapshot do not part two gets");
}

/* Only an MVCC snapshot keys an entry: SnapshotAny and SnapshotSelf have no bounds, which a zeroed MVCC snapshot would match, so a put under one keeps the entry there */
static void
check_kinds(void)
{
	SnapshotData mvcc = {.snapshot_type = SNAPSHOT_MVCC},
				any = {.snapshot_type = SNAPSHOT_ANY},
				self = {.snapshot_type = SNAPSHOT_SELF};

	SIFT_CHECKF(answers(20, &mvcc, &mvcc), "a get under the MVCC snapshot of the put answers it");
	SIFT_CHECKF(!answers(21, &mvcc, &any), "a get under SnapshotAny answers the put of an MVCC snapshot");
	SIFT_CHECKF(!answers(22, &any, &mvcc), "a get under an MVCC snapshot answers the put of SnapshotAny");
	SIFT_CHECKF(!answers(23, &any, &any), "a get under SnapshotAny answers the put of SnapshotAny");
	SIFT_CHECKF(!answers(24, &self, &self), "a get under SnapshotSelf answers the put of SnapshotSelf");
	SIFT_CHECKF(answers(25, &mvcc, &mvcc) && answers(25, &any, &mvcc), "a put under SnapshotAny evicts the entry of an MVCC snapshot");
	XactIsoLevel = XACT_SERIALIZABLE;
	SIFT_CHECKF(!answers(26, &mvcc, &mvcc), "a get of a serializable transaction answers from the cache, taking no predicate lock");
	XactIsoLevel = XACT_READ_COMMITTED;
}

/* Whether the put failed */
static bool
try_put(int64 key)
{
	volatile bool failed = false;
	sigjmp_buf	jb,
			   *saved = PG_exception_stack;

	nalloc = 0;
	if (sigsetjmp(jb, 0) == 0)
	{
		PG_exception_stack = &jb;
		sift_f2s_probe_cache_put(&rel, &ix, 1, 2, key, &snap, vals, lengthof(vals));
	}
	else
		failed = true;
	PG_exception_stack = saved;
	fail_alloc_at = 0;
	fail_enter = fail_table = false;
	return failed;
}

static void
put(int64 key, bool ok, const char *what)
{
	const bool	failed = try_put(key);

	SIFT_CHECKF(failed != ok, "%s: the put %s", what, failed ? "failed" : "did not fail");
}

static int
orphans(void)
{
	int			n = 0;

	for (int i = 0; i < NLIVE; i++)
	{
		bool		owned = false;

		for (int s = 0; live[i] != NULL && s < NSLOT; s++)
			owned |= slot_used[s] && (void *) slots[s].members == live[i];
		n += live[i] != NULL && !owned;
	}
	return n;
}

/* After a put that failed (or not) at an allocation, the cache owns every byte it keeps and a get answers a complete entry: the put's, or one from before it (old) */
static void
check_put(int64 key, bool failed, bool old, const char *what)
{
	uint32		n;
	int64		last;
	const bool	hit = get(key, &snap, &n, &last);

	SIFT_CHECKF(orphans() == 0, "%s: %d allocations no entry owns", what, orphans());
	SIFT_CHECKF(failed ? old || !hit : hit, "%s: a get %s", what, hit ? "answered from the failed entry" : "missed the put");
	SIFT_CHECKF(!hit || (n == 3 && last == 3), "%s: the entry holds %u members", what, n);
}

/* What a reader holds stays: the members of a pinned entry outlive an eviction, an invalidation, a put of its key and a drop of the cache, then go at the unpin */
static void
check_pins(void)
{
	const int64 *got;
	uint32		n;
	int64		last;
	SiftCachePin *pin;
	static const int64 other[2] = {7, 8};

	sift_f2s_probe_cache_put(&rel, &ix, 1, 2, 40, &snap, vals, lengthof(vals));
	SIFT_CHECKF(sift_f2s_probe_cache_get(&rel, &ix, 1, 2, 40, &snap, &got, &n, &pin), "a get answers the put to pin");
	while (probe_cache_evict_one(NULL))
		;
	SIFT_CHECKF(hash_get_num_entries(probe_tab) == 1 && got[2] == 3, "eviction freed a pinned entry");
	probe_cache_inval((Datum) 0, 0, 0);
	SIFT_CHECKF(got[2] == 3 && !get(40, &snap, &n, &last), "an invalidated pinned entry still answers, or lost its members");
	sift_f2s_probe_cache_put(&rel, &ix, 1, 2, 40, &snap, other, lengthof(other));
	SIFT_CHECKF(got[2] == 3 && n == 3, "a put of the key replaced the members a reader holds");
	probe_cache_evict_all(NULL);
	SIFT_CHECKF(probe_tab != NULL && hash_get_num_entries(probe_tab) == 1, "dropping the cache freed a pinned entry");
	sift_pin_cache_unpin(pin);
	SIFT_CHECKF(hash_get_num_entries(probe_tab) == 0 && orphans() == 0, "the last unpin leaves %ld entries and %d orphans", hash_get_num_entries(probe_tab), orphans());
	probe_cache_evict_all(NULL);
}

int
main(void)
{
	uint32		n;
	int64		last;

	pgshim_error_hook = pg_re_throw;
	fail_table = true;
	put(1, false, "a table the hash could not make");
	SIFT_CHECKF(contexts == 0 && probe_cx == NULL && probe_tab == NULL, "a failed table leaves %d contexts", contexts);

	put(1, true, "a put");
	SIFT_CHECKF(get(1, &snap, &n, &last) && n == 3 && last == 3, "a get answers the put");
	for (int at = 1; at <= 3; at++)
	{
		fail_alloc_at = at;
		check_put(2, try_put(2), false, "a new entry whose allocation failed");
		fail_alloc_at = at;
		check_put(1, try_put(1), true, "an old entry whose allocation failed");
		put(1, true, "a put again");
	}
	fail_enter = true;
	put(3, false, "a put the hash could not take");
	check_put(3, true, false, "a new entry the hash could not take");
	SIFT_CHECKF(get(1, &snap, &n, &last) && n == 3, "the other entry stays");
	check_recovery();
	check_kinds();
	check_pins();
	probe_cache_evict_all(NULL);
	SIFT_CHECKF(contexts == 0, "evicting all leaves %d contexts", contexts);
	return sift_check_summary();
}

void sift_cache_delete_context(MemoryContext cx) { MemoryContextDelete(cx); }
