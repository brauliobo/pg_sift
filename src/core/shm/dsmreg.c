/*
 * col/dsmreg.c - see dsmreg.h.
 *
 * The tables are dynamic shared memory segments that a directory, a segment of the registry of PostgreSQL with a name and a size that never change, keeps by
 * the name asked, the identity of the library that asks (SIFT_CODE_ID, a hash of its sources and of the options that change them: a library that is not
 * byte for byte the same code never shares a table, whatever the size of its struct) and the size. The first backend that asks makes the table (nothing
 * is allocated at postmaster start); the others map it.
 *
 * The registry of PostgreSQL could not do this: it keeps the name and size of its first request until the postmaster restarts, raises an error for the
 * name at another size, and shares the entry between libraries whose struct has the same size and another layout. A table here is pinned while it is the one
 * of its library and given back, by the backend that makes or first maps another table of the name, when no backend maps it: the directory counts the backends that map a
 * table (an entry of a library that was replaced under the server, or of a size that a setting left, lasts as long as the backends of that library, and
 * no longer). Every change of the library or of a size is a table of its own; none is an error.
 *
 * A cache must not turn into an error. The shortage of what a table is made of (no room in /dev/shm, no more segments, a limit of files or memory: SQLSTATE class 53, from the
 * creation of the segment) is caught where it is raised, in sift_dsm_try: no table, and the reason in sift_dsm_why; the callers go without it, in a parallel worker, in a
 * background worker and under a statement that writes, none of which can start the subtransaction of sift_dsm_attach, which catches whatever else fails and also gives back the locks.
 * The directory itself is a segment of the registry of PostgreSQL, made once by the first backend that asks: the room for it is made sure of first (dir_segment), so that a shortage there is "no
 * table" as well.
 */
#include "postgres.h"

#include "access/xact.h"
#include "miscadmin.h"
#include "core/limits.h"
#include "core/sift.h"
#include "port/atomics.h"
#include "storage/dsm.h"
#include "storage/dsm_registry.h"
#include "storage/lwlock.h"
#include "storage/shmem.h"
#include "utils/memutils.h"
#include "utils/resowner.h"
#include "utils/varlena.h"

#include "col/am.h"
#include "core/shm/arena.h"
#include "core/shm/dsmreg.h"
#include "core/code_id.h"
#include "core/shm/budget.h"
#include "core/subxact.h"

/* The directory. Its name, its size and the layout of everything below are fixed forever (a new layout is a new name): it is the one segment that two libraries of any age ask at the same size */
#define DIR_NAME		"pg_sift_dsm_dir"
#define DIR_MAGIC		0x53494654
#define DIR_ENTRIES		1024

/* Retained entries never look idle to older libraries sharing this directory. */
#define DIR_WARM_DSA		(UINT32_C(1) << 31)
#define DIR_WARM_LEDGER		(UINT32_C(1) << 30)
#define DIR_WARM_BITS		(DIR_WARM_DSA | DIR_WARM_LEDGER)

typedef struct DirEnt
{
	char		name[40];
	char		build[SIFT_DSM_CODE_ID_BYTES];
	uint64		size;
	dsm_handle	handle;			/* DSM_HANDLE_INVALID: the entry is free */
	pg_atomic_uint32 users;		/* backends that map the table */
} DirEnt;

typedef struct Dir
{
	uint32		magic;
	uint32		pad;
	DirEnt		ent[DIR_ENTRIES];
} Dir;

StaticAssertDecl(sizeof(DirEnt) == 72 && sizeof(Dir) == 8 + 72 * DIR_ENTRIES, "the directory of the shared tables never changes its layout");

static void
dir_init(SIFT_DSM_INIT_ARGS)
{
	Dir		   *d = ptr;

	memset(d, 0, sizeof(Dir));
	d->magic = DIR_MAGIC;
	for (int i = 0; i < DIR_ENTRIES; i++)
		pg_atomic_init_u32(&d->ent[i].users, 0);
}

static const char *why = "";
static const char *why_hint = NULL;
static char why_text[256];

#ifdef SIFT_TESTING
/* sift.test_dsm_fail: parts of table names (comma separated) whose segment cannot be made, as when /dev/shm is full; "bgworker:" before a part: for the background workers only */
char	   *sift_test_dsm_fail = NULL;

