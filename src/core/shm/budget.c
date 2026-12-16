/*
 * core/shm/budget.c - cluster-wide memory admission ledger (sift.max_server_memory_usage)
 * and multiplexed SHM/DSA exit hooks (core/shm/budget.h).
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
#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"
#include "core/shm/port.h"

#define LEDGER_NAME		"sift_shm_admit_1"
#define ADMIT_SOFT_PCT	80

int			sift_shared_cache_kb = 0;
int			sift_max_server_memory_usage = 0;
#ifdef SIFT_TESTING
static bool sift_enable_shared_cache = false;
#endif

typedef struct SiftShmAdmitLedger
{
	pg_atomic_uint64 committed;	/* backend caches and operator grants */
	pg_atomic_uint64 admit_spills;
	pg_atomic_uint64 admit_denials;
	char		pad[PG_CACHE_LINE_SIZE - 3 * sizeof(pg_atomic_uint64)];
} SiftShmAdmitLedger;

StaticAssertDecl(sizeof(SiftShmAdmitLedger) == PG_CACHE_LINE_SIZE, "admission ledger occupies one cache line");

static SiftShmAdmitLedger *ledger;
static bool ledger_tried;
static int64 local_admitted;
static Size local_backend_cache;
static void (*cache_reclaim)(void);
static bool exit_registered;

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
static int	before_exit_generation;
static bool shm_exiting;

static void return_credits(int code, Datum arg);
static void atomic_sub_sat(pg_atomic_uint64 *v, Size bytes);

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

static void
max_server_memory_assign(int newval, void *extra)
{
	Size		new_limit = newval > 0 ? (Size) newval * 1024 : 0;

	if (local_backend_cache == 0)
		return;
	if (new_limit == 0)
	{
		if (ledger != NULL)
			atomic_sub_sat(&ledger->committed, local_backend_cache);
		local_backend_cache = 0;
		return;
	}
	if ((local_backend_cache > new_limit ||
		 (ledger != NULL && (Size) pg_atomic_read_u64(&ledger->committed) > new_limit)) &&
		cache_reclaim != NULL)
		cache_reclaim();
}

void
sift_shm_budget_define_gucs(void)
{
	DefineCustomIntVariable("sift.shared_cache_kb",
							"Deprecated no-op (kept for configuration compatibility; pg_sift uses PostgreSQL shared_buffers and backend-local caches).",
							NULL,
							&sift_shared_cache_kb, 0, 0, MAX_KILOBYTES,
							PGC_SIGHUP, GUC_UNIT_KB, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.max_server_memory_usage",
							"Cluster-wide memory admission cap across per-backend caches and operators (0: unbounded).",
							"Triggers spill/backpressure above 80% and refuses new cache growth at 100% before OOM.",
							&sift_max_server_memory_usage, 0, 0, MAX_KILOBYTES,
							PGC_SUSET, GUC_UNIT_KB, NULL, max_server_memory_assign, NULL);
#ifdef SIFT_TESTING
	DefineCustomBoolVariable("sift.enable_shared_cache",
							 "Testing no-op (shared cache tier removed).",
							 NULL, &sift_enable_shared_cache, false,
							 PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
#endif
}

static SiftShmAdmitLedger *
ledger_base(void *raw)
{
	return (SiftShmAdmitLedger *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
}

static void
ledger_init(SIFT_DSM_INIT_ARGS)
{
	SiftShmAdmitLedger *l = ledger_base(ptr);

	pg_atomic_init_u64(&l->committed, 0);
	pg_atomic_init_u64(&l->admit_spills, 0);
	pg_atomic_init_u64(&l->admit_denials, 0);
}

static SiftShmAdmitLedger *
ledger_get(void)
{
	if (!ledger_tried)
	{
		/* MEM[MEM-SHM-02]: DSM admission ledger sift_shm_admit_1 (fixed; 1 cache line) */
		void	   *raw = sift_dsm_try_warm(LEDGER_NAME, sizeof(SiftShmAdmitLedger) + PG_CACHE_LINE_SIZE, ledger_init, false);

		ledger_tried = true;
		if (raw != NULL)
			ledger = ledger_base(raw);
	}
	return ledger;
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

static void
return_credits(int code, Datum arg)
{
	if (ledger == NULL)
		return;
	if (local_admitted > 0)
	{
		atomic_sub_sat(&ledger->committed, (Size) local_admitted);
		local_admitted = 0;
	}
	if (DatumGetBool(arg) && local_backend_cache > 0)
	{
		atomic_sub_sat(&ledger->committed, local_backend_cache);
		local_backend_cache = 0;
	}
}

static void
budget_xact_end(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_ABORT ||
		event == XACT_EVENT_PARALLEL_COMMIT || event == XACT_EVENT_PARALLEL_ABORT || event == XACT_EVENT_PREPARE)
		return_credits(0, BoolGetDatum(sift_shm_server_memory_limit() == 0));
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

Size
sift_shm_server_memory_limit(void)
{
	/* Deprecated no-op GUCs kept for configuration and test compatibility. */
	(void) sift_shared_cache_kb;
#ifdef SIFT_TESTING
	(void) sift_enable_shared_cache;
#endif
	return sift_max_server_memory_usage > 0 ? (Size) sift_max_server_memory_usage * 1024 : 0;
}

Size
sift_shm_server_memory_used(void)
{
	SiftShmAdmitLedger *l = ledger_get();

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

static bool
reserve_bytes(Size bytes, Size limit, bool count_denial)
{
	SiftShmAdmitLedger *l;
	uint64		after;

	l = ledger_get();
	if (l == NULL)
		return false;
	ensure_exit_hooks();
	if (!take_bytes(&l->committed, bytes, limit, &after))
	{
		if (count_denial)
			pg_atomic_fetch_add_u64(&l->admit_denials, 1);
		return false;
	}
	if (after >= (limit / 100) * ADMIT_SOFT_PCT)
		pg_atomic_fetch_add_u64(&l->admit_spills, 1);
	return true;
}

void
sift_shm_register_cache_reclaim(void (*fn)(void))
{
	cache_reclaim = fn;
}

bool
sift_shm_mem_admit(Size bytes)
{
	const Size limit = sift_shm_server_memory_limit();

	if (limit == 0 || bytes == 0)
		return true;
	if (cache_reclaim != NULL && local_backend_cache > 0)
	{
		if (!reserve_bytes(bytes, limit, false))
		{
			cache_reclaim();
			if (!reserve_bytes(bytes, limit, true))
				return false;
		}
	}
	else if (!reserve_bytes(bytes, limit, true))
		return false;
	local_admitted += (int64) bytes;
	return true;
}

#ifdef SIFT_TESTING
Size
sift_shm_mem_admitted(void)
{
	return (Size) Max(local_admitted, 0);
}

Size
sift_shm_backend_cache_reserved(void)
{
	return local_backend_cache;
}
#endif

void
sift_shm_mem_release(Size bytes)
{
	SiftShmAdmitLedger *l;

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
sift_shm_backend_cache_reserve(Size bytes)
{
	const Size limit = sift_shm_server_memory_limit();

	if (limit == 0)
		bytes = 0;
	if (bytes > local_backend_cache && !reserve_bytes(bytes - local_backend_cache, limit, true))
		return false;
	if (bytes < local_backend_cache && ledger != NULL)
		atomic_sub_sat(&ledger->committed, local_backend_cache - bytes);
	local_backend_cache = bytes;
	return true;
}
