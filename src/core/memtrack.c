/*
 * core/memtrack.c - the trackers of the memory a path holds (core/memtrack.h).
 *
 * The test telemetry of the trackers (high-water marks, census of the contexts) is core/memtrack_test.c.
 */
#include "postgres.h"
#include "core/maint/options.h"
#include "core/worker.h"
#include "core/bounds.h"

#include "executor/nodeHash.h"
#include "miscadmin.h"
#include "postmaster/autovacuum.h"
#include "utils/memutils.h"
#include "utils/timestamp.h"

#ifdef __linux__
#include <fcntl.h>
#include <unistd.h>
#endif

#ifdef __GLIBC__
#include <malloc.h>
#if __GLIBC_PREREQ(2, 33)
#define SIFT_HAVE_MALLINFO2 1
#endif
#endif

#include "core/memtrack.h"
#include "core/par/budget.h"
#include "core/dispatch.h"
#include "core/shm/budget.h"

#define SIFT_MEM_ADMIT_STEP	((Size) 64 * 1024)

/* MEM[MEM-IDLE-14]: glibc malloc_trim thresholds (1 MB peak / 2 MB accum release-to-OS) */
#define TRIM_PEAK_BYTES		((Size) 1024 * 1024)
#define TRIM_ACCUM_BYTES	((Size) 2 * 1024 * 1024)

static Size trim_accum;
static Size idle_freed;
static TimestampTz idle_trim_at;

void
sift_mem_note_freed(Size freed)
{
	idle_freed += freed;
	if (idle_freed >= TRIM_ACCUM_BYTES)
		sift_xact_touch();
}

bool
sift_mem_idle_trim_due(void)
{
	TimestampTz now;
	if (idle_freed < TRIM_ACCUM_BYTES)
		return false;
	now = GetCurrentTimestamp();
	if (idle_trim_at == 0)
		idle_trim_at = now;
	if (now - idle_trim_at < 15 * USECS_PER_SEC)
		return false;
	idle_trim_at = now;
	idle_freed = 0;
	return true;
}

static bool
maint_is_autovacuum(void)
{
	return AmAutoVacuumWorkerProcess() && autovacuum_work_mem != -1;
}

static int	maint_slice_kb;

int
sift_maint_set_slice_kb(int kb)
{
	int			previous = maint_slice_kb;

	maint_slice_kb = kb;
	return previous;
}

int
sift_mem_maint_kb(void)
{
	if (maint_slice_kb > 0)
		return maint_slice_kb;
	if (sift_maintenance_work_mem > 0 && sift_worker_paced())
		return sift_maintenance_work_mem;
	return maint_is_autovacuum() ? autovacuum_work_mem : maintenance_work_mem;
}

Size
sift_mem_raw_bytes(SiftBudgetClass cls)
{
	switch (cls)
	{
		case SIFT_BUDGET_WORK_MEM:
			return (Size) work_mem * 1024;
		case SIFT_BUDGET_HASH_MEM:
			return get_hash_memory_limit();
		case SIFT_BUDGET_MAINT_MEM:
			return (Size) sift_mem_maint_kb() * 1024;
	}
	pg_unreachable();
}

static Size
share(Size raw, int participants, int operators)
{
	return raw / Max(participants, 1) / Max(operators, 1);
}

Size
sift_mem_par_budget(SiftBudgetClass cls, int nparticipants, int noperators)
{
	const Size	raw = sift_mem_raw_bytes(cls);

	return Max(share(raw, nparticipants, noperators), Min(raw, (Size) SIFT_MEM_EXACT_BLOCK));
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	const Size	raw = sift_mem_raw_bytes(cls);
	const Size	floor = cls == SIFT_BUDGET_MAINT_MEM ? SIFT_MEM_MIN_MAINT_BYTES : SIFT_MEM_MIN_QUERY_BYTES;

	return Max(share(raw, nparticipants, noperators), Min(raw, floor));
}

void
sift_mem_init_slice(SiftMemTracker *t, const char *name, MemoryContext cx, bool owns_cx, SiftBudgetClass cls, Size budget)
{
	*t = (SiftMemTracker) {
		.name = name, .root_cx = cx, .cls = cls, .budget = budget,
		.soft_limit = budget / 100 * SIFT_MEM_SOFT_PCT, .hard_limit = budget / 100 * SIFT_MEM_HARD_PCT,
		.sample_mask = 255, .owns_cx = owns_cx
	};
	sift_memtrack_begin(t);
}

