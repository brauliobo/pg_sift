/*
 * core/shm/budget.c - the ledger of the shared memory pools (core/shm/budget.h): a table of the dynamic shared memory registry that adds up what each pool holds, with atomic counters and no lock.
 */
#include "postgres.h"

#include <limits.h>

#include "access/xact.h"
#include "port/atomics.h"
#include "storage/ipc.h"
#include "utils/guc.h"

#include "core/dispatch.h"
#include "core/shm/dsmreg.h"
#include "core/shm/budget.h"
#include "core/shm/port.h"

#define LEDGER_NAME		"sift_shm_ledger"

int			sift_shared_cache_kb = 128 * 1024;

/* the share of the limit of each pool, in percent */
/* MEM[MEM-SHM-21]: shm_ledger 3-pool split (42/42/16% of sift.shared_cache_kb) */
static const int pool_pct[SIFT_SHM_NPOOL] = {
	[SIFT_SHM_MANIFEST] = 42,
	[SIFT_SHM_COL_DICT] = 42,
	[SIFT_SHM_COL_LEAF] = 16
};

static const char *const pool_name[SIFT_SHM_NPOOL] = {
	[SIFT_SHM_MANIFEST] = "manifest",
	[SIFT_SHM_COL_DICT] = "col_dict",
	[SIFT_SHM_COL_LEAF] = "col_leaf"
};

typedef struct SiftShmPoolSlot
{
	pg_atomic_uint64 bytes_used;
	pg_atomic_uint64 peak_bytes;
	pg_atomic_uint64 refusals;
	pg_atomic_uint64 evictions;
	pg_atomic_uint64 fixed_bytes;	/* fixed DSM rings (dictshm/leafshm) mapped in dsmreg */
	pg_atomic_uint64 standby_bypassed;	/* reads that went past the pool because the server is in recovery */
	char		pad[PG_CACHE_LINE_SIZE - 6 * sizeof(pg_atomic_uint64)];
} SiftShmPoolSlot;

StaticAssertDecl(sizeof(SiftShmPoolSlot) == PG_CACHE_LINE_SIZE, "a pool of the ledger occupies one cache line");

typedef struct SiftShmLedger
{
	SiftShmPoolSlot pool[SIFT_SHM_NPOOL];
	pg_atomic_uint64 total;
	pg_atomic_uint64 fixed_total;
	char		pad[PG_CACHE_LINE_SIZE - 2 * sizeof(pg_atomic_uint64)];
} SiftShmLedger;

StaticAssertDecl(sizeof(SiftShmLedger) == (SIFT_SHM_NPOOL + 1) * PG_CACHE_LINE_SIZE, "the ledger is one cache line per pool and one for the limit");

static SiftShmLedger *ledger;
static bool ledger_tried;
static int64 local_credit[SIFT_SHM_NPOOL];
static uint64 local_bypassed[SIFT_SHM_NPOOL];
static bool exit_registered;

void
sift_shm_budget_define_gucs(void)
{
	DefineCustomIntVariable("sift.shared_cache_kb",
							"Dynamic shared memory, for all backends together, that the shared caches of the extension keep (write-buffer references, parsed dictionaries and index statistics) (0: none is shared).",
							"Manifests, parsed dictionaries and index statistics can use any unreserved bytes in the shared budget.",
							&sift_shared_cache_kb, 128 * 1024, 0, MAX_KILOBYTES,
							PGC_SUSET, GUC_UNIT_KB, NULL, NULL, NULL);
}

Size
sift_shm_limit_bytes(void)
{
	return (Size) sift_shared_cache_kb * 1024;
}

Size
sift_shm_pool_bytes(SiftShmPoolId pool)
{
	return sift_shm_limit_bytes() * pool_pct[pool] / 100;
}

