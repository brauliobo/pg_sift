/*
 * test/unit/table/f2/lock/kept_end.c - the end of a transaction and the committed updates a chunked stripe keeps (table/f2/lock/lock.c, reclaim_kept): an end that touched no row and whose
 * snapshot came after every update kept moves no horizon past them and reads no process array; one whose snapshot is not after them asks the horizon and sweeps the stripe.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"

#include "table/f2/lock/lock.c"

sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;

enum { KEPT = 1000 };

TransactionId TransactionXmin = FirstNormalTransactionId;
static int	horizons;
static int	sweeps;

uint32
sift_touched_count(void)
{
	return 0;
}

void
sift_touched_reset(void)
{
}

void
sift_esc_xact_end(XactEvent event)
{
}

FullTransactionId
ReadNextFullTransactionId(void)
{
	return FullTransactionIdFromEpochAndXid(0, KEPT + 100);
}

TransactionId
GetOldestNonRemovableTransactionId(Relation rel)
{
	horizons++;
	return KEPT + 50;
}

bool
LWLockAcquire(LWLock *l, LWLockMode mode)
{
	return true;
}

void
LWLockRelease(LWLock *l)
{
}

void *
dsa_get_address(dsa_area *a, dsa_pointer p)
{
	return (void *) p;
}

void
dsa_free(dsa_area *a, dsa_pointer p)
{
	free((void *) p);
}

dsa_pointer
dsa_allocate_extended(dsa_area *a, size_t size, int flags)
{
	return (dsa_pointer) aligned_alloc(PG_CACHE_LINE_SIZE, size);
}

void
sift_spec_end(SiftRowLockEntry *e, TransactionId xid)
{
}

bool
sift_ask_must(const SiftXidAsk *a)
{
	return false;
}

bool
TransactionIdPrecedes(TransactionId id1, TransactionId id2)
{
	return (int32) (id1 - id2) < 0;
}

void
sift_hold_drop_ended(SiftRowLockEntry *e, SiftXidAsk *a)
{
}

bool
IsTransactionState(void)
{
	return true;
}

MemoryContext
sift_cache_create_context(const char *name)
{
	return CurrentMemoryContext;
}

ResourceOwner
ResourceOwnerCreate(ResourceOwner parent, const char *name)
{
	return parent;
}

void
ResourceOwnerDelete(ResourceOwner res)
{
}

dsm_segment *
dsm_attach(dsm_handle handle)
{
	return (dsm_segment *) rows;
}

void *
dsm_segment_address(dsm_segment *seg)
{
	return seg;
}

void
dsm_pin_mapping(dsm_segment *seg)
{
}

dsa_area *
dsa_attach_in_place(void *place, dsm_segment *seg)
{
	return place;
}

void
dsa_pin_mapping(dsa_area *a)
{
}

bool
LWLockConditionalAcquire(LWLock *l, LWLockMode mode)
{
	sweeps++;
	return false;
}

/* The asks of the horizon and the sweeps of stripes of the end of a transaction that touched no row, with snapshot xmin */
static void
end(XactEvent event, TransactionId xmin, int want)
{
	horizons = sweeps = 0;
	TransactionXmin = xmin;
	sift_tbl_rowlock_xact_callback(event, NULL);
	SIFT_CHECKF(horizons == want && sweeps == want, "an end (%d) with xmin %u asks the horizon %d times (%d) and sweeps %d stripes (%d)", event, xmin, horizons, want, sweeps, want);
}

static SiftRowLockKey
kof(uint64 id)
{
	return (SiftRowLockKey) {.locator = {.spcOid = 1663,.dbOid = 5,.relNumber = 16384},.tid = (id << 16) | 1};
}

static SiftRowLockEntry *
find_id(int si, uint64 id)
{
	SiftRowLockKey k = kof(id);

	return sift_rowlock_find(rows, si, &k);
}