void
sift_mem_init(SiftMemTracker *t, const char *name, MemoryContext parent_cx, bool create_child,
			  SiftBudgetClass cls, int nparticipants, int noperators)
{
	const Size	budget = share(sift_mem_raw_bytes(cls), nparticipants, noperators);
	MemoryContext cx = parent_cx;
	const bool	charge = create_child && sift_max_server_memory_usage > 0;

	if (create_child && budget < SIFT_MEM_EXACT_BLOCK)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("%s cannot fit its memory context in %zu bytes", name, budget),
						errdetail("The first block needs %zu bytes.", (Size) SIFT_MEM_EXACT_BLOCK)));
	if (charge && !sift_shm_mem_admit(SIFT_MEM_EXACT_BLOCK))
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY),
						errmsg("%s cannot start within sift.max_server_memory_usage (%d kB)", name, sift_max_server_memory_usage)));
	if (create_child)
		cx = sift_mem_allocset_exact_create(parent_cx, name);
	sift_mem_init_slice(t, name, cx, create_child, cls, budget);
	if (charge)
		t->admitted_bytes = SIFT_MEM_EXACT_BLOCK;
}

void
sift_mem_init_sub(SiftMemTracker *t, const char *name, MemoryContext cx, bool owns_cx, Size slice_bytes)
{
	sift_mem_init_slice(t, name, cx, owns_cx, SIFT_BUDGET_MAINT_MEM, slice_bytes);
}

static void
release_grant(void *arg)
{
	sift_phase_visit(sift_resource_id(core_memory_grant, release_grant_visits, count));
	SiftMemGrant *grant = arg;

	sift_shm_mem_release(grant->held);
	grant->held = 0;
}

void
sift_mem_commit(SiftMemGrant *grant, MemoryContext cx, Size bytes)
{
	if (sift_max_server_memory_usage == 0)
		return;
	if (grant->cleanup.func == NULL)
	{
		grant->cleanup = (MemoryContextCallback) {.func = release_grant, .arg = grant};
		MemoryContextRegisterResetCallback(cx, &grant->cleanup);
	}
	if (bytes < grant->held)
		sift_shm_mem_release(grant->held - bytes);
	else if (!sift_shm_mem_admit(bytes - grant->held))
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY),
						errmsg("cannot reserve %zu bytes within sift.max_server_memory_usage (%d kB)",
							   bytes, sift_max_server_memory_usage)));
	grant->held = bytes;
}

static void
mem_sync_admit(SiftMemTracker *t, Size used)
{
	if (sift_max_server_memory_usage <= 0 || t->parent != NULL)
		return;
	if (used >= t->admitted_bytes + SIFT_MEM_ADMIT_STEP)
	{
		Size		delta = used - t->admitted_bytes;

		if (sift_shm_mem_admit(delta))
		{
			t->admitted_bytes += delta;
			t->admit_denied = false;
		}
		else
			t->admit_denied = true;
	}
	else if (t->admitted_bytes >= used + SIFT_MEM_ADMIT_STEP)
	{
		Size		delta = t->admitted_bytes - used;

		sift_shm_mem_release(delta);
		t->admitted_bytes -= delta;
		t->admit_denied = false;
	}
}

Size
sift_mem_used(SiftMemTracker *t)
{
	Size		used = MemoryContextMemAllocated(t->root_cx, true);

	used = used > t->base ? used - t->base : 0;
	t->checks++;
	t->last_used = used;
	t->peak_bytes = Max(t->peak_bytes, used);
	mem_sync_admit(t, used);
	sift_memtrack_note(t, used);
	return used;
}

SiftMemPressure
sift_mem_shared_pressure(const SiftMemTracker *t)
{
	if (t->admit_denied)
		return SIFT_MEM_HARD;
	if (sift_max_server_memory_usage > 0)
	{
		SiftMemAdmitState st = sift_shm_mem_pressure(0);

		if (st == SIFT_ADMIT_DENY)
			return SIFT_MEM_HARD;
		if (st == SIFT_ADMIT_SPILL)
			return SIFT_MEM_SOFT;
	}
	return SIFT_MEM_OK;
}