static SiftShmLedger *
ledger_base(void *raw)
{
	return (SiftShmLedger *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
}

static void
ledger_init(SIFT_DSM_INIT_ARGS)
{
	SiftShmLedger *l = ledger_base(ptr);

	for (int i = 0; i < SIFT_SHM_NPOOL; i++)
	{
		pg_atomic_init_u64(&l->pool[i].bytes_used, 0);
		pg_atomic_init_u64(&l->pool[i].peak_bytes, 0);
		pg_atomic_init_u64(&l->pool[i].refusals, 0);
		pg_atomic_init_u64(&l->pool[i].evictions, 0);
		pg_atomic_init_u64(&l->pool[i].fixed_bytes, 0);
		pg_atomic_init_u64(&l->pool[i].standby_bypassed, 0);
	}
	pg_atomic_init_u64(&l->total, 0);
	pg_atomic_init_u64(&l->fixed_total, 0);
}

static SiftShmLedger *
ledger_get(void)
{
	if (!ledger_tried)
	{
		/* MEM[MEM-SHM-02]: DSM ledger sift_shm_ledger (fixed; a line a pool and one for the limit) */
		void	   *raw = sift_dsm_try(LEDGER_NAME, sizeof(SiftShmLedger) + PG_CACHE_LINE_SIZE, ledger_init);

		ledger_tried = true;
		if (raw != NULL)
			ledger = ledger_base(raw);
	}
	return ledger;
}

static void
note_peak(pg_atomic_uint64 *peak, uint64 used)
{
	uint64		seen = pg_atomic_read_u64(peak);

	for (uint32 spins = 0; used > seen && !pg_atomic_compare_exchange_u64(peak, &seen, used);)
		sift_spin_backoff_no_cfi(&spins);
}

static void
atomic_sub_sat(pg_atomic_uint64 *v, Size bytes)
{
	uint64		cur = pg_atomic_read_u64(v);

	for (uint32 spins = 0; !pg_atomic_compare_exchange_u64(v, &cur, cur > bytes ? cur - bytes : 0);)
		sift_spin_backoff_no_cfi(&spins);
}

static void
fixed_add_on(SiftShmLedger *l, SiftShmPoolId pool, Size bytes)
{
	if (l == NULL || pool >= SIFT_SHM_NPOOL || bytes == 0)
		return;
	pg_atomic_fetch_add_u64(&l->fixed_total, bytes);
	note_peak(&l->pool[pool].peak_bytes,
			  pg_atomic_read_u64(&l->pool[pool].bytes_used) +
			  pg_atomic_add_fetch_u64(&l->pool[pool].fixed_bytes, bytes));
}

static void
fixed_sub_on(SiftShmLedger *l, SiftShmPoolId pool, Size bytes)
{
	if (l == NULL || pool >= SIFT_SHM_NPOOL || bytes == 0)
		return;
	atomic_sub_sat(&l->pool[pool].fixed_bytes, bytes);
	atomic_sub_sat(&l->fixed_total, bytes);
}

void
sift_shm_fixed_prepare(void)
{
	(void) ledger_get();
}

void
sift_shm_fixed_add(SiftShmPoolId pool, Size bytes)
{
	if (pool >= SIFT_SHM_NPOOL || bytes == 0)
		return;
	fixed_add_on(ledger_get(), pool, bytes);
}

void
sift_shm_fixed_sub(SiftShmPoolId pool, Size bytes)
{
	if (pool >= SIFT_SHM_NPOOL || bytes == 0)
		return;
	fixed_sub_on(ledger_get(), pool, bytes);
}

/* Lock-safe variants called under AddinShmemInitLock after sift_shm_fixed_prepare(): never call sift_dsm_try(). */
void
sift_shm_fixed_add_locked(SiftShmPoolId pool, Size bytes)
{
	fixed_add_on(ledger, pool, bytes);
}

bool
sift_shm_fixed_sub_locked(SiftShmPoolId pool, Size bytes)
{
	if (ledger == NULL)
		return false;
	fixed_sub_on(ledger, pool, bytes);
	return true;
}

static bool
ledger_take(SiftShmLedger *l, SiftShmPoolId pool, Size bytes)
{
	SiftShmPoolSlot *s = &l->pool[pool];
	Size		limit = sift_shm_limit_bytes();
	uint64		fixed = pg_atomic_read_u64(&l->fixed_total);
	uint64		used = pg_atomic_read_u64(&l->total);

	for (uint32 spins = 0;;)
	{
		if (bytes > limit || fixed > limit - bytes || used > limit - fixed - bytes)
			return false;
		if (pg_atomic_compare_exchange_u64(&l->total, &used, used + bytes))
			break;
		sift_spin_backoff_no_cfi(&spins);
		fixed = pg_atomic_read_u64(&l->fixed_total);
	}
	note_peak(&s->peak_bytes, pg_atomic_add_fetch_u64(&s->bytes_used, bytes) + pg_atomic_read_u64(&s->fixed_bytes));
	return true;
}

static void
ledger_give(SiftShmLedger *l, SiftShmPoolId pool, Size bytes)
{
	Assert(pg_atomic_read_u64(&l->pool[pool].bytes_used) >= bytes);
	atomic_sub_sat(&l->pool[pool].bytes_used, bytes);
	atomic_sub_sat(&l->total, bytes);
}

static void
return_credits(int code, Datum arg)
{
	for (int i = 0; i < SIFT_SHM_NPOOL; i++)
	{
		if (local_credit[i] > 0)
		{
			ledger_give(ledger, i, local_credit[i]);
			local_credit[i] = 0;
		}
		if (local_bypassed[i] > 0)
		{
			pg_atomic_fetch_add_u64(&ledger->pool[i].standby_bypassed, local_bypassed[i]);
			local_bypassed[i] = 0;
		}
	}
}

static void
budget_xact_end(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_ABORT ||
		event == XACT_EVENT_PARALLEL_COMMIT || event == XACT_EVENT_PARALLEL_ABORT || event == XACT_EVENT_PREPARE)
		return_credits(0, (Datum) 0);
}