static bool
test_fails(const char *name)
{
	List	   *parts = NIL;
	bool		fails = false;

	if (sift_test_dsm_fail == NULL || sift_test_dsm_fail[0] == '\0' || !SplitIdentifierString(pstrdup(sift_test_dsm_fail), ',', &parts))
		return false;
	foreach_ptr(char, part, parts)
	{
		bool		worker = strncmp(part, "bgworker:", 9) == 0;

		fails |= (!worker || MyBackendType == B_BG_WORKER) && strstr(name, part + (worker ? 9 : 0)) != NULL;
	}
	return fails;
}
#endif

const char *
sift_dsm_why(void)
{
	return why;
}

/*
 * The segment of a table, NULL where the system cannot make it (why says it). The attempt has a resource owner of its own: the descriptor that a failed creation leaves is released here, and
 * a transaction that commits does not report it as a leak. Any error that is not a shortage goes on, the owner of the caller current again and the attempt's given back.
 */
static dsm_segment *
create_segment(const char *name, Size size)
{
	MemoryContext cx = CurrentMemoryContext;
	ResourceOwner owner = CurrentResourceOwner,
				attempt = ResourceOwnerCreate(owner, "sift shared table");
	dsm_segment *seg = NULL;
	uint32		holdoff = InterruptHoldoffCount;

	CurrentResourceOwner = attempt;
	PG_TRY();
	{
#ifdef SIFT_TESTING
		if (test_fails(name))
			ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("could not resize shared memory segment \"/PostgreSQL.0\" to %zu bytes: No space left on device (test)", size)));
#endif
		seg = dsm_create(size, 0);
		dsm_pin_mapping(seg);
	}
	PG_CATCH();
	{
		ErrorData  *e;

		MemoryContextSwitchTo(cx);
		InterruptHoldoffCount = holdoff;
		e = CopyErrorData();
		ResourceOwnerRelease(attempt, RESOURCE_RELEASE_BEFORE_LOCKS, false, false);
		CurrentResourceOwner = owner;
		ResourceOwnerDelete(attempt);
		if (ERRCODE_TO_CATEGORY(e->sqlerrcode) != ERRCODE_INSUFFICIENT_RESOURCES)
		{
			FreeErrorData(e);
			PG_RE_THROW();
		}
		FlushErrorState();
		strlcpy(why_text, e->message, sizeof(why_text));
		why = why_text;
		why_hint = "Make room for dynamic shared memory (dynamic_shared_memory_type, the size of /dev/shm).";
		FreeErrorData(e);
		return NULL;
	}
	PG_END_TRY();
	CurrentResourceOwner = owner;
	ResourceOwnerDelete(attempt);
	return seg;
}

static void *
shmem_try_locked(const char *name, Size size, bool *found)
{
	MemoryContext cx = CurrentMemoryContext;
	int holdoff = InterruptHoldoffCount;
	void *volatile ptr = NULL;

	Assert(LWLockHeldByMeInMode(AddinShmemInitLock, LW_EXCLUSIVE));
	PG_TRY();
	{
		ptr = ShmemInitStruct(name, size, found);
	}
	PG_CATCH();
	{
		if (geterrcode() != ERRCODE_OUT_OF_MEMORY)
			PG_RE_THROW();
		MemoryContextSwitchTo(cx);
		FlushErrorState();
		InterruptHoldoffCount = holdoff;
	}
	PG_END_TRY();
	return ptr;
}

static pg_atomic_uint32 *
dir_made(void)
{
	static pg_atomic_uint32 *made;
	static bool tried;
	bool		found;

	if (!tried)
	{
		tried = true;
		LWLockAcquire(AddinShmemInitLock, LW_EXCLUSIVE);
		made = shmem_try_locked("pg_sift_dsm_dir_made", sizeof(*made), &found);
		if (made != NULL && !found)
			pg_atomic_init_u32(made, 0);
		LWLockRelease(AddinShmemInitLock);
	}
	return made;
}

/* PG19+ moved SHMEM_INDEX_KEYSIZE (48) out of storage/shmem.h into shmem.c. */
#ifdef SHMEM_INDEX_KEYSIZE
#define SIFT_SHMEM_KEYSIZE		SHMEM_INDEX_KEYSIZE
#else
#define SIFT_SHMEM_KEYSIZE		48
#endif

int
sift_tranche_shared(const char *name)
{
	char		key[SIFT_SHMEM_KEYSIZE];
	int		   *slot;
	bool		found;
	int			tranche;

	SIFT_INVARIANT(strlen(name) + sizeof("sift_tranche:") <= sizeof(key),
				   "sift: shared tranche name %s is too long", name);
	snprintf(key, sizeof(key), "sift_tranche:%s", name);
	LWLockAcquire(AddinShmemInitLock, LW_EXCLUSIVE);
	slot = ShmemInitStruct(key, sizeof(int), &found);
	if (!found)
		*slot = sift_tranche_new(name);
	tranche = *slot;
	LWLockRelease(AddinShmemInitLock);
	sift_tranche_register(tranche, name);
	return tranche;
}

