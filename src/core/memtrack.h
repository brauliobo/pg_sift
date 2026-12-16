/*
 * core/memtrack.h - the memory a path holds, measured by the allocator and held to the budget its setting gives.
 *
 * Every byte a path allocates belongs to one of three budgets: work_mem (hash_mem for hash tables), maintenance_work_mem, or the caches of core/cachebudget.h.
 * A tracker names the memory context tree of a path and the slice of a budget it may hold; the path asks it for its pressure at a batch boundary (a row group, a
 * unit, a run, a pass) and cuts, spills or flushes when the tree has reached the soft limit. It reads MemoryContextMemAllocated, never a formula of its own.
 *
 * A budget is divided by the processes that share it and the operators that hold it at once, and never raised: a slice is under one unit of I/O only when the setting is.
 * The contexts a tracker owns have blocks of at most 256 kB, so that what they free goes back to the allocator, and a statement that held a lot trims the heap once.
 */
#ifndef SIFT_MEMTRACK_H
#define SIFT_MEMTRACK_H

#include "core/host.h"

typedef enum SiftMemPressure
{
	SIFT_MEM_OK = 0,			/* under the soft limit (80% of the budget) */
	SIFT_MEM_SOFT = 1,			/* the soft limit or over, under the hard limit (95%): cut, spill or flush now */
	SIFT_MEM_HARD = 2			/* the hard limit or over: spill at once or refuse */
} SiftMemPressure;

typedef enum SiftBudgetClass
{
	SIFT_BUDGET_WORK_MEM = 0,	/* work_mem */
	SIFT_BUDGET_HASH_MEM = 1,	/* work_mem * hash_mem_multiplier */
	SIFT_BUDGET_MAINT_MEM = 2	/* maintenance_work_mem */
} SiftBudgetClass;

/* Minimum working sets for sizing decisions. */
#define SIFT_MEM_MIN_QUERY_BYTES	((Size) 256 * 1024)
#define SIFT_MEM_MIN_MAINT_BYTES	((Size) 1024 * 1024)
#define SIFT_MEM_MIN_SORT_KB		64

#define SIFT_MEM_INIT_BLOCK			(8 * 1024)
#define SIFT_MEM_EXACT_BLOCK		(2 * 1024)	/* the blocks of sift_mem_allocset_exact_create */
#define SIFT_MEM_GEN_BLOCK			(64 * 1024)
#define SIFT_MEM_MAX_BLOCK			(256 * 1024)

#define SIFT_MEM_SOFT_PCT			80
#define SIFT_MEM_HARD_PCT			95
/* Doubling inline buffers (StringInfo / pools) stay under MaxAllocSize / 2 so growth never asks past MaxAllocSize. */
#define SIFT_MEM_POOL_MAX_INLINE	((Size) (MaxAllocSize / 2) - 1)

typedef struct SiftMemGrant
{
	MemoryContextCallback cleanup;
	Size		held;
} SiftMemGrant;

typedef struct SiftMemTracker
{
	const char *name;			/* what it measures: the row of sift._test_mem_highwater() */
	MemoryContext root_cx;		/* the tree MemoryContextMemAllocated measures */
	SiftBudgetClass cls;
	Size		budget;
	Size		soft_limit;
	Size		hard_limit;
	Size		peak_bytes;
	uint64		checks;			/* exact walks of the tree */
	uint32		sample_mask;	/* a power of two minus one: an inexact check in a row loop walks the tree once in sample_mask + 1 calls */
	uint32		sample_cnt;
	Size		last_used;
	Size		admitted_bytes;	/* bytes currently admitted to cluster-wide sift.max_server_memory_usage */
	bool		admit_denied;	/* true when cluster-wide admission refused growth: spill immediately */
	bool		owns_cx;		/* sift_mem_end() deletes root_cx */
	struct SiftMemTracker *parent;	/* server credit is held at the root */
	Size		base;			/* what the tree held when the tracker began (sift_mem_rebase): not counted */
} SiftMemTracker;

/* the kB of SIFT_BUDGET_MAINT_MEM: autovacuum_work_mem in an autovacuum worker that has one, else maintenance_work_mem (for the callers whose API takes kB) */
extern int	sift_mem_maint_kb(void);
extern Size sift_mem_raw_bytes(SiftBudgetClass cls);
/* Strict per-participant share: total_budget / nparticipants / noperators (sum across participants never exceeds total_budget). */
extern Size sift_mem_par_budget(SiftBudgetClass cls, int nparticipants, int noperators);
/* Sizing policy for legacy callers. A minimum working set does not reserve credit. */
extern Size sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators);

static inline Size
sift_mem_pool_cap(Size budget, uint32 nshares)
{
	const Size	share = budget / Max(nshares, 1U);

	return Max((Size) BLCKSZ, Min(share, SIFT_MEM_POOL_MAX_INLINE));
}

/* a tracker over parent_cx itself (create_child false) or over a child of it that sift_mem_end() deletes, with the slice of cls that nparticipants processes and noperators operators leave */
extern void sift_mem_init(SiftMemTracker *t, const char *name, MemoryContext parent_cx, bool create_child,
						  SiftBudgetClass cls, int nparticipants, int noperators);

