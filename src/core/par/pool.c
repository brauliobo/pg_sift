/*
 * core/par/pool.c - bounded cluster-aware compute thread pool (core/par/pool.h).
 *
 * Replaces single-atomic global lease contention and unbounded per-backend thread buildup across
 * 200-500 sessions with:
 *   1. 16 cache-line-aligned sharded busy counters (bounded by max_parallel_workers),
 *   2. a cluster-wide live OS thread cap (Max(max_parallel_workers * 2, 16)) with reap_epoch
 *      signaling and adaptive idle retirement (45s -> 1s -> immediate on reap_epoch), and
 *   3. compact 512 KB worker stacks.
 */
#include "postgres.h"

#include <errno.h>
#include <pthread.h>
#include <signal.h>

#include "access/parallel.h"
#include "miscadmin.h"
#include "optimizer/cost.h"
#include "port/atomics.h"
#include "storage/ipc.h"
#include "storage/proc.h"

#include "col/compress.h"
#include "core/shm/dsmreg.h"
#include "core/maint/sched.h"
#include "core/par/pool.h"
#include "core/shm/budget.h"
#include "core/sift.h"

#ifdef SIFT_TESTING
#include "fmgr.h"
#endif

#define POOL_STACK_BYTES		(512 * 1024)
#define POOL_IDLE_SECONDS		45
#define POOL_PRESSURE_IDLE_SEC	1
#define PAR_LEASE_SHARDS		16U
#define LEASE_NAME				"sift_par_helpers_2"
#define POOL_WAIT_POLL_NS	(10 * 1000 * 1000L)

#ifdef SIFT_TESTING
static int idle_seconds = POOL_IDLE_SECONDS;
#else
#define idle_seconds POOL_IDLE_SECONDS
#endif

static const int fault_signals[] = {SIGSEGV, SIGBUS, SIGFPE, SIGILL, SIGABRT, SIGSYS, SIGTRAP};

typedef struct PoolWorker
{
	pthread_cond_t work;
	int			id;
	bool		spawned;
	bool		initialized;
	bool		retiring;
	bool		counted_live;
} PoolWorker;

typedef struct SiftParPool
{
	pthread_mutex_t mu;
	pthread_cond_t cv_done;
	bool		cv_done_init;
	PoolWorker worker[SIFT_PAR_MAX_THREADS - 1];
	int			live;
	int			leased;			/* helpers of the job in flight, taken from sharded cluster lease */
	int			lease_shard;
	bool		exit_registered;
	bool		shutdown;
	uint64		epoch;
	SiftParJobFn fn;
	SiftParStopFn stop;
	void	   *ctx;
	int			active_n;
	int			finished_n;
	bool		busy;
} SiftParPool;

static SiftParPool pool = {.mu = PTHREAD_MUTEX_INITIALIZER};

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftParLeaseShard
{
	pg_atomic_uint32 busy;
} SiftParLeaseShard;

/* Cluster-wide sharded compute helper accounting + live OS thread ceiling */
typedef struct SiftParLease
{
	SiftParLeaseShard shard[PAR_LEASE_SHARDS];
	pg_atomic_uint32 live_threads pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint32 reap_epoch;
} SiftParLease;

static SiftParLease *lease;
static bool lease_tried;

static void
lease_init(SIFT_DSM_INIT_ARGS)
{
	SiftParLease *l = (SiftParLease *) TYPEALIGN(PG_CACHE_LINE_SIZE, ptr);

	for (uint32 i = 0; i < PAR_LEASE_SHARDS; i++)
		pg_atomic_init_u32(&l->shard[i].busy, 0);
	pg_atomic_init_u32(&l->live_threads, 0);
	pg_atomic_init_u32(&l->reap_epoch, 0);
}

