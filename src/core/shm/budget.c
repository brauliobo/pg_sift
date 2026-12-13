/*
 * core/shm/budget.c - the ledger of the shared memory pools (core/shm/budget.h): a table of the dynamic shared memory registry that adds up what each pool holds, with atomic counters and no lock.
 */
#include "postgres.h"
#include "core/bounds.h"

#include <limits.h>

#include "access/xact.h"
#include "port/atomics.h"
#include "storage/ipc.h"
#include "utils/guc.h"
#include "utils/memutils.h"
#include "utils/resowner.h"

#include "core/dispatch.h"
#include "core/host.h"
#include "core/shm/dsmreg.h"
#include "core/shm/budget.h"
#include "core/shm/manifest_int.h"
#include "core/shm/port.h"

#define LEDGER_NAME		"sift_shm_ledger_2"
#define EVICTORS_MAX	8
#define ADMIT_SOFT_PCT	80

int			sift_shared_cache_kb = 128 * 1024;
int			sift_max_server_memory_usage = 0;
#ifdef SIFT_TESTING
static bool sift_enable_shared_cache = true;
#else
#define sift_enable_shared_cache true
#endif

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
	pg_atomic_uint64 standby_bypassed;	/* reads that went past the pool because the server is in recovery */
	char		pad[PG_CACHE_LINE_SIZE - 5 * sizeof(pg_atomic_uint64)];
} SiftShmPoolSlot;

StaticAssertDecl(sizeof(SiftShmPoolSlot) == PG_CACHE_LINE_SIZE, "a pool of the ledger occupies one cache line");

typedef struct SiftShmLedger
{
	SiftShmPoolSlot pool[SIFT_SHM_NPOOL];
	pg_atomic_uint64 total;
	pg_atomic_uint64 committed;	/* all pools, backend caches and operator grants */
	pg_atomic_uint64 admit_spills;
	pg_atomic_uint64 admit_denials;
	char		pad[PG_CACHE_LINE_SIZE - 4 * sizeof(pg_atomic_uint64)];
} SiftShmLedger;

StaticAssertDecl(sizeof(SiftShmLedger) == (SIFT_SHM_NPOOL + 1) * PG_CACHE_LINE_SIZE, "the ledger is one cache line per pool and one for the limit");

static SiftShmLedger *ledger;
static bool ledger_tried;
static int64 local_credit[SIFT_SHM_NPOOL];
static uint64 local_bypassed[SIFT_SHM_NPOOL];
static int64 local_admitted;
static int64 local_backend_cache;
static bool exit_registered;
static SiftShmEvictFn evictors[EVICTORS_MAX];
static int	nevictors;
static bool in_evict_cb;

#define SHM_BEFORE_EXIT_CBS_MAX	128
#define SHM_DSA_EXIT_CBS_MAX	32

typedef struct ShmExitCb
{
	pg_on_exit_callback fn;
	Datum		arg;
} ShmExitCb;

static ShmExitCb before_exit_cbs[SHM_BEFORE_EXIT_CBS_MAX];
static int	nbefore_exit_cbs;
static ShmExitCb dsa_exit_cbs[SHM_DSA_EXIT_CBS_MAX];
static int	ndsa_exit_cbs;
static int before_exit_generation;
static bool shm_exiting;

static void return_credits(int code, Datum arg);

static void
shm_before_exit_dispatch(int code, Datum arg)
{
	/* A backend exiting from an aborted transaction still has CurrentResourceOwner
	 * pointing to a releasing owner; clear it so exit-time DSM/DSA teardown never
	 * triggers ResourceOwnerEnlarge() and aborts before clearing area_handle. */
	ResourceOwner volatile saved = CurrentResourceOwner;

	if (DatumGetInt32(arg) != before_exit_generation)
		return;
	CurrentResourceOwner = NULL;
	PG_TRY();
	{
		while (nbefore_exit_cbs > 0)
		{
			ShmExitCb cb = before_exit_cbs[--nbefore_exit_cbs];

			cb.fn(code, cb.arg);
		}
		/* Prevent late DSA re-attaches during ShutdownPostgres / AbortOutOfAnyTransaction after DSA detach. */
		shm_exiting = true;
		for (int i = ndsa_exit_cbs - 1; i >= 0; i--)
			dsa_exit_cbs[i].fn(code, dsa_exit_cbs[i].arg);
		return_credits(code, BoolGetDatum(true));
	}
	PG_FINALLY();
	{
		CurrentResourceOwner = saved;
	}
	PG_END_TRY();
}

