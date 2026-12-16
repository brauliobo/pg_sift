/*
 * core/shm/budget.h - cluster-wide server memory admission tracker (sift.max_server_memory_usage)
 * and multiplexed SHM/DSA exit hooks for pg_sift backends.
 */
#ifndef SIFT_SHMBUDGET_H
#define SIFT_SHMBUDGET_H

#include "postgres.h"
#include "storage/ipc.h"

extern PGDLLIMPORT int sift_shared_cache_kb;
extern PGDLLIMPORT int sift_max_server_memory_usage;

extern void sift_shm_budget_define_gucs(void);

/* Cluster-wide server memory admission tracker (sift.max_server_memory_usage, 0 = off). */
typedef enum SiftMemAdmitState
{
	SIFT_ADMIT_OK = 0,			/* below 80% watermark */
	SIFT_ADMIT_SPILL = 1,		/* >= 80% soft watermark: spill aggressively */
	SIFT_ADMIT_DENY = 2			/* >= 100% hard limit: refuse/backpressure before OOM */
} SiftMemAdmitState;

extern Size sift_shm_server_memory_limit(void);
extern Size sift_shm_server_memory_used(void);
extern SiftMemAdmitState sift_shm_mem_pressure(Size extra);
extern bool sift_shm_mem_admit(Size bytes);
extern void sift_shm_mem_release(Size bytes);
#ifdef SIFT_TESTING
extern Size sift_shm_mem_admitted(void);
extern Size sift_shm_backend_cache_reserved(void);
#endif
extern bool sift_shm_backend_cache_reserve(Size bytes);
extern void sift_shm_register_cache_reclaim(void (*fn)(void));

/*
 * Multiplexed SHM exit registration for all Sift subsystems.
 * Non-DSA callbacks run first (LIFO), then DSA detach callbacks (LIFO, while DSM
 * is still attached ahead of dsm_backend_shutdown), then admission credit return.
 */
#ifdef SIFT_TEST_CHECK_H
#include "utils/dsa.h"

static inline void
sift_shm_register_before_exit(pg_on_exit_callback fn, Datum arg)
{
	before_shmem_exit(fn, arg);
}

static inline void
sift_shm_register_dsa_exit(pg_on_exit_callback fn, Datum arg)
{
	before_shmem_exit(fn, arg);
}

static inline bool
sift_shm_is_exiting(void)
{
	return false;
}

static inline MemoryContext
sift_shm_create_context(const char *name)
{
	(void) name;
	return NULL;
}

static inline void
sift_shm_drop_context(MemoryContext *cx)
{
	*cx = NULL;
}
#else
#include "utils/dsa.h"
#include "utils/memutils.h"

/* Workers that register startup cleanup move the dispatcher ahead of ShutdownPostgres after connecting. */
extern void sift_shm_exit_after_connect(void);
extern void sift_shm_register_before_exit(pg_on_exit_callback fn, Datum arg);
extern void sift_shm_register_dsa_exit(pg_on_exit_callback fn, Datum arg);
extern bool sift_shm_is_exiting(void);
/* Fixed-overhead SHM/DSA control handle context outside SiftBackendCacheContext so it does not consume sift.backend_cache_kb. */
extern MemoryContext sift_shm_create_context(const char *name);

static inline void
sift_shm_drop_context(MemoryContext *cx)
{
	if (*cx != NULL)
	{
		MemoryContextDelete(*cx);
		*cx = NULL;
	}
}
#endif

#endif