static SiftParLease *
lease_get(void)
{
	if (!lease_tried)
	{
		/* MEM[MEM-SHM-27]: DSM sharded compute thread pool lease + cluster live thread cap */
		void	   *raw = sift_dsm_try(LEASE_NAME, sizeof(SiftParLease) + PG_CACHE_LINE_SIZE, lease_init);

		lease_tried = true;
		if (raw != NULL)
			lease = (SiftParLease *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
	}
	return lease;
}

static inline uint32
lease_total_busy(SiftParLease *l)
{
	uint32		sum = 0;

	for (uint32 i = 0; i < PAR_LEASE_SHARDS; i++)
		sum += pg_atomic_read_u32(&l->shard[i].busy);
	return sum;
}

static inline uint32
cluster_live_cap(void)
{
	int			cap = Max(max_parallel_workers * 2, 16);

	return (uint32) cap;
}

/* Reserve up to `want` active compute credits on this backend's shard without exceeding max_parallel_workers */
static int
lease_take(int want, int *out_shard)
{
	SiftParLease *l = lease_get();
	uint32		sh = ((uint32) MyProcNumber) & (PAR_LEASE_SHARDS - 1);
	uint32		busy;
	int			got;

	*out_shard = (int) sh;
	if (l == NULL || max_parallel_workers <= 0)
		return 0;
	busy = lease_total_busy(l);
	got = Min(want, Max(max_parallel_workers - (int) busy, 0));
	if (got <= 0)
		return 0;
	pg_atomic_fetch_add_u32(&l->shard[sh].busy, (uint32) got);
	pg_memory_barrier();
	busy = lease_total_busy(l);
	if ((int) busy > max_parallel_workers)
	{
		int			excess = Min(got, (int) busy - max_parallel_workers);

		pg_atomic_fetch_sub_u32(&l->shard[sh].busy, (uint32) excess);
		got -= excess;
	}
	return got;
}

static void
lease_give(int sh, int n)
{
	if (n > 0 && lease != NULL)
		pg_atomic_fetch_sub_u32(&lease->shard[sh & (PAR_LEASE_SHARDS - 1)].busy, (uint32) n);
}

static bool
live_thread_reserve(void)
{
	SiftParLease *l = lease_get();
	uint32		cap = cluster_live_cap();
	uint32		cur;

	if (l == NULL)
		return true;
	cur = pg_atomic_read_u32(&l->live_threads);
	for (;;)
	{
		if (cur >= cap)
		{
			/* Signal idle helpers in other sessions to retire promptly */
			pg_atomic_fetch_add_u32(&l->reap_epoch, 1);
			return false;
		}
		if (pg_atomic_compare_exchange_u32(&l->live_threads, &cur, cur + 1))
			return true;
	}
}

static void
live_thread_release(void)
{
	if (lease != NULL)
		pg_atomic_fetch_sub_u32(&lease->live_threads, 1);
}

bool
sift_par_pool_usable(void)
{
	/*
	 * Non-parallel background workers (e.g. async maintenance) run under the
	 * postmaster with a single main thread: pool_create() masks all non-fault
	 * signals in helpers so SIGTERM/SIGHUP/SIGUSR1/SIGINT/SIGALRM stay on the
	 * main thread, and before_shmem_exit/on_proc_exit drain and join helpers
	 * before exit. Exclude PG parallel workers to avoid nested parallelism.
	 */
	return IsUnderPostmaster && !pool.shutdown &&
		(MyBackendType == B_BACKEND || MyBackendType == B_BG_WORKER) &&
		!IsParallelWorker();
}

int
sift_par_pool_threads(void)
{
	if (!sift_par_pool_usable() || pool.busy || !sift_parallel_scan || max_parallel_workers <= 0)
		return 1;
	return Min(max_parallel_workers_per_gather, Min(max_parallel_workers, SIFT_PAR_MAX_THREADS - 1)) + 1;
}

static int
effective_idle_seconds(void)
{
	if (idle_seconds == 0)
		return 0;
	if (lease != NULL && pg_atomic_read_u32(&lease->live_threads) > (uint32) Max(max_parallel_workers, 1))
		return Min(idle_seconds, POOL_PRESSURE_IDLE_SEC);
	return idle_seconds;
}

static void *
pool_main(void *p)
{
	PoolWorker *worker = p;
	const int	id = worker->id;
	uint64		seen = 0;

	sift_colz_thread_init();
	pthread_mutex_lock(&pool.mu);
	for (;;)
	{
		SiftParJobFn fn;
		void	   *ctx;
		struct timespec until;
		uint32		reap_seen = lease != NULL ? pg_atomic_read_u32(&lease->reap_epoch) : 0;
		int			rc = 0;
		int			wait_sec = effective_idle_seconds();

		clock_gettime(CLOCK_REALTIME, &until);
		until.tv_sec += wait_sec;
		while (!pool.shutdown && !(pool.busy && pool.epoch != seen && id < pool.active_n) && rc != ETIMEDOUT)
		{
			if (lease != NULL && pg_atomic_read_u32(&lease->reap_epoch) != reap_seen)
			{
				rc = ETIMEDOUT;
				break;
			}
			rc = pthread_cond_timedwait(&worker->work, &pool.mu, &until);
		}
		if (pool.shutdown || !(pool.busy && pool.epoch != seen && id < pool.active_n))
			break;
		seen = pool.epoch;
		fn = pool.fn;
		ctx = pool.ctx;
		pthread_mutex_unlock(&pool.mu);
		fn(id, ctx);
		pthread_mutex_lock(&pool.mu);
		if (++pool.finished_n == pool.active_n - 1)
			pthread_cond_signal(&pool.cv_done);
	}
	worker->retiring = true;
	pthread_mutex_unlock(&pool.mu);
	sift_colz_thread_fini();
	pthread_mutex_lock(&pool.mu);
	if (worker->counted_live)
	{
		live_thread_release();
		worker->counted_live = false;
	}
	worker->spawned = false;
	worker->retiring = false;
	if (--pool.live == 0)
		pthread_cond_signal(&pool.cv_done);
	pthread_mutex_unlock(&pool.mu);
	return NULL;
}

static void
pool_init_cv_done(void)
{
	if (pool.cv_done_init)
		return;
#ifdef __APPLE__
	pthread_cond_init(&pool.cv_done, NULL);
#else
	pthread_condattr_t attr;

	pthread_condattr_init(&attr);
	pthread_condattr_setclock(&attr, CLOCK_MONOTONIC);
	pthread_cond_init(&pool.cv_done, &attr);
	pthread_condattr_destroy(&attr);
#endif
	pool.cv_done_init = true;
}

static void
pool_wait(bool check_interrupts)
{
	bool		stopped = false;
	int			leased;

	pthread_mutex_lock(&pool.mu);
	pool_init_cv_done();
	while (pool.finished_n < pool.active_n - 1)
	{
#ifdef __APPLE__
		struct timespec delay = {.tv_nsec = POOL_WAIT_POLL_NS};

		(void) pthread_cond_timedwait_relative_np(&pool.cv_done, &pool.mu, &delay);
#else
		struct timespec until;
		int64		ns;

		clock_gettime(CLOCK_MONOTONIC, &until);
		ns = (int64) until.tv_sec * 1000000000LL + until.tv_nsec + POOL_WAIT_POLL_NS;
		until.tv_sec = ns / 1000000000LL;
		until.tv_nsec = ns % 1000000000LL;
		(void) pthread_cond_timedwait(&pool.cv_done, &pool.mu, &until);
#endif
		if (check_interrupts && InterruptHoldoffCount == 0 &&
			((QueryCancelPending && QueryCancelHoldoffCount == 0) || ProcDiePending) &&
			!stopped && pool.finished_n < pool.active_n - 1)
		{
			SiftParStopFn stop = pool.stop;
			void	   *ctx = pool.ctx;

			stopped = true;
			if (stop != NULL)
			{
				pthread_mutex_unlock(&pool.mu);
				stop(ctx);
				pthread_mutex_lock(&pool.mu);
			}
		}
	}
	pool.busy = false;
	leased = pool.leased;
	pool.leased = 0;
	pthread_mutex_unlock(&pool.mu);
	lease_give(pool.lease_shard, leased);
	sift_maint_aux_workers(-leased);
	if (check_interrupts)
		CHECK_FOR_INTERRUPTS();
}

static void
pool_stop_all(void)
{
	pthread_mutex_lock(&pool.mu);
	pool_init_cv_done();
	pool.shutdown = true;
	for (int i = 0; i < lengthof(pool.worker); i++)
		if (pool.worker[i].spawned)
			pthread_cond_signal(&pool.worker[i].work);
	while (pool.live > 0)
		pthread_cond_wait(&pool.cv_done, &pool.mu);
	pthread_mutex_unlock(&pool.mu);
}

/* before_shmem_exit callbacks run last registered first: stop any running job and retire all helper threads while DSM is still attached */
static void
pool_drain(int code, Datum arg)
{
	if (pool.busy)
	{
		pool.stop(pool.ctx);
		pool_wait(false);
	}
	pool_stop_all();
	lease = NULL;
}

static void
pool_exit(int code, Datum arg)
{
	pool_stop_all();
}

static void
pool_fork_prepare(void)
{
	pthread_mutex_lock(&pool.mu);
}

static void
pool_fork_parent(void)
{
	pthread_mutex_unlock(&pool.mu);
}

static void
pool_fork_child(void)
{
	pool.mu = (pthread_mutex_t) PTHREAD_MUTEX_INITIALIZER;
	pool.cv_done_init = false;
	memset(pool.worker, 0, sizeof(pool.worker));
	pool.live = 0;
	pool.leased = 0;
	pool.active_n = 0;
	pool.finished_n = 0;
	pool.busy = false;
}

/* Makes up to `helpers` threads, bounded by the cluster-wide live thread cap */
static int
pool_create(int helpers)
{
	pthread_attr_t attr;
	sigset_t	mask,
				old;
	int			n = 0;

	while (n < helpers && pool.worker[n].spawned && !pool.worker[n].retiring)
		n++;
	if (n == helpers || pool.worker[n].retiring || pthread_attr_init(&attr) != 0)
		return n;
	if (pthread_attr_setstacksize(&attr, POOL_STACK_BYTES) == 0 && pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED) == 0)
	{
		sigfillset(&mask);
		for (size_t i = 0; i < lengthof(fault_signals); i++)
			sigdelset(&mask, fault_signals[i]);
		pthread_sigmask(SIG_SETMASK, &mask, &old);
		for (; n < helpers; n++)
		{
			PoolWorker *w = &pool.worker[n];
			pthread_t	thread;

			if (w->retiring)
				break;
			if (w->spawned)
				continue;
			w->id = n + 1;
			if (!w->initialized)
			{
				if (pthread_cond_init(&w->work, NULL) != 0)
					break;
				w->initialized = true;
			}
			if (!live_thread_reserve())
				break;
			w->counted_live = true;
			if (pthread_create(&thread, &attr, pool_main, w) != 0)
			{
				w->counted_live = false;
				live_thread_release();
				break;
			}
			w->spawned = true;
			pool.live++;
		}
		pthread_sigmask(SIG_SETMASK, &old, NULL);
	}
	pthread_attr_destroy(&attr);
	return n;
}

