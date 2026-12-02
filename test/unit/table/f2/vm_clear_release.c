/*
 * test/unit/table/f2/vm_clear_release.c - staged-flush VM race protection (table/f2/vm/clear.c):
 * 1. RESOURCE_RELEASE_BEFORE_LOCKS bumps vm_changes for every locked stripe while ShareLock is still held,
 *    so a VACUUM that sampled vm_changes before XACT_EVENT_PRE_COMMIT flushed staged writes sees a mismatch.
 * 2. Subtransaction commit (RELEASE SAVEPOINT) defers the bump to top-level end; subtransaction abort
 *    bumps before releasing subxact locks while keeping parent stripes tracked.
 * 3. Rewritten relfilenode in the same transaction (same OID lock, new RelFileLocator) tracks and bumps both.
 * 4. Exceeding VM_LOCKED_INLINE allocates overflow in TopTransactionContext, bumps all entries, and resets.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "storage/bufmgr.h"
#include "storage/smgr.h"

#include "table/f2/vm/clear.c"

#define MAX_LOCS 32

static ResourceReleaseCallback registered_cb = NULL;
static void *registered_arg = NULL;
static int	register_calls = 0;

static bool lock_held[SIFT_VM_LOCK_SLOTS];
static uint64 vm_changes[MAX_LOCS][SIFT_VM_LOCK_SLOTS];
static int	bumps_without_lock = 0;
static uint64 next_xid = 100;

void
RegisterResourceReleaseCallback(ResourceReleaseCallback callback, void *arg)
{
	registered_cb = callback;
	registered_arg = arg;
	register_calls++;
}

bool
sift_vm_rmgr_active(void)
{
	return true;
}

FullTransactionId
GetTopFullTransactionId(void)
{
	return FullTransactionIdFromU64(next_xid);
}

bool
LockHeldByMe(const LOCKTAG *locktag, LOCKMODE lockmode, bool sessionLock)
{
	uint32		stripe = locktag->locktag_field3 - SIFT_VM_LOCK_BASE;

	(void) lockmode;
	(void) sessionLock;
	return stripe < SIFT_VM_LOCK_SLOTS && lock_held[stripe];
}

void
LockPage(Relation relation, BlockNumber blkno, LOCKMODE lockmode)
{
	uint32		stripe = blkno - SIFT_VM_LOCK_BASE;

	(void) relation;
	(void) lockmode;
	if (stripe < SIFT_VM_LOCK_SLOTS)
		lock_held[stripe] = true;
}

uint64
sift_shm_tid_vm_changes(const RelFileLocator *locator, uint32 stripe, bool record)
{
	uint32		idx = locator->relNumber % MAX_LOCS;

	if (record)
	{
		if (!lock_held[stripe])
			bumps_without_lock++;
		vm_changes[idx][stripe]++;
	}
	return vm_changes[idx][stripe];
}

uint8
visibilitymap_get_status(Relation rel, BlockNumber heapBlk, Buffer *vmbuf)
{
	(void) rel;
	(void) heapBlk;
	*vmbuf = InvalidBuffer;
	return 0;
}

bool
sift_vm_apply_clear(Relation rel, Buffer vmbuf, BlockNumber vblock)
{
	(void) rel;
	(void) vmbuf;
	(void) vblock;
	return true;
}

void
ReleaseBuffer(Buffer buf)
{
	(void) buf;
}

static RelationData
make_rel(Oid relid, RelFileNumber relnum)
{
	static FormData_pg_class pgc = {.relpersistence = RELPERSISTENCE_PERMANENT};
	static SMgrRelationData smgr;
	RelationData rel = {0};

	rel.rd_id = relid;
	rel.rd_rel = &pgc;
	rel.rd_smgr = &smgr;
	rel.rd_locator = (RelFileLocator) {.spcOid = 1663,.dbOid = 5,.relNumber = relnum};
	rel.rd_lockInfo.lockRelId = (LockRelId) {.relId = relid,.dbId = 5};
	return rel;
}

static void
release_all_locks(void)
{
	memset(lock_held, 0, sizeof(lock_held));
}

int
main(void)
{
	/* 1. Staged-flush race: VACUUM snapshots vm_changes while writer holds lock; commit bumps before unlock */
	{
		RelationData rel = make_rel(1000, 1);
		const BlockNumber vblock = 5;
		const uint32 stripe = sift_vm_stripe(vblock);
		uint64		plan_changes;

		sift_tbl_vm_clear(&rel, vblock);
		SIFT_CHECK(register_calls == 1 && registered_cb != NULL);
		SIFT_CHECK(lock_held[stripe]);
		plan_changes = sift_shm_tid_vm_changes(&rel.rd_locator, stripe, false);
		SIFT_CHECK(plan_changes == 1);

		/* Writer commits: RESOURCE_RELEASE_BEFORE_LOCKS runs before locks are released */
		registered_cb(RESOURCE_RELEASE_BEFORE_LOCKS, true, true, registered_arg);
		release_all_locks();
		SIFT_CHECK(bumps_without_lock == 0);
		SIFT_CHECKF(sift_shm_tid_vm_changes(&rel.rd_locator, stripe, false) == plan_changes + 1,
					"commit must bump vm_changes past VACUUM's pre-flush snapshot");
		SIFT_CHECK(vm_locked_n == 0 && vm_locked == vm_locked_inline);
	}

	/* 2. Subtransaction commit defers bump; subtransaction abort bumps without dropping parent stripes */
	{
		RelationData rel = make_rel(1000, 2);
		const BlockNumber vblock = 64;
		const uint32 stripe = sift_vm_stripe(vblock);
		uint64		c0,
					c1;

		next_xid++;
		sift_tbl_vm_clear(&rel, vblock);
		c0 = sift_shm_tid_vm_changes(&rel.rd_locator, stripe, false);

		/* RELEASE SAVEPOINT: no bump, list kept */
		registered_cb(RESOURCE_RELEASE_BEFORE_LOCKS, true, false, registered_arg);
		SIFT_CHECK(sift_shm_tid_vm_changes(&rel.rd_locator, stripe, false) == c0);
		SIFT_CHECK(vm_locked_n == 1);

		/* ROLLBACK TO SAVEPOINT: bumps before subxact lock release, list kept for parent */
		registered_cb(RESOURCE_RELEASE_BEFORE_LOCKS, false, false, registered_arg);
		c1 = sift_shm_tid_vm_changes(&rel.rd_locator, stripe, false);
		SIFT_CHECK(c1 == c0 + 1);
		SIFT_CHECK(vm_locked_n == 1);

		/* Top-level COMMIT: bumps again and resets */
		registered_cb(RESOURCE_RELEASE_BEFORE_LOCKS, true, true, registered_arg);
		release_all_locks();
		SIFT_CHECK(sift_shm_tid_vm_changes(&rel.rd_locator, stripe, false) == c1 + 1);
		SIFT_CHECK(vm_locked_n == 0);
	}

	/* 3. Rewritten relfilenode in same transaction (same OID lock, new locator) */
	{
		RelationData r1 = make_rel(1000, 3);
		RelationData r2 = make_rel(1000, 4);
		const BlockNumber vblock = 96;
		const uint32 stripe = sift_vm_stripe(vblock);
		uint64		p1,
					p2;

		next_xid++;
		sift_tbl_vm_clear(&r1, vblock);
		p1 = sift_shm_tid_vm_changes(&r1.rd_locator, stripe, false);
		/* Same table OID already holds ShareLock(stripe), but relfilenode changed */
		sift_tbl_vm_clear(&r2, vblock);
		p2 = sift_shm_tid_vm_changes(&r2.rd_locator, stripe, false);
		SIFT_CHECK(p2 == 1);

		registered_cb(RESOURCE_RELEASE_BEFORE_LOCKS, true, true, registered_arg);
		release_all_locks();
		SIFT_CHECK(sift_shm_tid_vm_changes(&r1.rd_locator, stripe, false) == p1 + 1);
		SIFT_CHECK(sift_shm_tid_vm_changes(&r2.rd_locator, stripe, false) == p2 + 1);
	}

	/* 4. Overflow beyond VM_LOCKED_INLINE (20 distinct locators) */
	{
		const uint32 stripe = sift_vm_stripe(0);
		uint64		before[20];

		next_xid++;
		for (int i = 0; i < 20; i++)
		{
			RelationData r = make_rel(2000 + (Oid) i, 10 + (RelFileNumber) i);

			sift_tbl_vm_clear(&r, 0);
			before[i] = sift_shm_tid_vm_changes(&r.rd_locator, stripe, false);
		}
		SIFT_CHECK(vm_locked != vm_locked_inline && vm_locked_n == 20);
		registered_cb(RESOURCE_RELEASE_BEFORE_LOCKS, true, true, registered_arg);
		release_all_locks();
		for (int i = 0; i < 20; i++)
		{
			RelFileLocator loc = {.spcOid = 1663,.dbOid = 5,.relNumber = 10 + (RelFileNumber) i};

			SIFT_CHECK(sift_shm_tid_vm_changes(&loc, stripe, false) == before[i] + 1);
		}
		SIFT_CHECK(vm_locked == vm_locked_inline && vm_locked_n == 0);
		SIFT_CHECK(register_calls == 1);
		SIFT_CHECK(bumps_without_lock == 0);
	}

	pgshim_reset();
	return sift_check_summary();
}