bool
sift_shm_is_exiting(void)
{
	return shm_exiting;
}

void
sift_shm_exit_after_connect(void)
{
	if (before_exit_generation != 0)
		before_shmem_exit(shm_before_exit_dispatch, Int32GetDatum(++before_exit_generation));
}

static void
shm_ensure_exit_hook(void)
{
	if (before_exit_generation == 0)
		before_shmem_exit(shm_before_exit_dispatch, Int32GetDatum(++before_exit_generation));
}

void
sift_shm_register_before_exit(pg_on_exit_callback fn, Datum arg)
{
	for (int i = 0; i < nbefore_exit_cbs; i++)
		if (before_exit_cbs[i].fn == fn && before_exit_cbs[i].arg == arg)
			return;
	shm_ensure_exit_hook();
	SIFT_INVARIANT(nbefore_exit_cbs < SHM_BEFORE_EXIT_CBS_MAX, "sift: too many shared memory exit callbacks");
	before_exit_cbs[nbefore_exit_cbs++] = (ShmExitCb) {.fn = fn, .arg = arg};
}

void
sift_shm_register_dsa_exit(pg_on_exit_callback fn, Datum arg)
{
	for (int i = 0; i < ndsa_exit_cbs; i++)
		if (dsa_exit_cbs[i].fn == fn && dsa_exit_cbs[i].arg == arg)
			return;
	shm_ensure_exit_hook();
	Assert(ndsa_exit_cbs < SHM_DSA_EXIT_CBS_MAX);
	if (ndsa_exit_cbs < SHM_DSA_EXIT_CBS_MAX)
		dsa_exit_cbs[ndsa_exit_cbs++] = (ShmExitCb) {.fn = fn, .arg = arg};
}

void
sift_shm_budget_define_gucs(void)
{
	DefineCustomIntVariable("sift.shared_cache_kb",
							"Unified dynamic shared memory cap across manifests, columnar blocks, marks, zone maps, and dictionaries (0: none is shared).",
							"Each pool evicts its cold unpinned entries when it fills its share of this budget.",
							&sift_shared_cache_kb, 128 * 1024, 0, MAX_KILOBYTES,
							PGC_SIGHUP, GUC_UNIT_KB, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.max_server_memory_usage",
							"Cluster-wide memory admission cap across shared caches and per-backend caches/operators (0: unbounded).",
							"Triggers cross-pool eviction and spill/backpressure above 80% and refuses new cache growth at 100% before OOM.",
							&sift_max_server_memory_usage, 0, 0, MAX_KILOBYTES,
							PGC_SUSET, GUC_UNIT_KB, NULL, NULL, NULL);
#ifdef SIFT_TESTING
	DefineCustomBoolVariable("sift.enable_shared_cache",
							 "A diagnostic: off keeps this session out of the shared caches (its limit is 0); the server-wide limit is sift.shared_cache_kb.",
							 NULL, &sift_enable_shared_cache, true,
							 PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
#endif
	sift_shm_register_evictor(sift_shm_manifest_evict_bytes);
}

void
sift_shm_register_evictor(SiftShmEvictFn fn)
{
	for (int i = 0; i < nevictors; i++)
		if (evictors[i] == fn)
			return;
	if (nevictors < EVICTORS_MAX)
		evictors[nevictors++] = fn;
}

static Size
evict_pool(SiftShmPoolId pool, Size want)
{
	Size		freed = 0;

	for (int i = 0; i < nevictors && freed < want; i++)
		freed += evictors[i] (pool, want - freed);
	return freed;
}

/* Pressure on the limit is first the pools' that hold more than their share (the limit was lowered) */
static Size
evict_over_share(Size want)
{
	Size		freed = 0;

	for (int p = 0; p < SIFT_SHM_NPOOL && ledger != NULL && freed < want; p++)
	{
		Size		used = pg_atomic_read_u64(&ledger->pool[p].bytes_used);
		Size		share = sift_shm_pool_bytes((SiftShmPoolId) p);

		if (used > share)
			freed += evict_pool((SiftShmPoolId) p, Min(used - share, want - freed));
	}
	return freed;
}

Size
sift_shm_evict(SiftShmPoolId pool, Size want)
{
	volatile Size freed = 0;

	if (in_evict_cb || nevictors == 0)
		return 0;
	in_evict_cb = true;
	PG_TRY();
	{
		if (pool == SIFT_SHM_NPOOL)
			freed = evict_over_share(want);
		if (freed < want)
			freed += evict_pool(pool, want - freed);
	}
	PG_FINALLY();
	{
		in_evict_cb = false;
	}
	PG_END_TRY();
	return freed;
}

Size
sift_shm_limit_bytes(void)
{
	return sift_enable_shared_cache ? (Size) sift_shared_cache_kb * 1024 : 0;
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
		pg_atomic_init_u64(&l->pool[i].standby_bypassed, 0);
	}
	pg_atomic_init_u64(&l->total, 0);
	pg_atomic_init_u64(&l->committed, 0);
	pg_atomic_init_u64(&l->admit_spills, 0);
	pg_atomic_init_u64(&l->admit_denials, 0);
}