static void
pool_register(void)
{
	if (!pool.exit_registered)
	{
		sift_shm_register_before_exit(pool_drain, 0);
		on_proc_exit(pool_exit, 0);
		pthread_atfork(pool_fork_prepare, pool_fork_parent, pool_fork_child);
		pool.exit_registered = true;
	}
}

void
sift_par_pool_start(int nthreads, SiftParJobFn fn, SiftParStopFn stop, void *ctx)
{
	int			helpers,
				sh = 0;

	Assert(sift_par_pool_usable() && !pool.busy && nthreads >= 2 && nthreads <= SIFT_PAR_MAX_THREADS);
	helpers = lease_take(nthreads - 1, &sh);
	if (helpers > 0)
		pool_register();
	pthread_mutex_lock(&pool.mu);
	pool_init_cv_done();
	pool.lease_shard = sh;
#ifdef SIFT_TESTING
	const int	before = pool.live;
#endif
	pool.leased = helpers > 0 ? pool_create(helpers) : 0;
#ifdef SIFT_TESTING
	const int	spawned = pool.live - before;
#endif
	lease_give(sh, helpers - pool.leased);
	pool.fn = fn;
	pool.stop = stop;
	pool.ctx = ctx;
	pool.active_n = pool.leased + 1;
	pool.finished_n = 0;
	pool.epoch++;
	pool.busy = true;
	for (int i = 0; i < pool.leased; i++)
		pthread_cond_signal(&pool.worker[i].work);
	pthread_mutex_unlock(&pool.mu);
	sift_maint_aux_workers(pool.leased);
#ifdef SIFT_TESTING
	if (spawned > 0)
		elog(DEBUG1, "sift test: spawned %d pthread helpers", spawned);
#endif
}

