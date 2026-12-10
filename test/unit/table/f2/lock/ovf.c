/*
 * test/unit/table/f2/lock/ovf.c - the area of the row lock chunks is attached with no stripe lock held (an attach takes the lock of the dynamic shared memory of the server and maps a
 * segment): a read of a stripe that has chunks, by a backend that has not mapped the area made by another, maps it before the stripe is locked and finds its entries.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

char	   *sift_test_dsm_fail = NULL;

#include "table/f2/lock/ovf.c"

extern void sift_rowlock_stripe_acquire(SiftRowLockTable *t, int si, LWLockMode mode);

sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;

static SiftRowLockTable *tbl;
static SiftRowLockChunk chunk;
static int	stripes_held;
static int	area_locks;
static int	owners_released;
static int	owners_deleted;
static char parent_owner, attempt_owner;
ResourceOwner CurrentResourceOwner;
volatile uint32 InterruptHoldoffCount;
static int	attaches;
static int	attaches_locked;

struct dsm_segment
{
	bool		mapped;
	bool		pinned;
};

static dsm_segment area_segment, existing_segment;

static bool
is_stripe(LWLock *l)
{
	return l >= &tbl->hdr[0].lock && l <= &tbl->hdr[SIFT_ROWLOCK_PARTITIONS - 1].lock;
}

bool
LWLockAcquire(LWLock *l, LWLockMode mode)
{
	stripes_held += is_stripe(l);
	if (l == &tbl->area_lock)
	{
		area_locks++;
		InterruptHoldoffCount++;
	}
	return true;
}

void
LWLockRelease(LWLock *l)
{
	stripes_held -= is_stripe(l);
	if (l == &tbl->area_lock)
	{
		SIFT_CHECKF(InterruptHoldoffCount > 0, "the area lock has an interrupt holdoff at release");
		area_locks--;
		InterruptHoldoffCount--;
	}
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

dsm_segment *
dsm_attach(dsm_handle handle)
{
	attaches++;
	attaches_locked += stripes_held > 0;
	SIFT_CHECK(handle == 42);
	return &existing_segment;
}

dsa_area *
dsa_attach_in_place(void *place, dsm_segment *segment)
{
	SIFT_CHECK(place == &existing_segment && segment == &existing_segment);
	return (dsa_area *) &chunk;
}

void
dsa_pin_mapping(dsa_area *a)
{
}

void *
dsa_get_address(dsa_area *a, dsa_pointer p)
{
	return &chunk;
}

ResourceOwner
ResourceOwnerCreate(ResourceOwner parent, const char *name)
{
	SIFT_CHECK(parent == (ResourceOwner) &parent_owner);
	return (ResourceOwner) &attempt_owner;
}

void
ResourceOwnerRelease(ResourceOwner res, ResourceReleasePhase phase, bool isCommit, bool isTopLevel)
{
	SIFT_CHECK(res == (ResourceOwner) &attempt_owner);
	area_segment.mapped = false;
	owners_released++;
}

void
ResourceOwnerDelete(ResourceOwner res)
{
	SIFT_CHECK(res == (ResourceOwner) &attempt_owner && CurrentResourceOwner == (ResourceOwner) &parent_owner);
	owners_deleted++;
}

int
geterrcode(void)
{
	return ERRCODE_QUERY_CANCELED;
}

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

dsm_segment *
dsm_create(Size size, int flags)
{
	SIFT_CHECK(CurrentResourceOwner == (ResourceOwner) &attempt_owner);
	area_segment.mapped = true;
	return &area_segment;
}

void
dsm_pin_segment(dsm_segment *segment)
{
	SIFT_CHECK(segment->mapped);
	segment->pinned = true;
}

dsm_handle
dsm_segment_handle(dsm_segment *segment)
{
	SIFT_CHECK(segment == &area_segment);
	return 1;
}

void *
dsm_segment_address(dsm_segment *segment)
{
	return segment;
}

void
dsm_unpin_segment(dsm_handle handle)
{
	SIFT_CHECK(handle == 1 && area_segment.pinned);
	area_segment.pinned = false;
}

void
dsm_pin_mapping(dsm_segment *segment)
{
}

dsa_area *
dsa_create_in_place_ext(void *place, size_t size, int tranche, dsm_segment *segment, size_t init_segment_size, size_t max_segment_size)
{
	SIFT_CHECK(place == &area_segment && segment == &area_segment && segment->mapped && segment->pinned);
	InterruptHoldoffCount = 0;
	pg_re_throw();
}

static void
check_failed_create(void)
{
	CurrentResourceOwner = (ResourceOwner) &parent_owner;
	InterruptHoldoffCount = 1;
	pg_atomic_init_u32(&tbl->area_handle, DSM_HANDLE_INVALID);
	PG_TRY();
	{
		(void) area_of(tbl, true);
		SIFT_CHECKF(false, "a canceled area creation must rethrow");
	}
	PG_CATCH();
	{
		SIFT_CHECKF(CurrentResourceOwner == (ResourceOwner) &parent_owner, "area creation restores the caller's resource owner");
		SIFT_CHECKF(!area_segment.pinned && !area_segment.mapped, "failed area creation destroys the DSM segment");
		SIFT_CHECKF(handle_of(tbl) == DSM_HANDLE_INVALID, "failed area creation leaves no published handle");
		SIFT_CHECKF(owners_released == 1 && owners_deleted == 1, "area creation releases and deletes the attempt owner");
		SIFT_CHECKF(area_locks == 0 && InterruptHoldoffCount == 1, "area creation releases its lock and preserves the caller's holdoff");
	}
	PG_END_TRY();
	InterruptHoldoffCount = 0;
}

int
main(void)
{
	SiftRowLockKey k = {.locator = {.spcOid = 1663,.dbOid = 5,.relNumber = 16384},.tid = 7 << 16 | 1};
	int			si = 3;

	tbl = calloc(1, sizeof(SiftRowLockTable));
	check_failed_create();
	pg_atomic_init_u32(&tbl->area_handle, 42);
	tbl->hdr[si].table_n = SIFT_ROWLOCK_BUCKETS;
	tbl->hdr[si].overflow = 1;
	chunk.next = InvalidDsaPointer;
	chunk.n = 1;
	chunk.entries[0].key = k;
	chunk.tags[0] = sift_rowlock_tag(&k);

	LWLockAcquire(&tbl->hdr[si].lock, LW_EXCLUSIVE);
	(void) sift_rowlock_find(tbl, si, &k);
	(void) sift_rowlock_has_room(tbl, si);
	LWLockRelease(&tbl->hdr[si].lock);
	SIFT_CHECKF(attaches_locked == 0, "a read under the stripe lock attaches no area: %d attaches under it", attaches_locked);

	sift_rowlock_stripe_acquire(tbl, si, LW_EXCLUSIVE);
	SIFT_CHECKF(sift_rowlock_find(tbl, si, &k) == &chunk.entries[0], "the stripe locked for a read finds the entry in its chunk");
	LWLockRelease(&tbl->hdr[si].lock);
	SIFT_CHECKF(attaches == 1 && attaches_locked == 0, "the area is attached once, with no stripe lock held: %d attaches, %d under a stripe lock", attaches, attaches_locked);
	free(tbl);
	return sift_check_summary();
}
