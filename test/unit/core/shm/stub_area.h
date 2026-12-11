/*
 * test/unit/core/shm/stub_area.h - the server for test/unit/core/shm/manifest.c: an area of the heap (dsa_*), the reservations of the shared pools with failures a test sets, the
 * exit callbacks a test runs, and ereport by siglongjmp to the innermost PG_TRY.
 */
#ifndef SIFT_TEST_UNIT_STUB_AREA_H
#define SIFT_TEST_UNIT_STUB_AREA_H

int			MaxBackends = 128;
int			sift_shared_cache_kb = 1024;
char	   *sift_test_dsm_fail;
volatile uint32 InterruptHoldoffCount;
ErrorContextCallback *error_context_stack;
sigjmp_buf *PG_exception_stack;

static uint64 allocs;
static uint64 addresses;
static int64 reserved;
static bool reserve_fails;
static int64 reserve_cap;
static bool enlarge_fails;
static pg_on_exit_callback exit_cb[4];
static int	nexit;
static bool exit_in_alloc;
static bool alloc_fails;
static sigjmp_buf exit_jmp;

/* What errfinish does in the server: the error goes to the innermost PG_TRY */
void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

static void
throw_error(void)
{
	pg_re_throw();
}

/* Whether fn raised an ERROR, caught as the caller of the code under test would catch it */
static bool
raises(void (*fn) (void *), void *arg)
{
	sigjmp_buf	jb;
	sigjmp_buf *outer = PG_exception_stack;

	if (sigsetjmp(jb, 0) != 0)
	{
		PG_exception_stack = outer;
		return true;
	}
	PG_exception_stack = &jb;
	fn(arg);
	PG_exception_stack = outer;
	return false;
}

/* What proc_exit does on FATAL: the exit callbacks run, last registered first, and no PG_CATCH does */
static void
exit_now(void)
{
	exit_in_alloc = false;
	while (nexit > 0)
		exit_cb[--nexit] (1, (Datum) 0);
	siglongjmp(exit_jmp, 1);
}

void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	return stub_segment(size, init);
}

void *
sift_dsm_try_warm(const char *name, Size size, SiftDsmInit init, bool area)
{
	return sift_dsm_try(name, size, init);
}

void
before_shmem_exit(pg_on_exit_callback function, Datum arg)
{
	SIFT_CHECK(nexit < lengthof(exit_cb));
	exit_cb[nexit++] = function;
}

void
AbortOutOfAnyTransaction(void)
{
}

void
dsa_detach(dsa_area *a)
{
}

bool
RecoveryInProgress(void)
{
	return false;
}

MemoryContext
sift_cache_create_context(const char *name)
{
	return AllocSetContextCreate(CurrentMemoryContext, "test manifest area", ALLOCSET_SMALL_SIZES);
}

bool
sift_shm_reserve_shared(SiftShmPoolId pool, Size bytes)
{
	if (reserve_fails)
	{
		reserve_fails = false;
		throw_error();
	}
	while (reserve_cap > 0 && reserved + (int64) bytes > reserve_cap)
		if (sift_shm_manifest_evict_bytes(SIFT_SHM_MANIFEST, reserved + (int64) bytes - reserve_cap) == 0)
			return false;
	reserved += bytes;
	return true;
}

void
sift_shm_release_shared(SiftShmPoolId pool, Size bytes)
{
	reserved -= bytes;
}

Size
sift_shm_pool_used(SiftShmPoolId pool)
{
	return reserved;
}

Size
sift_shm_limit_bytes(void)
{
	return (Size) sift_shared_cache_kb * 1024;
}

static uint64 evictions;

void
sift_shm_note_eviction(SiftShmPoolId pool, uint64 count)
{
	evictions += count;
}

void
ResourceOwnerEnlarge(ResourceOwner owner)
{
	if (enlarge_fails)
	{
		enlarge_fails = false;
		throw_error();
	}
}

void
ResourceOwnerRemember(ResourceOwner owner, Datum value, const ResourceOwnerDesc *kind)
{
}

void
ResourceOwnerForget(ResourceOwner owner, Datum value, const ResourceOwnerDesc *kind)
{
}

void
sift_lease_invalidate(const RelFileLocator *loc)
{
}

void
sift_lease_invalidate_db(Oid db)
{
}

void
sift_xact_track_file(const RelFileLocator *loc)
{
}

/* The area is mappings of their own: a dsa_pointer is the address, and a read of a freed snapshot faults */
dsa_area *
dsa_create_ext(int tranche_id, size_t init_segment_size, size_t max_segment_size)
{
	return (dsa_area *) &allocs;
}

dsa_handle
dsa_get_handle(dsa_area *a)
{
	return 1;
}

static bool attach_fails;

dsa_area *
dsa_attach(dsa_handle handle)
{
	if (attach_fails)
		ereport(ERROR, (errcode(ERRCODE_INTERNAL_ERROR), errmsg("stub: the area cannot be attached")));
	return (dsa_area *) &allocs;
}

void
dsa_pin_mapping(dsa_area *a)
{
}

dsa_pointer
dsa_allocate_extended(dsa_area *a, size_t size, int flags)
{
	char	   *raw;

	if (exit_in_alloc)
		exit_now();
	if (alloc_fails)
	{
		alloc_fails = false;
		return InvalidDsaPointer;
	}
	allocs++;
	size += MAXIMUM_ALIGNOF;
	raw = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	SIFT_CHECK(raw != MAP_FAILED);
	*(size_t *) raw = size;
	return (dsa_pointer) (uintptr_t) (raw + MAXIMUM_ALIGNOF);
}

void
dsa_free(dsa_area *a, dsa_pointer dp)
{
	char	   *raw = (char *) (uintptr_t) dp - MAXIMUM_ALIGNOF;

	munmap(raw, *(size_t *) raw);
}

void *
dsa_get_address(dsa_area *a, dsa_pointer dp)
{
	SIFT_CHECKF(a != NULL, "a snapshot is read outside an area this backend has attached");
	addresses++;
	return (void *) (uintptr_t) dp;
}

#endif
