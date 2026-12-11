/*
 * test/unit/col/dsmreg.c - the creation of a segment of col/dsmreg.c that fails: a shortage is no table, any other error goes on; either way the attempt gives back the resource owner it made
 * and leaves the one of the caller current.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "core/shm/dsmreg.c"
#include "core/shm/arena.c"

#include "test/common/check.h"

volatile uint32 InterruptHoldoffCount;
ErrorContextCallback *error_context_stack;
sigjmp_buf *PG_exception_stack;
ResourceOwner CurrentResourceOwner;
BackendType MyBackendType = B_BACKEND;

static char caller_owner;
static char attempt_owner;
static int	owners_live;
static int	fail_code;
static ErrorData error;
static Dir directory;
static LWLockPadded locks[64];
LWLockPadded *MainLWLockArray = locks;
MemoryContext TopMemoryContext = (MemoryContext) 2;
static bool lock_held;
static bool segment_live;
static char segment;

bool
LWLockAcquire(LWLock *lock, LWLockMode mode)
{
	SIFT_CHECK(lock == AddinShmemInitLock && !lock_held);
	lock_held = true;
	HOLD_INTERRUPTS();
	return true;
}

void
LWLockRelease(LWLock *lock)
{
	SIFT_CHECK(lock == AddinShmemInitLock && lock_held && InterruptHoldoffCount > 0);
	lock_held = false;
	RESUME_INTERRUPTS();
}

void *
ShmemInitStruct(const char *name, Size size, bool *found)
{
	static pg_atomic_uint32 ready;

	pg_atomic_init_u32(&ready, 1);
	*found = true;
	return &ready;
}

void *
GetNamedDSMSegment(const char *name, size_t size, SiftDsmInit init, bool *found
#if PG_VERSION_NUM >= 190000
				   , void *arg
#endif
)
{
	*found = true;
	return &directory;
}

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

static void
throw_error(int code)
{
	error.sqlerrcode = code;
	error.message = "DSM operation failed";
	InterruptHoldoffCount = 0;
	CurrentMemoryContext = (MemoryContext) 3;
	pg_re_throw();
}

ResourceOwner
ResourceOwnerCreate(ResourceOwner parent, const char *name)
{
	owners_live++;
	return (ResourceOwner) &attempt_owner;
}

void
ResourceOwnerRelease(ResourceOwner owner, ResourceReleasePhase phase, bool isCommit, bool isTopLevel)
{
}

void
ResourceOwnerDelete(ResourceOwner owner)
{
	SIFT_CHECKF(owner == (ResourceOwner) &attempt_owner && CurrentResourceOwner != owner, "the resource owner deleted is the attempt's, and not current");
	owners_live--;
}

/* The system has no segment to give: the error of the code the test sets */
dsm_segment *
dsm_create(Size size, int flags)
{
	if (fail_code != 0)
		throw_error(fail_code);
	segment_live = true;
	return (dsm_segment *) &segment;
}

dsm_segment *
dsm_find_mapping(dsm_handle handle)
{
	return NULL;
}

void
dsm_pin_mapping(dsm_segment *seg)
{
}

void *
dsm_segment_address(dsm_segment *seg)
{
	return &segment;
}

dsm_segment *
dsm_attach(dsm_handle handle)
{
	SIFT_CHECK(CurrentResourceOwner == NULL);
	throw_error(ERRCODE_INTERNAL_ERROR);
	return NULL;
}

void
dsm_detach(dsm_segment *seg)
{
	SIFT_CHECK(seg == (dsm_segment *) &segment && segment_live);
	segment_live = false;
}

ErrorData *
CopyErrorData(void)
{
	ErrorData  *e = palloc(sizeof(ErrorData));

	*e = error;
	return e;
}

void
FreeErrorData(ErrorData *e)
{
	pfree(e);
}

void
FlushErrorState(void)
{
}

static dsm_segment *made;

static void
create(void)
{
	made = create_segment("sift_test_table", 1024);
}

/* Whether the creation raised an ERROR, caught as the caller of the code under test would catch it */
static bool
create_raises(int code)
{
	sigjmp_buf	jb;
	sigjmp_buf *outer = PG_exception_stack;

	fail_code = code;
	made = (dsm_segment *) &made;
	if (sigsetjmp(jb, 0) != 0)
	{
		PG_exception_stack = outer;
		return true;
	}
	PG_exception_stack = &jb;
	create();
	PG_exception_stack = outer;
	return false;
}