/*
 * The directory is made by the registry of PostgreSQL, which raises a shortage as an ordinary error with its locks held, and keeps an entry for the name that the failed creation never filled (every
 * later ask of the name is an error too, until the server restarts). So until the directory is made the room is made sure of first, with a segment of the directory's size that is given back at once
 * and a shortage caught as that of any table (create_segment): NULL, and why says it. Once it is made the registry only maps it, and no backend pays a segment for it.
 */
static Dir *
dir_segment(void)
{
	static Dir *dir;
	pg_atomic_uint32 *made;
	dsm_segment *probe;
	bool		found;

	if (dir != NULL)
		return dir;
	made = dir_made();
	if (made == NULL || pg_atomic_read_u32(made) == 0)
	{
		if ((probe = create_segment(DIR_NAME, sizeof(Dir))) == NULL)
			return NULL;
		dsm_detach(probe);
	}
	dir = sift_get_named_dsm_segment(DIR_NAME, sizeof(Dir), dir_init, &found);
	if (made != NULL)
		pg_atomic_write_u32(made, 1);
	return dir;
}

/* The directory, or NULL when the segment of its name is not a directory of this layout (why says it) */
static Dir *
dir_get(void)
{
	Dir		   *d = dir_segment();

	if (d == NULL)
		return NULL;
	if (d->magic == DIR_MAGIC)
		return d;
	why = "the directory of the shared tables is not one this library can read";
	why_hint = NULL;
	return NULL;
}

const char *
sift_dsm_code_id(void)
{
#ifdef SIFT_TESTING
	if (sift_dsm_test_build[0])
		return sift_dsm_test_build;
#endif
	return SIFT_CODE_ID;
}

static DirEnt *
dir_find(Dir *d, const char *name, const char *build, Size size)
{
	const int	n = (int) sift_limit(shared_tables, DIR_ENTRIES);

	for (int i = 0; i < n; i++)
	{
		DirEnt	   *e = &d->ent[i];

		if (e->handle != DSM_HANDLE_INVALID && (size == 0 || e->size == size) && strcmp(e->name, name) == 0 && strcmp(e->build, build) == 0)
			return e;
	}
	return NULL;
}

/* What the pool holds for a table that no backend maps: an arena says what it charged (no backend grows or cuts it, none maps it) */
static Size
entry_charge(const DirEnt *e)
{
	ResourceOwner saved = CurrentResourceOwner;
	dsm_segment *seg;
	Size		charged;

	if (!sift_shm_fixed_arena(e->name))
		return e->size;
	CurrentResourceOwner = NULL;
	seg = dsm_attach(e->handle);
	CurrentResourceOwner = saved;
	SIFT_INVARIANT(seg != NULL, "sift: the pinned shared table %s is gone", e->name);
	charged = pg_atomic_read_u64(&((SiftShmArena *) dsm_segment_address(seg))->charged);
	dsm_detach(seg);
	return charged;
}

static void
sub_fixed_entry(const DirEnt *e, const char *build, uint64 deferred[SIFT_SHM_NPOOL])
{
	if (strcmp(e->build, build) == 0)
	{
		SiftShmPoolId pool = sift_shm_fixed_pool(e->name);
		Size		charged = pool < SIFT_SHM_NPOOL ? entry_charge(e) : 0;

		if (pool < SIFT_SHM_NPOOL && !sift_shm_release_locked(pool, charged) && deferred != NULL)
			deferred[pool] += charged;
	}
}

static void
apply_fixed_deferred(const char *name, const uint64 deferred[SIFT_SHM_NPOOL])
{
	if (strncmp(name, "sift_shm_ledger", 15) == 0)
		return;
	for (int p = 0; p < SIFT_SHM_NPOOL; p++)
		if (deferred[p] > 0)
			sift_shm_release_shared((SiftShmPoolId) p, deferred[p]);
}

static dsa_area *
attach_warm_area(dsm_handle handle)
{
	dsm_segment *seg = dsm_attach(handle);
	dsa_handle	area_handle = *(dsa_handle *) TYPEALIGN(PG_CACHE_LINE_SIZE, dsm_segment_address(seg));

	dsm_detach(seg);
	return area_handle == DSA_HANDLE_INVALID ? NULL : dsa_attach(area_handle);
}