extern void sift_mem_init_slice(SiftMemTracker *t, const char *name, MemoryContext cx, bool owns_cx, SiftBudgetClass cls, Size budget);
extern void sift_mem_init_sub(SiftMemTracker *t, const char *name, MemoryContext cx, bool owns_cx, Size slice_bytes);

/* the tree already holds what its owner built before this path began: only what it grows by counts */
extern void sift_mem_rebase(SiftMemTracker *t);
extern void sift_mem_commit(SiftMemGrant *grant, MemoryContext cx, Size bytes);
extern void sift_mem_end(SiftMemTracker *t);
extern Size sift_mem_used(SiftMemTracker *t);
extern SiftMemPressure sift_mem_shared_pressure(const SiftMemTracker *t);
extern SiftMemPressure sift_mem_pressure(SiftMemTracker *t, bool exact);
extern bool sift_mem_would_exceed(SiftMemTracker *t, Size extra);
/* the kB of a tuplesort that wants want_kb: all of it while sift.max_server_memory_usage has room, else the least a tuplesort takes, spilling to disk */
extern int	sift_mem_sort_kb(int want_kb);
extern void *sift_mem_alloc(SiftMemTracker *t, MemoryContext cx, Size bytes);

extern MemoryContext sift_mem_allocset_create(MemoryContext parent, const char *name);
extern MemoryContext sift_mem_generation_create(MemoryContext parent, const char *name);

/*
 * An AllocSet of 2 kB blocks: a chunk over 256 bytes is a block of its own size that pfree gives back, so arrays that grow by repalloc leave no
 * chunks of their smaller sizes on its free lists, and what it has allocated stays what its callers hold
 */
extern MemoryContext sift_mem_allocset_exact_create(MemoryContext parent, const char *name);

/* after a context tree that held freed_bytes is deleted: gives the heap back to the system once enough has been freed, never inside a loop */
extern void sift_mem_release_os(Size freed_bytes);
/* resets cx and gives the heap it held back to the system as sift_mem_release_os does */
extern void sift_mem_reset_release(MemoryContext cx);
/* deletes cx and gives the heap it held back to the system as sift_mem_release_os does */
extern void sift_mem_delete_release(MemoryContext cx);
/* hands the free heap of the process back to the system now */
extern void sift_mem_trim_os(void);
/* the same when the process heap holds at least min_free_bytes of free chunks (glibc; elsewhere nothing) */
extern void sift_mem_note_freed(Size freed);
extern bool sift_mem_idle_trim_due(void);
extern void sift_mem_trim_if_free(Size min_free_bytes);

typedef struct SiftRssReleaseReport
{
	uint64		rss_before_bytes;
	uint64		rss_after_bytes;
	uint64		released_bytes;
	uint64		budget_bytes;
	bool		trimmed;
} SiftRssReleaseReport;

/* Current process anonymous resident memory in bytes (/proc/self/status RssAnon on Linux; 0 elsewhere). */
extern uint64 sift_mem_rss_anon_bytes(void);
/* Free chunks retained by the C heap allocator (glibc mallinfo2().fordblks; 0 elsewhere). */
extern Size sift_mem_heap_free_bytes(void);

/*
 * A structure that grows with the data of one statement (the values of a facet, the rows a search holds, a verification of a segment) and that no
 * algorithm here can spill: it takes the memory its setting (work_mem, maintenance_work_mem, in kB) gives, or the statement fails naming it.
 */
static inline void
sift_budget_check(Size bytes, int budget_kb, const char *what, const char *setting, const char *hint)
{
	if (bytes > (Size) budget_kb * 1024)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("%s needs %zu kB, more than %s (%d kB)", what, (size_t) ((bytes + 1023) / 1024), setting, budget_kb),
						errhint("Raise %s%s%s.", setting, hint ? ", or " : "", hint ? hint : "")));
}

/* The bytes a buffer of cap grows to so that it holds need: doubled, at most one allocation (MaxAllocSize); the statement fails naming what needs more */
static inline Size
sift_alloc_grow(Size cap, Size need, const char *what)
{
	if (need > MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("%s needs %zu kB, more than one allocation holds (%zu kB)", what, (size_t) (need / 1024), (size_t) (MaxAllocSize / 1024)),
						errhint("Use shorter or fewer key and value columns.")));
	return Min(Max(need, cap > MaxAllocSize / 2 ? MaxAllocSize : cap * 2), MaxAllocSize);
}

#ifdef SIFT_TESTING
extern void sift_mem_assert_within(SiftMemTracker *t);
extern void sift_mem_assert_sample(SiftMemTracker *t);
extern void sift_memtrack_define_test_gucs(void);
extern void sift_memtrack_begin(SiftMemTracker *t);
extern void sift_memtrack_note(SiftMemTracker *t, Size used);
#define sift_mem_assert_sampled(t) \
	do { if (((t)->sample_cnt++ & (t)->sample_mask) == 0) sift_mem_assert_sample(t); } while (0)
#else
#define sift_mem_assert_within(t) ((void) 0)
#define sift_mem_assert_sampled(t) ((void) 0)
#define sift_memtrack_begin(t) ((void) 0)
#define sift_memtrack_note(t, used) ((void) 0)
#endif

#endif							/* SIFT_MEMTRACK_H */
