/*
 * core/shm/budget.h - the one budget of the dynamic shared memory the extension keeps for all the backends of a server.
 *
 * sift.shared_cache_kb (server-wide, postgresql.conf) caps the bytes shared by the manifest, parsed dictionary and leaf statistics pools. The fixed arenas are sized from their shares and charged for the pages they touch (core/shm/arena.h).
 * Reservations are charged to their pool's share and the common limit, including fixed DSM segments.
 * A backend takes small requests (under SIFT_SHM_BATCH_BYTES) from a credit it draws from the ledger a batch at a time: they touch no shared counter, and the credit goes back at the end of the transaction or backend exit.
 */
#ifndef SIFT_SHMBUDGET_H
#define SIFT_SHMBUDGET_H

#include "postgres.h"
#include "storage/ipc.h"

typedef enum SiftShmPoolId
{
	SIFT_SHM_MANIFEST = 0,
	SIFT_SHM_COL_DICT,
	SIFT_SHM_COL_LEAF,
	SIFT_SHM_NPOOL
} SiftShmPoolId;

#define SIFT_SHM_BATCH_BYTES	((Size) 64 * 1024)

extern PGDLLIMPORT int sift_shared_cache_kb;
extern PGDLLIMPORT int sift_max_server_memory_usage;

extern void sift_shm_budget_define_gucs(void);
/* the server-wide limit, 0 when this session shares nothing */
extern Size sift_shm_limit_bytes(void);

/* Cluster-wide server memory admission tracker (sift.max_server_memory_usage, 0 = off). */
typedef enum SiftMemAdmitState
{
	SIFT_ADMIT_OK = 0,			/* below 80% watermark */
	SIFT_ADMIT_SPILL = 1,		/* >= 80% soft watermark: spill/evict aggressively */
	SIFT_ADMIT_DENY = 2			/* >= 100% hard limit: refuse/backpressure before OOM */
} SiftMemAdmitState;

/* SIFT_SHM_NPOOL requests eviction across all pools. */
typedef Size (*SiftShmEvictFn) (SiftShmPoolId pool, Size target_bytes);
extern void sift_shm_register_evictor(SiftShmEvictFn fn);
extern Size sift_shm_evict(SiftShmPoolId pool, Size target_bytes);

extern Size sift_shm_server_memory_limit(void);
extern Size sift_shm_server_memory_used(void);
extern SiftMemAdmitState sift_shm_mem_pressure(Size extra);
extern bool sift_shm_mem_admit(Size bytes);
extern void sift_shm_mem_release(Size bytes);
#ifdef SIFT_TESTING
extern Size sift_shm_mem_admitted(void);
#endif
extern void sift_shm_backend_cache_note(int64 delta);

/* the bytes a pool is sized at: its share of the limit */
extern Size sift_shm_pool_bytes(SiftShmPoolId pool);

/* Takes bytes within the pool's share and the common limit. */
extern bool sift_shm_reserve(SiftShmPoolId pool, Size bytes);
extern void sift_shm_release(SiftShmPoolId pool, Size bytes);

/*
 * The same for the bytes of a structure that outlives the backend that makes it and that any backend may free (a snapshot in a shared area): charged and given back to the pool itself, never
 * through the credit of a backend, which goes back to the ledger at transaction end or backend exit
 */
extern bool sift_shm_reserve_shared(SiftShmPoolId pool, Size bytes);
extern void sift_shm_release_shared(SiftShmPoolId pool, Size bytes);

/* what the ledger holds: the bytes of a pool or of all of them, credits of the backends included */
extern Size sift_shm_pool_used(SiftShmPoolId pool);
extern Size sift_shm_total_bytes(void);
/* what a pool holds past its share: the limit was lowered under it */
extern Size sift_shm_pool_over(SiftShmPoolId pool);

/* what a pool of the ledger reports (sift.shared_memory_pools): ledger is false when the ledger could not be had (the directory of the shared memory is full) and the counters are 0 */
typedef struct SiftShmPoolStat
{
	uint64		limit_bytes;
	uint64		used_bytes;
	uint64		peak_bytes;
	uint64		evictions;
	uint64		refusals;
	uint64		standby_bypassed;
	bool		ledger;
} SiftShmPoolStat;

extern const char *sift_shm_pool_name(SiftShmPoolId pool);
extern void sift_shm_pool_stat(SiftShmPoolId pool, SiftShmPoolStat *out);

/* a pool gave count entries back to make room for others */
extern void sift_shm_note_eviction(SiftShmPoolId pool, uint64 count);

/* a read went past the pool, to the disk, because the server is in recovery */
extern void sift_shm_note_standby_bypass(SiftShmPoolId pool);

/* Classifies a DSM table name to its fixed-ring pool, or SIFT_SHM_NPOOL if not a fixed ring. */
static inline SiftShmPoolId
sift_shm_fixed_pool(const char *name)
{
	if (strncmp(name, "sift_col_dict_ring", 18) == 0 && (name[18] == '\0' || name[18] == '_'))
		return SIFT_SHM_COL_DICT;
	if (strncmp(name, "sift_col_leaf_stats", 19) == 0 && (name[19] == '\0' || name[19] == '_'))
		return SIFT_SHM_COL_LEAF;
	if (strncmp(name, "sift_uniq_bloom", 15) == 0 && (name[15] == '\0' || name[15] == '_'))
		return SIFT_SHM_MANIFEST;
	return SIFT_SHM_NPOOL;
}

/* The fixed tables whose pages are charged as they are touched (core/shm/arena.h): the parsed dictionaries and the leaf statistics */
static inline bool
sift_shm_fixed_arena(const char *name)
{
	SiftShmPoolId pool = sift_shm_fixed_pool(name);

	return pool == SIFT_SHM_COL_DICT || pool == SIFT_SHM_COL_LEAF;
}

typedef struct SiftShmPressure
{
	SiftShmPoolId pool;
	Size		bytes;
} SiftShmPressure;

/* DSM creation reserves under the directory lock and handles eviction after releasing it. */
extern void sift_shm_budget_prepare(void);
extern bool sift_shm_reserve_locked(SiftShmPoolId pool, Size bytes, SiftShmPressure *pressure);
extern bool sift_shm_release_locked(SiftShmPoolId pool, Size bytes);

/*
 * Multiplexed SHM exit registration for all Sift subsystems.
 * Non-DSA callbacks run first (LIFO), then DSA detach callbacks (LIFO, while DSM
 * is still attached ahead of dsm_backend_shutdown), then ledger credit return.
 */
#if defined(SIFT_TEST_CHECK_H) || defined(SIFT_BC_STANDALONE)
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

static inline void
sift_shm_resowner_dsa_release(void (*fn) (dsa_area *, dsa_pointer), dsa_area *a, dsa_pointer dp)
{
	fn(a, dp);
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
/* Run a ResourceOwner DSA release callback with CurrentResourceOwner cleared so attaching a new DSM segment cannot hit ResourceOwnerEnlarge(). */
extern void sift_shm_resowner_dsa_release(void (*fn) (dsa_area *, dsa_pointer), dsa_area *a, dsa_pointer dp);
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