static void
test_last_locker_stripe(void)
{
	int			si = 7;
	SiftRowLockKey k;
	SiftRowLockEntry *e;
	Outside		o = OUTSIDE_INIT(NULL);
	MultiXactId ov = InvalidMultiXactId;
	uint8	   *tag = NULL;

	o.horizon = FullTransactionIdFromEpochAndXid(0, KEPT + 50);
	/* 1. Full table of LAST_LOCKERs with overflow room: slot_for_write uses overflow and keeps all 64 */
	for (uint64 i = 1; i <= SIFT_ROWLOCK_BUCKETS + 1; i++)
	{
		k = kof(i);
		if (i == SIFT_ROWLOCK_BUCKETS + 1)
			SIFT_CHECK(sift_rowlock_spare_take(rows));
		e = sift_rowlock_add(rows, si, &k);
		SIFT_CHECK(e != NULL);
		if (i <= SIFT_ROWLOCK_BUCKETS)
		{
			e->flags = SIFT_ROWLOCK_LAST_LOCKER;
			e->updater_fxid = FullTransactionIdFromU64(500 + i);
		}
		else
		{
			e->nholders = 1;
			e->holders[0] = (SiftRowLockHolder) {900, 1};
		}
	}
	k = kof(999);
	e = slot_for_write(si, &k, &o, true);
	SIFT_CHECKF(e != NULL && !in_table(si, e), "overflow with room does not evict primary LAST_LOCKER");
	e->nholders = 1;
	e->holders[0] = (SiftRowLockHolder) {901, 1};
	for (int i = 0; i < SIFT_ROWLOCK_BUCKETS; i++)
		SIFT_CHECK(rows->stripes[si].entries[i].flags == SIFT_ROWLOCK_LAST_LOCKER);

	/* 2. Aborted overflow lock does not evict primary LAST_LOCKER; committed one evicts only the oldest */
	{
		SiftTouched t = {.key = kof(999),.xid = 901};

		settle_locked(&t, si, false, false, &ov, &(TransactionId) {InvalidTransactionId});
		SIFT_CHECK(sift_rowlock_find(rows, si, &t.key) == NULL);
		SIFT_CHECK(find_id(si, 1) != NULL);
	}
	/* 3. table_n < 64 with overflow active: commit promotes chunk entry into primary table without evicting held entries */
	sift_rowlock_sweep(rows, si, reclaimable, &o);
	k = kof(SIFT_ROWLOCK_BUCKETS + 1);
	for (int i = 0; i < SIFT_ROWLOCK_BUCKETS - 1; i++)
		rows->stripes[si].entries[i].flags = 0, rows->stripes[si].entries[i].nholders = 1, rows->stripes[si].entries[i].holders[0].xid = 902;
	/* Shrink table_n to 63 while leaving chunk entry active (simulates rollback with area == NULL) */
	rows->hdr[si].table_n = SIFT_ROWLOCK_BUCKETS - 1;
	rows->stripes[si].entries[SIFT_ROWLOCK_BUCKETS - 1].flags = 0;
	{
		SiftTouched t = {.key = k,.xid = 900};

		settle_locked(&t, si, true, false, &ov, &(TransactionId) {InvalidTransactionId});
		e = sift_rowlock_find_tagged(rows, si, &k, &tag);
		SIFT_CHECKF(e != NULL && in_table(si, e) && e->flags == SIFT_ROWLOCK_LAST_LOCKER && rows->hdr[si].table_n == SIFT_ROWLOCK_BUCKETS,
					"settle_locked promotes into open primary slot (table_n < 64) when overflow exists");
	}
	/* 4. Full primary table of LAST_LOCKERs with no overflow: slot_for_write evicts only 1 oldest (63 kept) */
	si = 8;
	for (uint64 i = 1; i <= SIFT_ROWLOCK_BUCKETS; i++)
	{
		k = kof(10000 + i);
		e = sift_rowlock_add(rows, si, &k);
		e->flags = SIFT_ROWLOCK_LAST_LOCKER;
		e->updater_fxid = FullTransactionIdFromU64(500 + i);
	}
	k = kof(19999);
	e = slot_for_write(si, &k, &o, true);
	SIFT_CHECKF(e != NULL && in_table(si, e) && rows->hdr[si].overflow == InvalidDsaPointer, "full LAST_LOCKER stripe reuses 1 slot without chunk");
	SIFT_CHECKF(find_id(si, 10001) == NULL && find_id(si, 10002) != NULL,
				"slot_for_write evicts oldest LAST_LOCKER and keeps remaining 63");

	/* 5. Removing an overflow entry (rollback or full-active-primary commit) must never corrupt a chunk sibling swapped into *e */
	si = 10;
	for (uint64 i = 1; i <= SIFT_ROWLOCK_BUCKETS; i++)
	{
		k = kof(20000 + i);
		e = sift_rowlock_add(rows, si, &k);
		e->nholders = 1;
		e->holders[0] = (SiftRowLockHolder) {910, 1};
	}
	SIFT_CHECK(sift_rowlock_spare_take(rows));
	{
		SiftRowLockEntry *e_rb = sift_rowlock_add(rows, si, &(SiftRowLockKey[]){kof(29001)}[0]);
		SiftRowLockEntry *e_cm = sift_rowlock_add(rows, si, &(SiftRowLockKey[]){kof(29002)}[0]);
		SiftRowLockEntry *sib_staged = sift_rowlock_add(rows, si, &(SiftRowLockKey[]){kof(29003)}[0]);
		SiftRowLockEntry *sib_prep = sift_rowlock_add(rows, si, &(SiftRowLockKey[]){kof(29004)}[0]);
		SiftTouched t_rb = {.key = kof(29001),.xid = 911};
		SiftTouched t_cm = {.key = kof(29002),.xid = 912};

		e_rb->nholders = 1;
		e_rb->holders[0] = (SiftRowLockHolder) {911, 1};
		e_cm->nholders = 1;
		e_cm->holders[0] = (SiftRowLockHolder) {912, 1};
		sib_staged->flags = SIFT_ROWLOCK_STAGED_INSERT;
		sib_staged->updater_fxid = FullTransactionIdFromU64(913);
		sib_prep->flags = SIFT_ROWLOCK_PREPARE_HELD;
		sib_prep->nholders = 1;
		sib_prep->holders[0] = (SiftRowLockHolder) {914, 1};

		settle_locked(&t_rb, si, false, false, &ov, &(TransactionId) {InvalidTransactionId});
		settle_locked(&t_cm, si, true, false, &ov, &(TransactionId) {InvalidTransactionId});
		e = find_id(si, 29003);
		SIFT_CHECKF(e != NULL && e->flags == SIFT_ROWLOCK_STAGED_INSERT && XidFromFullTransactionId(e->updater_fxid) == 913,
					"chunk sibling STAGED_INSERT stays intact after overflow settle_locked");
		e = find_id(si, 29004);
		SIFT_CHECKF(e != NULL && e->flags == SIFT_ROWLOCK_PREPARE_HELD && e->nholders == 1 && e->holders[0].xid == 914,
					"chunk sibling PREPARE_HELD stays intact after overflow settle_locked");
		SIFT_CHECK(find_id(si, 29001) == NULL && find_id(si, 29002) == NULL);
		find_id(si, 29003)->flags = 0;
		e = find_id(si, 29004);
		e->flags = 0;
		e->nholders = 0;
		sift_rowlock_sweep(rows, si, reclaimable, &o);
	}
	sift_rowlock_chunks_release();
}