SiftMemPressure
sift_mem_pressure(SiftMemTracker *t, bool exact)
{
	Size		used = exact || (t->sample_cnt++ & t->sample_mask) == 0 ? sift_mem_used(t) : t->last_used;
	SiftMemPressure local = used >= t->hard_limit ? SIFT_MEM_HARD : used >= t->soft_limit ? SIFT_MEM_SOFT : SIFT_MEM_OK;

	return Max(local, sift_mem_shared_pressure(t));
}

static bool
server_denies(Size extra)
{
	return sift_max_server_memory_usage > 0 && sift_shm_mem_pressure(extra) == SIFT_ADMIT_DENY;
}

bool
sift_mem_would_exceed(SiftMemTracker *t, Size extra)
{
	return !sift_mem_fits(t->hard_limit, sift_mem_used(t), extra) || server_denies(extra);
}

int
sift_mem_sort_kb(int want_kb)
{
	return server_denies((Size) want_kb * 1024) ? SIFT_MEM_MIN_SORT_KB : Max(want_kb, SIFT_MEM_MIN_SORT_KB);
}

void *
sift_mem_alloc(SiftMemTracker *t, MemoryContext cx, Size bytes)
{
	Size		credit = 0;
	void	   *ptr;

	if (!t->owns_cx)
	{
		if (bytes > MaxAllocSize || bytes > t->budget)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("%s needs an allocation of %zu bytes, more than its memory budget of %zu bytes", t->name, bytes, t->budget),
							errhint("Raise %s.", t->cls != SIFT_BUDGET_MAINT_MEM ? "work_mem" : maint_is_autovacuum() ? "autovacuum_work_mem" : "maintenance_work_mem")));
		if (sift_max_server_memory_usage > 0 && bytes >= SIFT_MEM_ADMIT_STEP)
		{
			if (!sift_shm_mem_admit(bytes))
				ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY),
								errmsg("%s needs %zu bytes, exceeding sift.max_server_memory_usage (%d kB)",
									   t->name, bytes, sift_max_server_memory_usage),
								errhint("Raise sift.max_server_memory_usage or reduce concurrent query memory.")));
			credit = bytes;
		}
	}
	else
	{
		/* The exact AllocSet uses fixed blocks up to 256 bytes per chunk. Larger
		 * requests own a block, including its header, chunk header and alignment. */
		const Size	growth = bytes > MaxAllocSize ? SIZE_MAX : Max(SIFT_MEM_EXACT_BLOCK, MAXALIGN(bytes) + 128);
		const Size	held = MemoryContextMemAllocated(t->root_cx, true);

		Assert(cx == t->root_cx);
		if (!sift_mem_fits(t->budget, held, growth))
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("%s cannot grow by %zu bytes with %zu of %zu bytes held", t->name, bytes, held, t->budget),
							errhint("Raise %s.", t->cls != SIFT_BUDGET_MAINT_MEM ? "work_mem" : maint_is_autovacuum() ? "autovacuum_work_mem" : "maintenance_work_mem")));
		if (sift_max_server_memory_usage > 0 && held + growth > t->admitted_bytes)
		{
			credit = held + growth - t->admitted_bytes;
			if (!sift_shm_mem_admit(credit))
				ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY),
								errmsg("%s exceeds sift.max_server_memory_usage (%d kB)", t->name, sift_max_server_memory_usage)));
		}
	}
	ptr = MemoryContextAllocExtended(cx, bytes, MCXT_ALLOC_NO_OOM);
	if (ptr == NULL)
	{
		sift_shm_mem_release(credit);
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory")));
	}
	t->admitted_bytes += credit;
	if (t->owns_cx && t->admitted_bytes > 0)
	{
		const Size	used = MemoryContextMemAllocated(t->root_cx, true);

		if (used <= t->admitted_bytes)
		{
			sift_shm_mem_release(t->admitted_bytes - used);
			t->admitted_bytes = used;
		}
	}
	return ptr;
}

void
sift_mem_rebase(SiftMemTracker *t)
{
	t->base = MemoryContextMemAllocated(t->root_cx, true);
}