/* Release an idle build's warm caches with the ledger that charges for them. */
static void
reap_warm_build(Dir *d, const char *build)
{
	DirEnt	   *warm[DIR_ENTRIES];
	dsa_area   *volatile areas[lengthof(warm)] = {NULL};
	int			n = 0;
	uint32		holdoff = InterruptHoldoffCount;

	for (int i = 0; i < lengthof(warm); i++)
	{
		DirEnt	   *e = &d->ent[i];
		uint32		users = pg_atomic_read_u32(&e->users);

		if (e->handle == DSM_HANDLE_INVALID || strcmp(e->build, build) != 0)
			continue;
		if ((users & ~DIR_WARM_BITS) != 0)
			return;
		if (users != 0)
			warm[n++] = e;
	}
	PG_TRY();
	{
		for (int i = 0; i < n; i++)
			if (pg_atomic_read_u32(&warm[i]->users) == DIR_WARM_DSA)
				areas[i] = attach_warm_area(warm[i]->handle);
		for (int i = 0; i < n; i++)
		{
			if (areas[i] != NULL)
				dsa_unpin(areas[i]);
			dsm_unpin_segment(warm[i]->handle);
			warm[i]->handle = DSM_HANDLE_INVALID;
			pg_atomic_write_u32(&warm[i]->users, 0);
		}
	}
	PG_FINALLY();
	{
		InterruptHoldoffCount = holdoff;
		for (int i = 0; i < n; i++)
			if (areas[i] != NULL)
				dsa_detach(areas[i]);
	}
	PG_END_TRY();
}

/* Gives back the tables that no backend maps and that this request makes stale: the ones of another library, and the ones of the name at another size (sift.shared_cache_kb changed) */
static void
dir_reap(Dir *d, const char *name, const char *build, Size size, uint64 deferred[SIFT_SHM_NPOOL])
{
	for (int i = 0; i < DIR_ENTRIES; i++)
	{
		DirEnt	   *e = &d->ent[i];

		uint32		users = pg_atomic_read_u32(&e->users);
		bool		stale_build = strcmp(e->build, build) != 0;

		if (e->handle == DSM_HANDLE_INVALID || (users & ~DIR_WARM_BITS) != 0)
			continue;
		if (users != 0)
		{
			if (stale_build)
				reap_warm_build(d, e->build);
			continue;
		}
		if (!stale_build && (strcmp(e->name, name) != 0 || e->size == size))
			continue;
		sub_fixed_entry(e, build, deferred);
		dsm_unpin_segment(e->handle);
		e->handle = DSM_HANDLE_INVALID;
	}
}

/* A free entry, else an unmapped table is given back; NULL when all are mapped */
static DirEnt *
dir_claim(Dir *d, const char *build, uint64 deferred[SIFT_SHM_NPOOL])
{
	DirEnt	   *free = NULL;
	DirEnt	   *idle = NULL;
	const int	n = (int) sift_limit(shared_tables, DIR_ENTRIES);

	for (int i = 0; i < n; i++)
	{
		DirEnt	   *e = &d->ent[i];

		if (free == NULL && e->handle == DSM_HANDLE_INVALID)
			free = e;
		if (idle == NULL && e->handle != DSM_HANDLE_INVALID && pg_atomic_read_u32(&e->users) == 0)
			idle = e;
	}
	if (free == NULL && idle != NULL)
	{
		sub_fixed_entry(idle, build, deferred);
		dsm_unpin_segment(idle->handle);
		idle->handle = DSM_HANDLE_INVALID;
		free = idle;
	}
	return free;
}

static void
release_users(dsm_segment *seg, Datum users)
{
	pg_atomic_fetch_sub_u32((pg_atomic_uint32 *) DatumGetPointer(users), 1);
}

static DirEnt *last_held;		/* the table this backend mapped last (sift._test_leak('shared')) */

/* The segments of a backend are detached last to first, so the directory is still mapped when the count of a table goes down */
static void
hold(dsm_segment *seg, DirEnt *e)
{
	on_dsm_detach(seg, release_users, PointerGetDatum(&e->users));
	dsm_pin_mapping(seg);
	pg_atomic_fetch_add_u32(&e->users, 1);
}