int
main(void)
{
	rows = calloc(1, sizeof(SiftRowLockTable));
	pg_atomic_init_u32(&rows->area_handle, 42);
	for (int si = 0; si < SIFT_ROWLOCK_PARTITIONS; si++)
		rows->hdr[si].overflow = InvalidDsaPointer;
	rows->hdr[9].overflow = 1;
	sift_rowlock_stripe_acquire(rows, 9, LW_EXCLUSIVE);
	rows->hdr[9].overflow = InvalidDsaPointer;
	SIFT_CHECKF(sift_rowlock_area_mapped(), "the backend maps the area of the chunks");
	pg_atomic_write_u64(&rows->kept[9], U64FromFullTransactionId(FullTransactionIdFromEpochAndXid(0, KEPT)));

	end(XACT_EVENT_COMMIT, KEPT + 10, 0);
	end(XACT_EVENT_ABORT, KEPT + 10, 0);
	end(XACT_EVENT_COMMIT, KEPT, 1);
	end(XACT_EVENT_ABORT, KEPT - 10, 1);
	pg_atomic_write_u64(&rows->kept[9], 0);
	end(XACT_EVENT_COMMIT, KEPT - 10, 0);
	test_last_locker_stripe();
	free(rows);
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
extern void pgshim_unreached(const char *what) __attribute__((noreturn));
bool sift_ask_committed(const SiftXidAsk *a, TransactionId xid) { pgshim_unreached("sift_ask_committed"); }
bool sift_ask_running(SiftXidAsk *a, TransactionId xid) { pgshim_unreached("sift_ask_running"); }
void sift_esc_note_tier1_release(const RelFileLocator *loc, uint64 part_id, uint32 count) { pgshim_unreached("sift_esc_note_tier1_release"); }
void sift_esc_pre_prepare(SiftTier1ReleaseCb release_cb) { pgshim_unreached("sift_esc_pre_prepare"); }
void sift_esc_prepared(void) { pgshim_unreached("sift_esc_prepared"); }
bool sift_hold_overflow_live(const SiftRowLockEntry *e, const SiftMxMembers *seen) { pgshim_unreached("sift_hold_overflow_live"); }
void sift_lock_2pc_mark_prepared(void) { pgshim_unreached("sift_lock_2pc_mark_prepared"); }
void sift_lock_2pc_prepare_row(const struct SiftTouched *t) { pgshim_unreached("sift_lock_2pc_prepare_row"); }
SiftRowLockShmLayout * sift_lock_shm_attach(void) { pgshim_unreached("sift_lock_shm_attach"); }
void sift_mx_free(SiftMxMembers *s) { pgshim_unreached("sift_mx_free"); }
bool sift_mx_live(const SiftMxMembers *s, bool ignore_own) { pgshim_unreached("sift_mx_live"); }
void sift_mx_read(SiftMxMembers *s, MultiXactId mx) { pgshim_unreached("sift_mx_read"); }
__attribute__((noinline)) SiftTouched sift_touched_at(uint32 i) { pgshim_unreached("sift_touched_at"); }
int32 sift_touched_remove(uint32 i) { pgshim_unreached("sift_touched_remove"); }
uint32 * sift_touched_sub_of(const RelFileLocator *loc, uint64 part_id, SubTransactionId sub, uint32 *n) { pgshim_unreached("sift_touched_sub_of"); }
void sift_touched_trim(void) { pgshim_unreached("sift_touched_trim"); }