void
sift_mem_end(SiftMemTracker *t)
{
	Size		freed = 0;

	t->admit_denied = false;
	if (t->owns_cx && t->root_cx != NULL)
	{
		freed = MemoryContextMemAllocated(t->root_cx, true);
		MemoryContextDelete(t->root_cx);
	}
	if (t->admitted_bytes > 0)
	{
		sift_shm_mem_release(t->admitted_bytes);
		t->admitted_bytes = 0;
	}
	t->root_cx = NULL;
	sift_mem_note_freed(freed);
	sift_mem_release_os(freed);
}

/* MEM[MEM-CORE-03]: bounded AllocSet factory (8 KB init / 256 KB max block; SIFT_MEM_MAX_BLOCK) */
MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, SIFT_MEM_INIT_BLOCK, SIFT_MEM_INIT_BLOCK, SIFT_MEM_MAX_BLOCK);
}

MemoryContext
sift_mem_allocset_exact_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, 0, SIFT_MEM_EXACT_BLOCK, SIFT_MEM_EXACT_BLOCK);
}

MemoryContext
sift_mem_generation_create(MemoryContext parent, const char *name)
{
	return GenerationContextCreate(parent, name, SIFT_MEM_INIT_BLOCK, SIFT_MEM_GEN_BLOCK, SIFT_MEM_MAX_BLOCK);
}

void
sift_mem_trim_os(void)
{
#ifdef __GLIBC__
	malloc_trim(0);
#endif
	trim_accum = 0;
}

void
sift_mem_trim_if_free(Size min_free_bytes)
{
#ifdef SIFT_HAVE_MALLINFO2
	if (mallinfo2().fordblks >= min_free_bytes)
		sift_mem_trim_os();
#endif
}

void
sift_mem_reset_release(MemoryContext cx)
{
	Size		freed = MemoryContextMemAllocated(cx, true);

	MemoryContextReset(cx);
	sift_mem_release_os(freed);
}

void
sift_mem_delete_release(MemoryContext cx)
{
	Size		freed = MemoryContextMemAllocated(cx, true);

	MemoryContextDelete(cx);
	sift_mem_release_os(freed);
}

void
sift_mem_release_os(Size freed_bytes)
{
	Size		maint_bytes = (Size) sift_mem_maint_kb() * 1024;
	Size		peak_thresh = maint_bytes <= ((Size) 4 << 20)
		? (Size) 256 * 1024
		: Max(TRIM_PEAK_BYTES, Min((Size) 16 * 1024 * 1024, maint_bytes / 16));
	Size		accum_thresh = maint_bytes <= ((Size) 4 << 20)
		? peak_thresh * 2
		: Max(TRIM_ACCUM_BYTES, peak_thresh * 2);

	if (freed_bytes == 0)
		return;
	trim_accum += freed_bytes;
	if (freed_bytes >= peak_thresh || trim_accum >= accum_thresh)
	{
#ifdef SIFT_HAVE_MALLINFO2
		if (maint_bytes <= ((Size) 4 << 20) || mallinfo2().fordblks >= TRIM_PEAK_BYTES)
			sift_mem_trim_os();
		else
			trim_accum = 0;
#else
		sift_mem_trim_os();
#endif
	}
}

#ifdef __linux__
static int	rss_status_fd = -1;
#endif

uint64
sift_mem_rss_anon_bytes(void)
{
#ifdef __linux__
	char		buf[4096];
	ssize_t		n;
	const char *p;
	uint64		kb = 0;

	if (rss_status_fd < 0)
		rss_status_fd = open("/proc/self/status", O_RDONLY | O_CLOEXEC);
	if (rss_status_fd < 0)
		return 0;
	n = pread(rss_status_fd, buf, sizeof(buf) - 1, 0);
	if (n <= 0)
		return 0;
	buf[n] = '\0';
	p = strstr(buf, "RssAnon:");
	if (p == NULL)
		return 0;
	p += 8;
	while (*p == ' ' || *p == '\t')
		p++;
	while (*p >= '0' && *p <= '9')
		kb = kb * 10 + (uint64) (*p++ - '0');
	return kb * 1024;
#else
	return 0;
#endif
}

Size
sift_mem_heap_free_bytes(void)
{
#ifdef SIFT_HAVE_MALLINFO2
	return mallinfo2().fordblks;
#else
	return 0;
#endif
}