static dsm_segment *
map_entry(DirEnt *e)
{
	dsm_segment *seg = dsm_find_mapping(e->handle);

	if (seg == NULL)
	{
		/* hold() pins the mapping for the session; detach from CurrentResourceOwner so mapping during abort/exit release cannot hit ResourceOwnerEnlarge(). */
		ResourceOwner saved = CurrentResourceOwner;
		uint32		holdoff = InterruptHoldoffCount;

		CurrentResourceOwner = NULL;
		PG_TRY();
		{
			seg = dsm_attach(e->handle);
			SIFT_INVARIANT(seg != NULL, "sift: the pinned shared table %s is gone", e->name);
			hold(seg, e);
		}
		PG_CATCH();
		{
			dsm_segment *partial = dsm_find_mapping(e->handle);

			InterruptHoldoffCount = holdoff;
			CurrentResourceOwner = saved;
			if (partial != NULL)
				dsm_detach(partial);
			PG_RE_THROW();
		}
		PG_END_TRY();
		CurrentResourceOwner = saved;
		last_held = e;
	}
	return seg;
}

static dsm_segment *
create_entry(DirEnt *e, const char *name, const char *build, Size size, SiftDsmInit init, uint32 retention)
{
	dsm_segment *seg = create_segment(name, size);
	uint32		holdoff = InterruptHoldoffCount;

	if (seg == NULL)
		return NULL;
	PG_TRY();
	{
		SIFT_DSM_INIT_CALL(init, dsm_segment_address(seg));
		hold(seg, e);
		dsm_pin_segment(seg);
	}
	PG_CATCH();
	{
		InterruptHoldoffCount = holdoff;
		dsm_detach(seg);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (retention != 0)
		pg_atomic_fetch_or_u32(&e->users, retention);
	strlcpy(e->name, name, sizeof(e->name));
	strlcpy(e->build, build, sizeof(e->build));
	e->size = size;
	e->handle = dsm_segment_handle(seg);
	last_held = e;
	return seg;
}

static void *
dsm_try_once(const char *name, Size size, Size region, SiftDsmInit init, bool first_size, uint32 retention, SiftShmPressure *pressure)
{
	Dir		   *d = dir_get();
	const char *build = sift_dsm_code_id();
	SiftShmPoolId fixed_pool = sift_shm_fixed_pool(name);
	Size		charge = sift_shm_arena_resident(region, size);
	uint64		deferred[SIFT_SHM_NPOOL] = {0};
	MemoryContext cx;
	dsm_segment *volatile seg = NULL;
	volatile bool charged = false;
	DirEnt	   *e;
	uint32		holdoff;
	bool		exclusive;

	if (pressure != NULL)
		pressure->bytes = 0;
	if (d == NULL)
		return NULL;
	SIFT_INVARIANT(strlen(name) < sizeof(e->name) && strlen(build) < sizeof(e->build), "sift: the name or the build of the shared table %s is too long", name);
	if (fixed_pool < SIFT_SHM_NPOOL)
		sift_shm_budget_prepare();
	LWLockAcquire(AddinShmemInitLock, LW_SHARED);
	e = dir_find(d, name, build, first_size ? 0 : size);
	exclusive = e == NULL || dsm_find_mapping(e->handle) == NULL;
	if (exclusive)
	{
		LWLockRelease(AddinShmemInitLock);
		LWLockAcquire(AddinShmemInitLock, LW_EXCLUSIVE);
		e = dir_find(d, name, build, first_size ? 0 : size);
	}
	holdoff = InterruptHoldoffCount;
	cx = MemoryContextSwitchTo(TopMemoryContext);
	PG_TRY();
	{
		if (e != NULL)
		{
			seg = map_entry(e);
			if (exclusive)
				dir_reap(d, name, build, e->size, deferred);
		}
		else
		{
			dir_reap(d, name, build, size, deferred);
			e = dir_claim(d, build, deferred);
			if (e == NULL)
			{
				why = "the directory of the shared tables is full";
				why_hint = "Every table is mapped by a backend; the tables are given back when their sessions end.";
			}
			else if (fixed_pool == SIFT_SHM_NPOOL || (charged = sift_shm_reserve_locked(fixed_pool, charge, pressure)))
				seg = create_entry(e, name, build, size, init, retention);
			else
			{
				why = "the shared memory pool has insufficient budget for the table";
				why_hint = "Increase sift.shared_cache_kb to give the pool more room.";
			}
		}
	}
	PG_FINALLY();
	{
		if (charged && seg == NULL)
			sift_shm_release_locked(fixed_pool, charge);
		MemoryContextSwitchTo(cx);
		InterruptHoldoffCount = holdoff;
		LWLockRelease(AddinShmemInitLock);
	}
	PG_END_TRY();
	apply_fixed_deferred(name, deferred);
	return seg != NULL ? dsm_segment_address(seg) : NULL;
}

static void *
dsm_try(const char *name, Size size, Size region, SiftDsmInit init, bool first_size, uint32 retention)
{
	SiftShmPressure pressure;

	do
	{
		void	   *ptr = dsm_try_once(name, size, region, init, first_size, retention, &pressure);

		if (pressure.bytes == 0)
			return ptr;
	} while (sift_shm_evict(pressure.pool, pressure.bytes) > 0);
	return dsm_try_once(name, size, region, init, first_size, retention, NULL);
}

void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	return dsm_try(name, size, size, init, false, 0);
}