static void
test_failed_creation_gives_owner_back(void)
{
	static const struct
	{
		int			code;
		bool		raises;
		const char *what;
	}			cases[] = {
		{ERRCODE_DISK_FULL, false, "a shortage"},
		{ERRCODE_INTERNAL_ERROR, true, "another error"},
	};

	for (int i = 0; i < lengthof(cases); i++)
	{
		CurrentResourceOwner = (ResourceOwner) &caller_owner;
		SIFT_CHECKF(create_raises(cases[i].code) == cases[i].raises, "%s %s", cases[i].what, cases[i].raises ? "goes on" : "is no table");
		SIFT_CHECKF(cases[i].raises || made == NULL, "%s is no segment", cases[i].what);
		SIFT_CHECKF(CurrentResourceOwner == (ResourceOwner) &caller_owner, "after %s the resource owner of the attempt is left current", cases[i].what);
		SIFT_CHECKF(owners_live == 0, "after %s the resource owner of the attempt is never deleted", cases[i].what);
		owners_live = 0;
	}
}

static void
init_error(SIFT_DSM_INIT_ARGS)
{
	SIFT_CHECK(segment_live && lock_held && CurrentMemoryContext == TopMemoryContext);
	throw_error(ERRCODE_INTERNAL_ERROR);
}

static void
test_dsm_unwind(void)
{
	DirEnt	   *e = &directory.ent[0];
	MemoryContext cx = CurrentMemoryContext;

	CurrentResourceOwner = (ResourceOwner) &caller_owner;
	SIFT_DSM_INIT_CALL(dir_init, &directory);
	strlcpy(e->name, "sift_test_existing", sizeof(e->name));
	strlcpy(e->build, sift_dsm_code_id(), sizeof(e->build));
	e->size = 1024;
	e->handle = 1;
	for (int i = 0; i < 4; i++)
	{
		volatile bool caught = false;

		fail_code = i == 0 ? ERRCODE_INTERNAL_ERROR : 0;
		PG_TRY();
		{
			if (i < 2)
				(void) sift_dsm_try("sift_test_new", 1024, init_error);
			else if (i == 2)
				(void) sift_dsm_try(e->name, e->size, init_error);
			else
				(void) sift_dsm_find(e->name, NULL);
		}
		PG_CATCH();
		{
			SIFT_CHECK(!lock_held && InterruptHoldoffCount == 0);
			SIFT_CHECK(CurrentMemoryContext == cx && CurrentResourceOwner == (ResourceOwner) &caller_owner);
			SIFT_CHECK(!segment_live);
			caught = true;
		}
		PG_END_TRY();
		SIFT_CHECK(caught);
	}
}

static void
test_dir_entries_boundary(void)
{
	Dir			d;

	SIFT_DSM_INIT_CALL(dir_init, &d);
	sift_limit_eff[SIFT_LIM_shared_tables] = 2;
	for (int i = 0; i < 2; i++)
	{
		DirEnt	   *e = dir_claim(&d, "unit", NULL);

		SIFT_CHECKF(e != NULL, "dir_claim slot %d succeeds at_limit", i);
		e->handle = (dsm_handle) (i + 1);
		pg_atomic_write_u32(&e->users, 1);
		snprintf(e->name, sizeof(e->name), "tbl%d", i);
		strlcpy(e->build, "unit", sizeof(e->build));
	}
	SIFT_CHECKF(dir_claim(&d, "unit", NULL) == NULL, "dir_claim past shared_tables=2 returns NULL");
	d.ent[2].handle = 3;
	strlcpy(d.ent[2].name, "tbl2", sizeof(d.ent[2].name));
	strlcpy(d.ent[2].build, "unit", sizeof(d.ent[2].build));
	SIFT_CHECKF(dir_find(&d, "tbl1", "unit", 0) != NULL, "dir_find finds entry within shared_tables");
	SIFT_CHECKF(dir_find(&d, "tbl2", "unit", 0) == NULL, "dir_find skips entry past shared_tables");
	sift_limit_eff[SIFT_LIM_shared_tables] = DIR_ENTRIES;
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_shared_tables] = DIR_ENTRIES;
#ifndef __SANITIZE_THREAD__
	/* one thread; ThreadSanitizer does not find the jmp_buf the ERROR goes to */
	test_failed_creation_gives_owner_back();
	test_dsm_unwind();
#endif
	test_dir_entries_boundary();
	return sift_check_summary();
}