static SiftShmLedger *
ledger_get(void)
{
	if (!ledger_tried)
	{
		/* MEM[MEM-SHM-02]: DSM ledger sift_shm_ledger (fixed; a line a pool and one for the limit) */
		void	   *raw = sift_dsm_try_warm(LEDGER_NAME, sizeof(SiftShmLedger) + PG_CACHE_LINE_SIZE, ledger_init, false);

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

static bool
take_bytes(pg_atomic_uint64 *counter, Size bytes, uint64 limit, uint64 *after)
{
	sift_phase_visit(sift_resource_id(core_memory_grant, take_bytes_visits, count));
	uint64		used = pg_atomic_read_u64(counter);

	for (uint32 spins = 0;;)
	{
		if (bytes > limit || used > limit - bytes)
			return false;
		if (pg_atomic_compare_exchange_u64(counter, &used, used + bytes))
		{
			*after = used + bytes;
			return true;
		}
		sift_spin_backoff_no_cfi(&spins);
	}
}

static bool
ledger_take_total(SiftShmLedger *l, Size bytes, SiftShmPressure *pressure)
{
	const Size	server = sift_shm_server_memory_limit();
	uint64		after;

	if (take_bytes(&l->total, bytes, sift_shm_limit_bytes(), &after))
	{
		if (take_bytes(&l->committed, bytes, server > 0 ? server : UINT64_MAX, &after))
			return true;
		atomic_sub_sat(&l->total, bytes);
	}
	*pressure = (SiftShmPressure) {SIFT_SHM_NPOOL, bytes};
	return false;
}

static bool
ledger_try_take(SiftShmLedger *l, SiftShmPoolId pool, Size bytes, SiftShmPressure *pressure)
{
	SiftShmPoolSlot *s = &l->pool[pool];
	Size		limit = sift_shm_pool_bytes(pool);
	uint64		used = pg_atomic_read_u64(&s->bytes_used);

	pressure->bytes = 0;
	if (bytes > limit)
		return false;
	for (uint32 spins = 0;;)
	{
		if (used > limit - bytes)
		{
			*pressure = (SiftShmPressure) {pool, used - (limit - bytes)};
			return false;
		}
		if (pg_atomic_compare_exchange_u64(&s->bytes_used, &used, used + bytes))
			break;
		sift_spin_backoff_no_cfi(&spins);
	}
	if (!ledger_take_total(l, bytes, pressure))
	{
		atomic_sub_sat(&s->bytes_used, bytes);
		return false;
	}
	note_peak(&s->peak_bytes, used + bytes);
	return true;
}

static bool
ledger_take(SiftShmLedger *l, SiftShmPoolId pool, Size bytes)
{
	SiftShmPressure pressure;

	do
	{
		if (ledger_try_take(l, pool, bytes, &pressure))
			return true;
	} while (pressure.bytes > 0 && sift_shm_evict(pressure.pool, pressure.bytes) > 0);
	return false;
}

static void
ledger_give(SiftShmLedger *l, SiftShmPoolId pool, Size bytes)
{
	Assert(pg_atomic_read_u64(&l->pool[pool].bytes_used) >= bytes);
	/* the reverse of admission (pool, then total): the total never holds bytes no pool holds, so its check cannot fail for a release in flight */
	atomic_sub_sat(&l->committed, bytes);
	atomic_sub_sat(&l->total, bytes);
	atomic_sub_sat(&l->pool[pool].bytes_used, bytes);
}

void
sift_shm_budget_prepare(void)
{
	(void) ledger_get();
}

bool
sift_shm_reserve_locked(SiftShmPoolId pool, Size bytes, SiftShmPressure *pressure)
{
	SiftShmPressure needed = {0};

	if (ledger != NULL && ledger_try_take(ledger, pool, bytes, &needed))
		return true;
	if (pressure != NULL)
		*pressure = needed;
	if (ledger != NULL && (pressure == NULL || needed.bytes == 0))
		pg_atomic_fetch_add_u64(&ledger->pool[pool].refusals, 1);
	return false;
}

bool
sift_shm_release_locked(SiftShmPoolId pool, Size bytes)
{
	if (ledger == NULL)
		return false;
	ledger_give(ledger, pool, bytes);
	return true;
}

static void
return_credits(int code, Datum arg)
{
	if (ledger == NULL)
		return;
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
	if (local_admitted > 0)
	{
		atomic_sub_sat(&ledger->committed, (Size) local_admitted);
		local_admitted = 0;
	}
	if (DatumGetBool(arg) && local_backend_cache > 0)
	{
		atomic_sub_sat(&ledger->committed, (Size) local_backend_cache);
		local_backend_cache = 0;
	}
}

static void
budget_xact_end(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_ABORT ||
		event == XACT_EVENT_PARALLEL_COMMIT || event == XACT_EVENT_PARALLEL_ABORT || event == XACT_EVENT_PREPARE)
		return_credits(0, BoolGetDatum(false));
}

static void
ensure_exit_hooks(void)
{
	if (!exit_registered)
	{
		sift_shm_register_before_exit(return_credits, BoolGetDatum(true));
		sift_xact_callback(budget_xact_end, NULL);
		exit_registered = true;
	}
	sift_xact_touch();
}

static int64
credit(SiftShmPoolId pool, int64 bytes)
{
	ensure_exit_hooks();
	return local_credit[pool] += bytes;
}

Size
sift_shm_server_memory_limit(void)
{
	return sift_max_server_memory_usage > 0 ? (Size) sift_max_server_memory_usage * 1024 : 0;
}

Size
sift_shm_server_memory_used(void)
{
	SiftShmLedger *l = ledger_get();

	if (l == NULL)
		return 0;
	return (Size) pg_atomic_read_u64(&l->committed);
}

SiftMemAdmitState
sift_shm_mem_pressure(Size extra)
{
	Size		limit = sift_shm_server_memory_limit();
	Size		used;

	if (limit == 0)
		return SIFT_ADMIT_OK;
	if (ledger_get() == NULL)
		return SIFT_ADMIT_DENY;
	used = sift_shm_server_memory_used();
	if (extra > limit || used > limit - extra)
		return SIFT_ADMIT_DENY;
	if (used + extra >= (limit / 100) * ADMIT_SOFT_PCT)
		return SIFT_ADMIT_SPILL;
	return SIFT_ADMIT_OK;
}

bool
sift_shm_mem_admit(Size bytes)
{
	SiftShmLedger *l;
	Size		limit = sift_shm_server_memory_limit();
	uint64		after;

	if (limit == 0 || bytes == 0)
		return true;
	l = ledger_get();
	if (l == NULL)
		return false;
	ensure_exit_hooks();
	while (!take_bytes(&l->committed, bytes, limit, &after))
	{
		if (bytes > limit || sift_shm_evict(SIFT_SHM_NPOOL, Max(bytes, (Size) 512 * 1024)) == 0)
		{
			pg_atomic_fetch_add_u64(&l->admit_denials, 1);
			return false;
		}
		pg_atomic_fetch_add_u64(&l->admit_spills, 1);
	}
	local_admitted += (int64) bytes;
	if (after >= (limit / 100) * ADMIT_SOFT_PCT)
	{
		pg_atomic_fetch_add_u64(&l->admit_spills, 1);
		(void) sift_shm_evict(SIFT_SHM_NPOOL, Max(bytes, (Size) 256 * 1024));
	}
	return true;
}

#ifdef SIFT_TESTING
Size
sift_shm_mem_admitted(void)
{
	return (Size) Max(local_admitted, 0);
}
#endif

void
sift_shm_mem_release(Size bytes)
{
	SiftShmLedger *l;

	if (bytes == 0 || local_admitted <= 0)
		return;
	l = ledger_get();
	if (l == NULL)
		return;
	{
		Size		give = Min(bytes, (Size) local_admitted);

		local_admitted -= (int64) give;
		atomic_sub_sat(&l->committed, give);
	}
}

bool
sift_shm_backend_cache_note(int64 delta)
{
	SiftShmLedger *l;

	if (delta == 0 || sift_max_server_memory_usage == 0)
		return true;
	l = ledger_get();
	if (l == NULL)
		return false;
	if (delta > 0)
	{
		const Size	limit = sift_shm_server_memory_limit();
		uint64		after;

		ensure_exit_hooks();
		if (!take_bytes(&l->committed, (Size) delta, limit, &after))
		{
			if ((Size) delta > limit ||
				sift_shm_evict(SIFT_SHM_NPOOL, Max((Size) delta, (Size) 512 * 1024)) == 0 ||
				!take_bytes(&l->committed, (Size) delta, limit, &after))
				return false;
		}
		local_backend_cache += delta;
		return true;
	}
	else
	{
		Size		sub = Min((Size) (-delta), (Size) Max(local_backend_cache, (int64) 0));

		local_backend_cache -= (int64) sub;
		if (sub > 0)
			atomic_sub_sat(&l->committed, sub);
		return true;
	}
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
	return pg_atomic_read_u64(&l->pool[pool].bytes_used);
}

Size
sift_shm_pool_over(SiftShmPoolId pool)
{
	Size		used = sift_shm_pool_used(pool);
	Size		share = sift_shm_pool_bytes(pool);

	return used > share ? used - share : 0;
}

Size
sift_shm_total_bytes(void)
{
	SiftShmLedger *l = ledger_get();

	if (l == NULL)
		return 0;
	return pg_atomic_read_u64(&l->total);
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
	out->used_bytes = pg_atomic_read_u64(&l->pool[pool].bytes_used);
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
	ensure_exit_hooks();
	local_bypassed[pool]++;
}

void
sift_shm_note_eviction(SiftShmPoolId pool, uint64 count)
{
	SiftShmLedger *l = ledger_get();

	if (l != NULL)
		pg_atomic_fetch_add_u64(&l->pool[pool].evictions, count);
}

void
sift_shm_resowner_dsa_release(void (*fn) (dsa_area *, dsa_pointer), dsa_area *a, dsa_pointer dp)
{
	ResourceOwner volatile saved = CurrentResourceOwner;

	CurrentResourceOwner = NULL;
	PG_TRY();
	{
		fn(a, dp);
	}
	PG_FINALLY();
	{
		CurrentResourceOwner = saved;
	}
	PG_END_TRY();
}