void *
sift_dsm_try_warm(const char *name, Size size, SiftDsmInit init, bool area)
{
	return dsm_try(name, size, size, init, false, area ? DIR_WARM_DSA : DIR_WARM_LEDGER);
}

void *
sift_dsm_join(const char *name, Size size, SiftDsmInit init)
{
	void	   *p = sift_dsm_try(name, size, init);

	if (p == NULL)
		ereport(ERROR, (errcode(ERRCODE_CONFIGURATION_LIMIT_EXCEEDED), errmsg("sift: %s", why), why_hint ? errhint("%s", why_hint) : 0));
	return p;
}

/* This backend lets go of a table it maps; the backend that lets go last gives the segment back to the system (the directory entry is free, nothing maps it) */
void
sift_dsm_unmap(const char *name, Size size)
{
	Dir		   *d = dir_get();
	const char *build = sift_dsm_code_id();
	uint64		deferred[SIFT_SHM_NPOOL] = {0};
	DirEnt	   *e;
	dsm_segment *seg;

	if (d == NULL)
		return;
	if (sift_shm_fixed_pool(name) < SIFT_SHM_NPOOL)
		sift_shm_budget_prepare();
	LWLockAcquire(AddinShmemInitLock, LW_EXCLUSIVE);
	if ((e = dir_find(d, name, build, size)) != NULL && (seg = dsm_find_mapping(e->handle)) != NULL)
	{
		dsm_detach(seg);
		if (pg_atomic_read_u32(&e->users) == 0)
		{
			sub_fixed_entry(e, build, deferred);
			dsm_unpin_segment(e->handle);
			e->handle = DSM_HANDLE_INVALID;
		}
	}
	LWLockRelease(AddinShmemInitLock);
	apply_fixed_deferred(name, deferred);
}

/* A table of this library that exists, mapped in this backend and held like the ones it asks for; NULL where there is none (nothing is made) */
void *
sift_dsm_find_build(const char *name, const char *build, Size *size)
{
	Dir		   *d = dir_get();
	DirEnt	   *e = NULL;
	dsm_segment *seg = NULL;
	MemoryContext cx;
	uint32		holdoff;

	if (d == NULL)
		return NULL;
	LWLockAcquire(AddinShmemInitLock, LW_SHARED);
	holdoff = InterruptHoldoffCount;
	cx = MemoryContextSwitchTo(TopMemoryContext);
	PG_TRY();
	{
		for (int i = 0; i < DIR_ENTRIES && e == NULL; i++)
			if (d->ent[i].handle != DSM_HANDLE_INVALID && strcmp(d->ent[i].name, name) == 0 && strcmp(d->ent[i].build, build) == 0)
				e = &d->ent[i];
		if (e != NULL)
		{
			seg = map_entry(e);
			if (size != NULL)
				*size = e->size;
		}
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(cx);
		InterruptHoldoffCount = holdoff;
		LWLockRelease(AddinShmemInitLock);
	}
	PG_END_TRY();
	return seg ? dsm_segment_address(seg) : NULL;
}

void *
sift_dsm_find(const char *name, Size *size)
{
	return sift_dsm_find_build(name, sift_dsm_code_id(), size);
}

/* Dynamic DSA mapped-byte side-table (outside Dir so DirEnt binary layout stays frozen forever). */
#define DSM_DYN_MAX 8

typedef struct DsmDynBytes
{
	char		name[SIFT_DSM_NAME_LEN];
	pg_atomic_uint64 bytes;
} DsmDynBytes;