static void
register_exit(void)
{
	if (!exit_registered)
	{
		before_shmem_exit(return_credits, 0);
		sift_xact_callback(budget_xact_end, NULL);
		exit_registered = true;
	}
	sift_xact_touch();
}

static int64
credit(SiftShmPoolId pool, int64 bytes)
{
	register_exit();
	return local_credit[pool] += bytes;
}

static bool
draw_credit(SiftShmLedger *l, SiftShmPoolId pool, Size bytes)
{
	Size		draw = SIFT_SHM_BATCH_BYTES;

	if (!ledger_take(l, pool, draw))
	{
		draw = bytes - (Size) local_credit[pool];
		if (!ledger_take(l, pool, draw))
			return false;
	}
	credit(pool, draw);
	return true;
}

bool
sift_shm_reserve(SiftShmPoolId pool, Size bytes)
{
	SiftShmLedger *l = ledger_get();

	if (l == NULL)
		return false;
	if (bytes >= SIFT_SHM_BATCH_BYTES)
	{
		if (ledger_take(l, pool, bytes))
			return true;
	}
	else if (local_credit[pool] >= (int64) bytes || draw_credit(l, pool, bytes))
	{
		local_credit[pool] -= bytes;
		return true;
	}
	pg_atomic_fetch_add_u64(&l->pool[pool].refusals, 1);
	return false;
}

void
sift_shm_release(SiftShmPoolId pool, Size bytes)
{
	SiftShmLedger *l = ledger_get();

	if (l == NULL)
		return;
	if (bytes >= SIFT_SHM_BATCH_BYTES)
		ledger_give(l, pool, bytes);
	else if (credit(pool, bytes) >= 2 * (int64) SIFT_SHM_BATCH_BYTES)
	{
		ledger_give(l, pool, local_credit[pool] - SIFT_SHM_BATCH_BYTES);
		local_credit[pool] = SIFT_SHM_BATCH_BYTES;
	}
}

bool
sift_shm_reserve_shared(SiftShmPoolId pool, Size bytes)
{
	SiftShmLedger *l = ledger_get();

	if (l != NULL && ledger_take(l, pool, bytes))
		return true;
	if (l != NULL)
		pg_atomic_fetch_add_u64(&l->pool[pool].refusals, 1);
	return false;
}

void
sift_shm_release_shared(SiftShmPoolId pool, Size bytes)
{
	SiftShmLedger *l = ledger_get();

	if (l != NULL)
		ledger_give(l, pool, bytes);
}

Size
sift_shm_pool_used(SiftShmPoolId pool)
{
	SiftShmLedger *l = ledger_get();

	if (l == NULL)
		return 0;
	return pg_atomic_read_u64(&l->pool[pool].bytes_used) + pg_atomic_read_u64(&l->pool[pool].fixed_bytes);
}

Size
sift_shm_total_bytes(void)
{
	SiftShmLedger *l = ledger_get();

	if (l == NULL)
		return 0;
	return pg_atomic_read_u64(&l->total) + pg_atomic_read_u64(&l->fixed_total);
}

const char *
sift_shm_pool_name(SiftShmPoolId pool)
{
	return pool_name[pool];
}

void
sift_shm_pool_stat(SiftShmPoolId pool, SiftShmPoolStat *out)
{
	SiftShmLedger *l = ledger_get();

	*out = (SiftShmPoolStat) {.limit_bytes = sift_shm_pool_bytes(pool),.ledger = l != NULL};
	if (l == NULL)
		return;
	out->used_bytes = pg_atomic_read_u64(&l->pool[pool].bytes_used) + pg_atomic_read_u64(&l->pool[pool].fixed_bytes);
	out->peak_bytes = pg_atomic_read_u64(&l->pool[pool].peak_bytes);
	out->evictions = pg_atomic_read_u64(&l->pool[pool].evictions);
	out->refusals = pg_atomic_read_u64(&l->pool[pool].refusals);
	out->standby_bypassed = pg_atomic_read_u64(&l->pool[pool].standby_bypassed) + local_bypassed[pool];
}

/* Counted by the backend and added to the ledger at the end of the transaction, as its credit is: a read in recovery writes no shared line */
void
sift_shm_note_standby_bypass(SiftShmPoolId pool)
{
	if (ledger_get() == NULL)
		return;
	register_exit();
	local_bypassed[pool]++;
}

void
sift_shm_note_eviction(SiftShmPoolId pool, uint64 count)
{
	SiftShmLedger *l = ledger_get();

	if (l != NULL)
		pg_atomic_fetch_add_u64(&l->pool[pool].evictions, count);
}