void
sift_par_pool_wait(void)
{
	pool_wait(true);
}

void
sift_par_pool_drain(void)
{
	pool_wait(false);
}

bool
sift_par_pool_busy(void)
{
	return pool.busy;
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_par_pool_idle);

static void
idle_job(int worker, void *arg)
{
	pg_atomic_fetch_add_u32((pg_atomic_uint32 *) arg, 1);
}

static void
idle_stop(void *arg)
{
}

Datum
sift_test_par_pool_idle(PG_FUNCTION_ARGS)
{
	pg_atomic_uint32 jobs;
	bool		retired = true;

	pg_atomic_init_u32(&jobs, 0);
	pthread_mutex_lock(&pool.mu);
	idle_seconds = 0;
	pthread_mutex_unlock(&pool.mu);
	for (int i = 0; i < 3 && retired; i++)
	{
		int			rc = 0;

		sift_par_pool_start(2, idle_job, idle_stop, &jobs);
		sift_par_pool_wait();
		pthread_mutex_lock(&pool.mu);
#ifdef __APPLE__
		while (pool.live > 0 && rc != ETIMEDOUT)
		{
			struct timespec delay = {.tv_sec = 1};

			rc = pthread_cond_timedwait_relative_np(&pool.cv_done, &pool.mu, &delay);
		}
#else
		{
			struct timespec until;

			clock_gettime(CLOCK_MONOTONIC, &until);
			until.tv_sec++;
			while (pool.live > 0 && rc != ETIMEDOUT)
				rc = pthread_cond_timedwait(&pool.cv_done, &pool.mu, &until);
		}
#endif
		retired = pool.live == 0;
		pthread_mutex_unlock(&pool.mu);
	}
	pthread_mutex_lock(&pool.mu);
	idle_seconds = POOL_IDLE_SECONDS;
	pthread_mutex_unlock(&pool.mu);
	PG_RETURN_BOOL(retired && pg_atomic_read_u32(&jobs) == 3);
}
#endif