static DsmDynBytes *
dsm_dyn_table(void)
{
	static DsmDynBytes *dyn;
	static bool tried;
	bool		found;

	if (!tried)
	{
		tried = true;
		LWLockAcquire(AddinShmemInitLock, LW_EXCLUSIVE);
		dyn = shmem_try_locked("pg_sift_dsm_dyn_bytes", sizeof(DsmDynBytes) * DSM_DYN_MAX, &found);
		if (dyn != NULL && !found)
		{
			memset(dyn, 0, sizeof(DsmDynBytes) * DSM_DYN_MAX);
			for (int i = 0; i < DSM_DYN_MAX; i++)
				pg_atomic_init_u64(&dyn[i].bytes, 0);
		}
		LWLockRelease(AddinShmemInitLock);
	}
	return dyn;
}

void
sift_dsm_note_mapped_bytes(const char *name, uint64 bytes)
{
	DsmDynBytes *dyn = dsm_dyn_table();

	if (dyn == NULL || name == NULL || name[0] == '\0')
		return;
	for (int i = 0; i < DSM_DYN_MAX; i++)
	{
		if (dyn[i].name[0] != '\0' && strcmp(dyn[i].name, name) == 0)
		{
			pg_atomic_write_u64(&dyn[i].bytes, bytes);
			return;
		}
	}
	LWLockAcquire(AddinShmemInitLock, LW_EXCLUSIVE);
	for (int i = 0; i < DSM_DYN_MAX; i++)
	{
		if (dyn[i].name[0] == '\0' || strcmp(dyn[i].name, name) == 0)
		{
			strlcpy(dyn[i].name, name, sizeof(dyn[i].name));
			pg_atomic_write_u64(&dyn[i].bytes, bytes);
			break;
		}
	}
	LWLockRelease(AddinShmemInitLock);
}

static uint64
dsm_dyn_lookup(const char *raw_name)
{
	DsmDynBytes *dyn = dsm_dyn_table();

	if (dyn == NULL)
		return 0;
	for (int i = 0; i < DSM_DYN_MAX; i++)
		if (dyn[i].name[0] != '\0' && strncmp(raw_name, dyn[i].name, strlen(dyn[i].name)) == 0)
			return pg_atomic_read_u64(&dyn[i].bytes);
	return 0;
}

/* The name and size of entry i of the tables of this library (false past the last, an empty name for an entry that is free or another library's) */
bool
sift_dsm_list(int i, char name[SIFT_DSM_NAME_LEN], uint64 *size)
{
	Dir		   *d = dir_get();
	const DirEnt *e;

	if (d == NULL || i >= DIR_ENTRIES)
		return false;
	e = &d->ent[i];
	LWLockAcquire(AddinShmemInitLock, LW_SHARED);
	if (e->handle != DSM_HANDLE_INVALID && strcmp(e->build, sift_dsm_code_id()) == 0)
	{
		uint64		dyn_bytes;

		strlcpy(name, e->name, SIFT_DSM_NAME_LEN);
		*size = e->size;
		LWLockRelease(AddinShmemInitLock);
		dyn_bytes = dsm_dyn_lookup(name);
		if (dyn_bytes > *size)
			*size = dyn_bytes;
		return true;
	}
	else
		name[0] = '\0';
	LWLockRelease(AddinShmemInitLock);
	return true;
}

#ifdef SIFT_TESTING
char		sift_dsm_test_build[SIFT_DSM_CODE_ID_BYTES];
SiftDsmDeferred sift_dsm_deferred[SIFT_DSM_DEFERRED_MAX];

bool
sift_dsm_entry(int i, bool others_only, const char **name, const char **build, uint64 *size, dsm_handle *handle, uint32 *users)
{
	DirEnt	   *e;

	Dir		   *d = dir_segment();

	if (d == NULL || i >= DIR_ENTRIES)
		return false;
	e = &d->ent[i];
	*name = e->name;
	*build = e->build;
	*size = e->size;
	*handle = e->handle;
	*users = pg_atomic_read_u32(&e->users) & ~DIR_WARM_BITS;
	if (others_only && *handle != DSM_HANDLE_INVALID && dsm_find_mapping(*handle) != NULL)
		(*users)--;
	return true;
}

/* sift._test_leak('shared'): the table this backend mapped last counts one more backend that maps it, and none will give it back */
void
sift_dsm_test_leak_user(void)
{
	if (last_held == NULL)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("no shared table to leak a user of"), errhint("Call sift._test_dsm_join first.")));
	pg_atomic_fetch_add_u32(&last_held->users, 1);
}

/* sift._test_dsm_magic(magic): the magic of the directory, set to magic (a directory another library made); the one it had */
uint32
sift_dsm_test_magic(uint32 magic)
{
	Dir		   *d = dir_segment();
	uint32		was;

	SIFT_INVARIANT(d != NULL, "sift: the directory of the shared tables cannot be made: %s", why);
	was = d->magic;
	d->magic = magic;
	return was;
}

