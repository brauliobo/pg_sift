/*
 * core/par/pool.c - the compute threads of a backend (core/par/pool.h).
 *
 * The pool is one static block: its threads are made with every signal blocked but the ones the hardware raises in the thread that faults (the mask is inherited, the backend thread gets its own
 * back at once), so a signal of the server is never taken by one of them. Idle helpers exit and on_proc_exit waits for any that remain,
 * so a backend leaves no thread behind, and a process forked from the backend (a program, a procedural language) starts with an idle pool of its own.
 *
 * The helpers that run a job are leased from a counter of the server (a table of the dynamic shared memory registry), at most max_parallel_workers for all the backends together, and given
 * back when the job is waited for: a backend that finds them taken, or that cannot make a thread (the limit of the processes of the system), runs its job on the helpers it has, or alone.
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

#include "col/compress.h"
#include "core/shm/dsmreg.h"
#include "core/par/pool.h"
#include "core/sift.h"

#ifdef SIFT_TESTING
#include "fmgr.h"
#endif

#define POOL_STACK_BYTES	(1024 * 1024)
#define POOL_IDLE_SECONDS	45
#define POOL_WAIT_POLL_NS	(10 * 1000 * 1000L)

#ifdef SIFT_TESTING
static int idle_seconds = POOL_IDLE_SECONDS;
#else
#define idle_seconds POOL_IDLE_SECONDS
#endif
#define LEASE_NAME			"sift_par_helpers"

static const int fault_signals[] = {SIGSEGV, SIGBUS, SIGFPE, SIGILL, SIGABRT, SIGSYS, SIGTRAP};

typedef struct PoolWorker
{
	pthread_cond_t work;
	int id;
	bool spawned;
	bool initialized;
	bool retiring;
} PoolWorker;

typedef struct SiftParPool
{
	pthread_mutex_t mu;
	pthread_cond_t cv_done;
	bool		cv_done_init;
	PoolWorker worker[SIFT_PAR_MAX_THREADS - 1];
	int			live;
	int			leased;			/* the helpers of the job in flight, taken from the counter of the server */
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

static SiftParPool pool = {.mu = PTHREAD_MUTEX_INITIALIZER,.cv_done = PTHREAD_COND_INITIALIZER};


/* The helpers that run a job in a backend of the server, all backends together */
typedef struct SiftParLease
{
	pg_atomic_uint32 busy;
} SiftParLease;

static SiftParLease *lease;
static bool lease_tried;

static void
lease_init(SIFT_DSM_INIT_ARGS)
{
	pg_atomic_init_u32(&((SiftParLease *) ptr)->busy, 0);
}

/* Up to want helpers of what max_parallel_workers leaves to the server; none when the counter cannot be had */
static int
lease_take(int want)
{
	uint32		busy;

	if (!lease_tried)
	{
		lease = sift_dsm_try(LEASE_NAME, sizeof(SiftParLease), lease_init);
		lease_tried = true;
	}
	if (lease == NULL)
		return 0;
	busy = pg_atomic_read_u32(&lease->busy);
	for (;;)
	{
		const int	got = Min(want, Max(max_parallel_workers - (int) busy, 0));

		if (got == 0 || pg_atomic_compare_exchange_u32(&lease->busy, &busy, busy + got))
			return got;
	}
}

static void
lease_give(int n)
{
	if (n > 0)
		pg_atomic_fetch_sub_u32(&lease->busy, n);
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

static void *
pool_main(void *p)
{
	PoolWorker *worker = p;
	const int	id = worker->id;
	uint64		seen = 0;

	pthread_mutex_lock(&pool.mu);
	for (;;)
	{
		SiftParJobFn fn;
		void	   *ctx;
		struct timespec until;
		int rc = 0;

		clock_gettime(CLOCK_REALTIME, &until);
		until.tv_sec += idle_seconds;
		while (!pool.shutdown && !(pool.busy && pool.epoch != seen && id < pool.active_n) && rc != ETIMEDOUT)
			rc = pthread_cond_timedwait(&worker->work, &pool.mu, &until);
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

		clock_gettime(CLOCK_MONOTONIC, &until);
		until.tv_nsec += POOL_WAIT_POLL_NS;
		if (until.tv_nsec >= 1000000000L)
		{
			until.tv_sec += 1;
			until.tv_nsec -= 1000000000L;
		}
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
	lease_give(leased);
	if (check_interrupts)
		CHECK_FOR_INTERRUPTS();
}

/* before_shmem_exit callbacks run last registered first: this one stops the job before ShutdownPostgres frees the memory the threads work in */
static void
pool_drain(int code, Datum arg)
{
	if (!pool.busy)
		return;
	pool.stop(pool.ctx);
	pool_wait(false);
}

static void
pool_exit(int code, Datum arg)
{
	pthread_mutex_lock(&pool.mu);
	pool.shutdown = true;
	for (int i = 0; i < lengthof(pool.worker); i++)
		if (pool.worker[i].spawned)
			pthread_cond_signal(&pool.worker[i].work);
	while (pool.live > 0)
		pthread_cond_wait(&pool.cv_done, &pool.mu);
	pthread_mutex_unlock(&pool.mu);
}

/* A forked process has none of the threads of the pool: its pool is idle, and the lock a thread of the parent held at the fork is free */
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
	pool.cv_done = (pthread_cond_t) PTHREAD_COND_INITIALIZER;
	pool.cv_done_init = false;
	memset(pool.worker, 0, sizeof(pool.worker));
	pool.live = 0;
	pool.leased = 0;
	pool.active_n = 0;
	pool.finished_n = 0;
	pool.busy = false;
}

/* Makes the helpers up to helpers, or as many as the system lets the process have */
static int
pool_create(int helpers)
{
	pthread_attr_t attr;
	sigset_t	mask,
				old;
	int n = 0;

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
			pthread_t thread;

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
			if (pthread_create(&thread, &attr, pool_main, w) != 0)
				break;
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
		before_shmem_exit(pool_drain, 0);
		on_proc_exit(pool_exit, 0);
		pthread_atfork(pool_fork_prepare, pool_fork_parent, pool_fork_child);
		pool.exit_registered = true;
	}
}

void
sift_par_pool_start(int nthreads, SiftParJobFn fn, SiftParStopFn stop, void *ctx)
{
	int			helpers;

	Assert(sift_par_pool_usable() && !pool.busy && nthreads >= 2 && nthreads <= SIFT_PAR_MAX_THREADS);
	helpers = lease_take(nthreads - 1);
	if (helpers > 0)
		pool_register();
	pthread_mutex_lock(&pool.mu);
	pool_init_cv_done();
	pool.leased = helpers > 0 ? pool_create(helpers) : 0;
	lease_give(helpers - pool.leased);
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
	bool retired = true;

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