void
sift_dsm_test_register(const char *name, Size size, SiftDsmInit init)
{
	bool		found;

	sift_get_named_dsm_segment(name, size, init, &found);
}

/* The tables this backend went without because a statement was writing (sift._test_dsm_deferred): the test that a write statement reached an attach point */
static void
deferred_note(const char *name)
{
	for (int i = 0; i < SIFT_DSM_DEFERRED_MAX; i++)
		if (sift_dsm_deferred[i].n == 0 || strcmp(sift_dsm_deferred[i].name, name) == 0)
		{
			strlcpy(sift_dsm_deferred[i].name, name, sizeof(sift_dsm_deferred[i].name));
			sift_dsm_deferred[i].n++;
			return;
		}
}
#endif

/* The backend goes without the table for good; the first backend of the postmaster that has this reason for the table says why in the log (sift.shared_memory() has it for the rest) */
static void
shortage(bool *failed, const char *name, const char *what, const char *guc, const char *message, const char *hint)
{
	char		reason[200];

	*failed = true;
	strlcpy(reason, message, sizeof(reason));
	if (!sift_shm_first(name, reason))
		return;
	ereport(LOG,
			(errmsg("sift: %s are not shared with other backends: %s", what, reason),
			 hint ? errhint("%s", hint)
			 : guc ? errhint("Make room for dynamic shared memory (dynamic_shared_memory_type, the size of /dev/shm), or set %s to 0.", guc)
			 : errhint("Make room for dynamic shared memory (dynamic_shared_memory_type, the size of /dev/shm).")));
}

typedef struct DsmAttachCtx
{
	const char *name;
	Size		size;
	Size		region;
	SiftDsmInit init;
	const char *what;
	bool		test_fail;
	bool		first_size;
	void	   *s;
} DsmAttachCtx;

static void
dsm_attach_cb(void *arg)
{
	DsmAttachCtx *ctx = arg;

	if (ctx->test_fail)
		ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("sift: test: the table of %s fails", ctx->what)));
	if ((ctx->s = dsm_try(ctx->name, ctx->size, ctx->region, ctx->init, ctx->first_size, 0)) == NULL)
		ereport(ERROR, (errcode(ERRCODE_CONFIGURATION_LIMIT_EXCEEDED), errmsg("sift: %s", why), why_hint ? errhint("%s", why_hint) : 0));
}

static void *
dsm_attach_table(const char *name, Size size, Size region, SiftDsmInit init, bool *failed, const char *what, const char *guc, bool test_fail, bool first_size)
{
	DsmAttachCtx ctx = {.name = name,.size = size,.region = region,.init = init,.what = what,.test_fail = test_fail,.first_size = first_size};
	ErrorData  *e;

	/* a subtransaction cannot start where there is no transaction or a parallel operation: sift_dsm_try catches the shortage itself, and the backend goes without the table for good, as after a failure below */
	if (!IsTransactionState() || IsInParallelMode())
	{
		if ((ctx.s = dsm_try(name, size, region, init, first_size, 0)) == NULL)
			shortage(failed, name, what, guc, why, why_hint);
		return ctx.s;
	}
	/* and one must not start under a write (sift_col_writing): its commit advances the command id under the statement; the next statement of the backend tries again */
	if (sift_col_writing())
	{
#ifdef SIFT_TESTING
		deferred_note(name);
#endif
		return NULL;
	}
	e = sift_run_in_subxact(dsm_attach_cb, &ctx, NULL, NULL, 0);
	if (e != NULL)
	{
		shortage(failed, name, what, guc, e->message, e->hint);
		FreeErrorData(e);
		return NULL;
	}
	return ctx.s;
}

void *
sift_dsm_attach(const char *name, Size size, SiftDsmInit init, bool *failed, const char *what, const char *guc, bool test_fail)
{
	return dsm_attach_table(name, size, size, init, failed, what, guc, test_fail, false);
}

void *
sift_dsm_attach_arena(const char *name, Size size, Size region, SiftDsmInit init, bool *failed, const char *what, const char *guc, bool test_fail)
{
	return dsm_attach_table(name, size, region, init, failed, what, guc, test_fail, false);
}

void *
sift_dsm_attach_first(const char *name, Size size, SiftDsmInit init, bool *failed, const char *what, const char *guc, bool test_fail)
{
	return dsm_attach_table(name, size, size, init, failed, what, guc, test_fail, true);
}
