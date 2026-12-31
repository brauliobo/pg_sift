/*
 * core/par/pool.c - core/par: the shared bound, the pool, and the morsel driver, on four threads that the trap shim flags as workers (no palloc, no ereport).
 */
#include "postgres.h"

#include <math.h>
#include <sys/wait.h>
#include <unistd.h>

#include "core/cpu.h"
#include "core/scan_types.h"
#include "core/sift.h"
#include "miscadmin.h"
#include "agg/par/host.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"

#define WORKERS		4

static uint64
mix(uint64 i)
{
	return sift_fmix64(i + 1);
}

static void
test_bound_keys(void)
{
	static const int64 vals[] = {INT64_MIN, -5, -1, 0, 1, 7, INT64_MAX};
	static const float fl[] = {-INFINITY, -1e30f, -2.5f, -0.0f, 0.0f, 1e-30f, 3.5f, 1e30f, INFINITY};
	SiftAtomicBound b;

	for (int i = 1; i < 7; i++)
		SIFT_CHECK(sift_bound_key_i64(vals[i - 1], true) < sift_bound_key_i64(vals[i], true) &&
			  sift_bound_key_i64(vals[i - 1], false) > sift_bound_key_i64(vals[i], false));
	for (int i = 1; i < 9; i++)
		SIFT_CHECK(sift_bound_key_f32(fl[i - 1]) <= sift_bound_key_f32(fl[i]));
	for (int i = 0; i < 9; i++)
		SIFT_CHECK(sift_bound_f32(sift_bound_key_f32(fl[i])) == fl[i]);
	sift_bound_init(&b, 10);
	sift_bound_raise(&b, 5);
	SIFT_CHECK(sift_bound_load(&b) == 10);
	sift_bound_raise(&b, 11);
	SIFT_CHECK(sift_bound_load(&b) == 11);
}

/* ---- pool: jobs on helper threads that have every signal blocked, cancel, the drain of a FATAL exit, the end of the threads ---- */

extern int	max_parallel_workers_per_gather;
extern bool sift_parallel_scan;
extern bool IsUnderPostmaster;
extern int	ParallelWorkerNumber;

typedef struct PoolJob
{
	atomic_int	ran[SIFT_PAR_MAX_THREADS];
	atomic_int	stop;
	atomic_int	started;
	atomic_int	blocked;
	atomic_int	faults_open;
} PoolJob;

static const int fault_signals[] = {SIGSEGV, SIGBUS, SIGFPE, SIGILL, SIGABRT, SIGSYS, SIGTRAP};

static bool
faults_unblocked(const sigset_t *cur)
{
	for (size_t i = 0; i < sizeof(fault_signals) / sizeof(fault_signals[0]); i++)
		if (sigismember(cur, fault_signals[i]))
			return false;
	return true;
}

static void
job_count(int worker, void *ctx)
{
	PoolJob    *j = ctx;
	sigset_t	cur;

	sift_test_in_worker = true;
	pthread_sigmask(SIG_BLOCK, NULL, &cur);
	if (sigismember(&cur, SIGINT) && sigismember(&cur, SIGTERM) && sigismember(&cur, SIGUSR1) && sigismember(&cur, SIGALRM))
		atomic_fetch_add(&j->blocked, 1);
	if (faults_unblocked(&cur))
		atomic_fetch_add(&j->faults_open, 1);
	atomic_fetch_add(&j->ran[worker], 1);
}

static void
job_spin(int worker, void *ctx)
{
	PoolJob    *j = ctx;

	sift_test_in_worker = true;
	atomic_fetch_add(&j->started, 1);
	while (!atomic_load(&j->stop))
		;
	atomic_fetch_add(&j->ran[worker], 1);
}

static void
job_stop(void *ctx)
{
	atomic_store(&((PoolJob *) ctx)->stop, 1);
}

static void
test_pool_threads(void)
{
	max_parallel_workers_per_gather = 3;
	SIFT_CHECK(sift_par_pool_usable() && sift_par_pool_threads() == 4);
	max_parallel_workers_per_gather = 0;
	SIFT_CHECK(sift_par_pool_threads() == 1);
	max_parallel_workers_per_gather = SIFT_PAR_MAX_THREADS;
	max_parallel_workers = SIFT_PAR_MAX_THREADS;
	SIFT_CHECK(sift_par_pool_threads() == SIFT_PAR_MAX_THREADS);
	max_parallel_workers = 64;
	ParallelWorkerNumber = 0;
	SIFT_CHECK(!sift_par_pool_usable() && sift_par_pool_threads() == 1);
	ParallelWorkerNumber = -1;
	IsUnderPostmaster = false;
	SIFT_CHECK(!sift_par_pool_usable() && sift_par_pool_threads() == 1);
	IsUnderPostmaster = true;
	max_parallel_workers_per_gather = 3;
}

/* the settings that turn parallelism down turn the threads of the backend down: no worker may run, none is made */
static void
test_pool_settings(void)
{
	max_parallel_workers_per_gather = 8;
	sift_parallel_scan = false;
	SIFT_CHECK(sift_par_pool_threads() == 1);
	sift_parallel_scan = true;
	max_parallel_workers = 0;
	SIFT_CHECK(sift_par_pool_threads() == 1);
	max_parallel_workers = 2;
	SIFT_CHECK(sift_par_pool_threads() == 3);
	max_parallel_workers = 64;
	SIFT_CHECK(sift_par_pool_threads() == 9);
	max_parallel_workers_per_gather = 3;
}

/* the signals the hardware raises in the thread that faults are never blocked in a thread of the pool: blocking them is undefined, and a fault would hang or take the process without a report */
static void
test_pool_faults(void)
{
	static PoolJob j;

	for (int n = 2; n <= 4; n++)
	{
		memset(&j, 0, sizeof(j));
		sift_par_pool_start(n, job_count, job_stop, &j);
		sift_par_pool_wait();
		SIFT_CHECK(atomic_load(&j.faults_open) == n - 1);
	}
}

/* a job in flight owns the pool: what runs on the leader meanwhile (an operator's callback) gets one thread, never a second job */
static void
test_pool_nested(void)
{
	static PoolJob j;

	memset(&j, 0, sizeof(j));
	sift_par_pool_start(4, job_spin, job_stop, &j);
	SIFT_CHECK(sift_par_pool_threads() == 1);
	job_stop(&j);
	sift_par_pool_wait();
	SIFT_CHECK(sift_par_pool_threads() == 4);
}

/* a process forked while the pool has threads (COPY ... PROGRAM, a procedural language) has none of them: its pool is idle, and makes its own */
#ifndef __SANITIZE_THREAD__
static void
test_pool_fork(void)
{
	static PoolJob j;
	int			status;
	pid_t		pid;

	memset(&j, 0, sizeof(j));
	sift_par_pool_start(4, job_spin, job_stop, &j);
	while (atomic_load(&j.started) < 3)
		;
	pid = fork();
	SIFT_CHECK(pid >= 0);
	if (pid == 0)
	{
		alarm(20);
		memset(&j, 0, sizeof(j));
		SIFT_CHECK(!sift_par_pool_busy());
		sift_par_pool_start(3, job_count, job_stop, &j);
		sift_par_pool_wait();
		SIFT_CHECK(atomic_load(&j.ran[1]) == 1 && atomic_load(&j.ran[2]) == 1);
		par_host_before_shmem_exit();
		par_host_proc_exit();
		_exit(0);
	}
	job_stop(&j);
	sift_par_pool_wait();
	SIFT_CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
#endif

/* a process at its limit of threads runs the job on the helpers it has: the pool degrades, the statement goes on */
static void
start_short(void *arg)
{
	sift_par_pool_start(4, job_count, job_stop, arg);
	sift_par_pool_wait();
}

static void
test_pool_eagain(void)
{
	static PoolJob j;

	memset(&j, 0, sizeof(j));
	sift_test_threads_left = 1;
	SIFT_CHECK(pgshim_try(start_short, &j));
	sift_test_threads_left = -1;
	SIFT_CHECK(atomic_load(&j.ran[1]) == 1 && atomic_load(&j.ran[2]) == 0 && atomic_load(&j.ran[3]) == 0 && !sift_par_pool_busy());
	memset(&j, 0, sizeof(j));
	start_short(&j);
	SIFT_CHECK(atomic_load(&j.ran[1]) == 1 && atomic_load(&j.ran[2]) == 1 && atomic_load(&j.ran[3]) == 1);
}

/* the helpers of all the backends of a server are at most max_parallel_workers: a backend that finds them taken runs its job with the ones left, or alone */
#ifndef __SANITIZE_THREAD__
static int
ran_helpers(const PoolJob *j)
{
	int			n = 0;

	for (int w = 1; w < SIFT_PAR_MAX_THREADS; w++)
		n += atomic_load(&j->ran[w]);
	return n;
}

static bool
other_backend_runs(int nthreads, int helpers)
{
	static PoolJob j;
	int			status;
	pid_t		pid = fork();

	SIFT_CHECK(pid >= 0);
	if (pid == 0)
	{
		alarm(20);
		memset(&j, 0, sizeof(j));
		sift_par_pool_start(nthreads, job_count, job_stop, &j);
		sift_par_pool_wait();
		par_host_before_shmem_exit();
		par_host_proc_exit();
		_exit(ran_helpers(&j) == helpers ? 0 : 1);
	}
	return waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

static void
test_pool_cluster_cap(void)
{
	static PoolJob j;

	max_parallel_workers = 3;
	for (int held = 3; held >= 1; held--)
	{
		memset(&j, 0, sizeof(j));
		sift_par_pool_start(held + 1, job_spin, job_stop, &j);
		while (atomic_load(&j.started) < held)
			;
		SIFT_CHECK(other_backend_runs(4, 3 - held));
		job_stop(&j);
		sift_par_pool_wait();
	}
	SIFT_CHECK(other_backend_runs(4, 3));
	max_parallel_workers = 64;
}
#endif

static void
test_pool_jobs(void)
{
	static PoolJob j;
	sigset_t	cur;

	for (int round = 0; round < 2000; round++)
	{
		const int	n = 2 + round % 3;

		memset(&j, 0, sizeof(j));
		sift_par_pool_start(n, job_count, job_stop, &j);
		SIFT_CHECK(sift_par_pool_busy());
		sift_par_pool_wait();
		SIFT_CHECK(!sift_par_pool_busy());
		SIFT_CHECK(atomic_load(&j.ran[0]) == 0);
		for (int w = 1; w < SIFT_PAR_MAX_THREADS; w++)
			SIFT_CHECK(atomic_load(&j.ran[w]) == (w < n ? 1 : 0));
		SIFT_CHECK(atomic_load(&j.blocked) == n - 1);
	}
	pthread_sigmask(SIG_BLOCK, NULL, &cur);
	SIFT_CHECK(!sigismember(&cur, SIGINT) && !sigismember(&cur, SIGTERM));
}

static void
test_pool_stop(void)
{
	static PoolJob j;

	for (int round = 0; round < 200; round++)
	{
		memset(&j, 0, sizeof(j));
		sift_par_pool_start(4, job_spin, job_stop, &j);
		while (atomic_load(&j.started) < 3)
			;
		job_stop(&j);
		sift_par_pool_wait();
		SIFT_CHECK(atomic_load(&j.ran[1]) == 1 && atomic_load(&j.ran[2]) == 1 && atomic_load(&j.ran[3]) == 1);
		memset(&j, 0, sizeof(j));
		sift_par_pool_start(4, job_count, job_stop, &j);
		sift_par_pool_wait();
		SIFT_CHECK(atomic_load(&j.ran[3]) == 1);
	}
}

#ifndef __SANITIZE_THREAD__
typedef struct WaitCancelArg
{
	PoolJob    *j;
	uint32		delay_ms;
	bool		cancel;
} WaitCancelArg;

static void *
fire_cancel_after(void *arg)
{
	WaitCancelArg *w = arg;

	while (atomic_load(&w->j->started) < 3)
		sched_yield();
	nanosleep(&(struct timespec) {.tv_sec = 0,.tv_nsec = (long) w->delay_ms * 1000000L}, NULL);
	if (w->cancel)
		QueryCancelPending = true;
	InterruptPending = true;
	return NULL;
}

static void
job_delay(int worker, void *arg)
{
	PoolJob    *j = arg;

	atomic_fetch_add(&j->started, 1);
	nanosleep(&(struct timespec) {.tv_sec = 0,.tv_nsec = 30 * 1000000L}, NULL);
	atomic_store(&j->ran[worker], 1);
}

static void
test_pool_wait_interrupt(void)
{
	static PoolJob j;
	pthread_t	canceler;
	WaitCancelArg wa = {.j = &j,.delay_ms = 25,.cancel = true},
				nwa = {.j = &j,.delay_ms = 5,.cancel = false};
	struct timespec t0,
				t1;
	long		elapsed_ms;
	bool		caught = false;
	size_t		bytes0;
	int			cancels0 = par_host_cancels_taken;

	pgshim_reset();
	bytes0 = pgshim_live_bytes();

	/* Non-canceling InterruptPending must NOT stop helpers prematurely or throw */
	memset(&j, 0, sizeof(j));
	sift_par_pool_start(4, job_delay, job_stop, &j);
	SIFT_CHECK(pthread_create(&canceler, NULL, fire_cancel_after, &nwa) == 0);
	sift_par_pool_wait();
	SIFT_CHECK(pthread_join(canceler, NULL) == 0);
	SIFT_CHECKF(!sift_par_pool_busy() && atomic_load(&j.stop) == 0 && !InterruptPending && par_host_cancels_taken == cancels0 &&
				atomic_load(&j.ran[1]) == 1 && atomic_load(&j.ran[2]) == 1 && atomic_load(&j.ran[3]) == 1,
				"non-canceling InterruptPending must not halt pool helpers");

	/* Boundary: InterruptHoldoffCount > 0 prevents cancellation inside sift_par_pool_wait */
	memset(&j, 0, sizeof(j));
	InterruptHoldoffCount = 1;
	InterruptPending = QueryCancelPending = true;
	sift_par_pool_start(4, job_count, job_stop, &j);
	sift_par_pool_wait();
	InterruptHoldoffCount = 0;
	InterruptPending = QueryCancelPending = false;
	SIFT_CHECKF(!sift_par_pool_busy() && atomic_load(&j.ran[1]) == 1 && atomic_load(&j.ran[3]) == 1 && par_host_cancels_taken == cancels0,
				"holdoff must defer cancel in sift_par_pool_wait");
	/* Active wait with spinning helpers: cancel arrives mid-wait, invokes job_stop, drains all helpers, unwinds cleanly */
	memset(&j, 0, sizeof(j));
	clock_gettime(CLOCK_MONOTONIC, &t0);
	sift_par_pool_start(4, job_spin, job_stop, &j);
	SIFT_CHECK(pthread_create(&canceler, NULL, fire_cancel_after, &wa) == 0);
	PG_TRY();
	{
		sift_par_pool_wait();
	}
	PG_CATCH();
	{
		caught = true;
	}
	PG_END_TRY();
	clock_gettime(CLOCK_MONOTONIC, &t1);
	SIFT_CHECK(pthread_join(canceler, NULL) == 0);
	elapsed_ms = (t1.tv_sec - t0.tv_sec) * 1000L + (t1.tv_nsec - t0.tv_nsec) / 1000000L;
	SIFT_CHECKF(caught && par_host_cancels_taken == cancels0 + 1, "sift_par_pool_wait must unwind on cancel");
	SIFT_CHECKF(elapsed_ms < 500, "pool wait cancel took %ld ms (expected < 500 ms)", elapsed_ms);
	SIFT_CHECKF(atomic_load(&j.stop) == 1 && !sift_par_pool_busy() && atomic_load(&j.ran[1]) == 1 && atomic_load(&j.ran[2]) == 1 && atomic_load(&j.ran[3]) == 1, "helpers exit before unwind");
	/* Subsequent pool start reuses all 4 threads and leaks 0 bytes */
	memset(&j, 0, sizeof(j));
	sift_par_pool_start(4, job_count, job_stop, &j);
	sift_par_pool_wait();
	SIFT_CHECK(atomic_load(&j.ran[1]) == 1 && atomic_load(&j.ran[2]) == 1 && atomic_load(&j.ran[3]) == 1 && pgshim_live_bytes() == bytes0);
}
#endif

/* ---- driver: every item is added to its partition in phase 1, each partition is summed in phase 2; a failure, an overflow and a cancel in the middle of a run ---- */

#define ITEMS		(1u << 21)
#define PARTS		64

typedef struct SumCtx
{
	SiftParArenas *ar;
	uint64		tsum[SIFT_PAR_MAX_THREADS][PARTS];
	uint64		tcnt[SIFT_PAR_MAX_THREADS][PARTS];
	uint64		psum[PARTS];
	uint64		pcnt[PARTS];
	uint64		wfold[SIFT_PAR_MAX_THREADS];
	atomic_int	ran[SIFT_PAR_MAX_THREADS];
	uint32		fail_at;
	uint32		fail_part;
	SiftErrCode fail_code;
	bool		fail_all;
	atomic_int	failing;
	uint32		cancel_at;
	uint32		leader_morsels;
	uint32		drain_at;
	bool		finished;
	bool		drained;
	uint64		left_items;
} SumCtx;

static const char *const worker_failed[WORKERS] = {"worker 0 failed", "worker 1 failed", "worker 2 failed", "worker 3 failed"};

static bool
sum_phase1(void *vc, int t, uint32 lo, uint32 hi, SiftArena *scratch, uint32 *done, SiftErr *err)
{
	SumCtx	   *c = vc;

	sift_test_in_worker = t != 0;
	atomic_store(&c->ran[t], 1);
	if (c->fail_all)
	{
		atomic_fetch_add(&c->failing, 1);
		for (int spin = 0; spin < 100000 && atomic_load(&c->failing) < WORKERS; spin++)
			sched_yield();
		sift_err_fill(err, c->fail_code, t, lo, worker_failed[t]);
		return false;
	}
	SIFT_CHECK(scratch->used == 0);
	for (uint32 i = lo; i < hi; i++)
	{
		const uint64 v = mix(i);

		if (i == c->fail_at)
		{
			*done = i - lo;
			sift_err_fill(err, c->fail_code, i, 0, "phase 1 failed");
			return false;
		}
		c->tsum[t][v % PARTS] += v;
		c->tcnt[t][v % PARTS]++;
		c->wfold[t]++;
	}
	SIFT_CHECK(sift_arena_alloc(scratch, 100, 8) != NULL);
	if (t == 0 && ++c->leader_morsels == c->cancel_at)
		InterruptPending = QueryCancelPending = true;
	if (t == 0 && c->leader_morsels == c->drain_at)
	{
		const int	live = sift_par_pool_live();

		par_host_before_shmem_exit();
		SIFT_CHECKF(live >= 3 && sift_par_pool_live() == 0, "the drain left %d of %d helpers", sift_par_pool_live(), live);
	}
	return true;
}

static bool
sum_seal(void *vc, uint32 *nparts, SiftErr *err)
{
	*nparts = PARTS;
	return true;
}

static bool
sum_phase2(void *vc, int t, uint32 part, SiftArena *work, SiftErr *err)
{
	SumCtx	   *c = vc;

	sift_test_in_worker = t != 0;
	SIFT_CHECK(work->used == 0 && sift_arena_alloc(work, 1000, 8) != NULL);
	if (part == c->fail_part)
	{
		sift_err_fill(err, SIFT_ERR_WORK_MEM, part, 0, "phase 2 failed");
		return false;
	}
	for (int v = 0; v < c->ar->n; v++)
	{
		c->psum[part] += c->tsum[v][part];
		c->pcnt[part] += c->tcnt[v][part];
	}
	return true;
}

static void
sum_finish(void *vc)
{
	((SumCtx *) vc)->finished = true;
}

static void
sum_drain(void *vc, const SiftParRange *left, uint32 nleft)
{
	SumCtx	   *c = vc;

	c->drained = true;
	for (uint32 i = 0; i < nleft; i++)
		c->left_items += left[i].hi - left[i].lo;
}

static const SiftParOps sum_ops = {.phase1 = sum_phase1,.seal = sum_seal,.phase2 = sum_phase2,.finish = sum_finish,.overflow_drain = sum_drain};

static void
sum_setup(SumCtx *c, uint32 nthreads)
{
	pgshim_reset();
	memset(c, 0, sizeof(*c));
	c->fail_at = c->cancel_at = c->drain_at = c->fail_part = UINT32_MAX;
	c->ar = sift_par_arenas_create(CurrentMemoryContext, nthreads, 64 << 10, 1 << 20, 1 << 20);
}

static uint64
sum_folded(const SumCtx *c)
{
	uint64		n = 0;

	for (uint32 t = 0; t < c->ar->n; t++)
		n += c->wfold[t];
	return n;
}

typedef struct RunArgs
{
	SumCtx	   *c;
	SiftParCfg	cfg;
	bool		ok;
} RunArgs;

static void
run_it(void *arg)
{
	RunArgs    *a = arg;

	a->ok = sift_par_run(&a->cfg, &sum_ops, a->c, a->c->ar, NULL);
}

static void
test_run_sums(void)
{
	uint64		expect = 0;

	for (uint32 i = 0; i < ITEMS; i++)
		expect += mix(i);
	for (uint32 w = 1; w <= 4; w++)
	{
		static SumCtx c;
		RunArgs		a = {.c = &c,.cfg = {.nthreads = w,.items = ITEMS}};
		uint64		sum = 0,
					cnt = 0;

		sum_setup(&c, w);
		run_it(&a);
		SIFT_CHECK(a.ok && c.finished && !c.drained && !sift_par_pool_busy());
		for (int p = 0; p < PARTS; p++)
		{
			sum += c.psum[p];
			cnt += c.pcnt[p];
		}
		SIFT_CHECK(cnt == ITEMS && sum == expect && sum_folded(&c) == ITEMS);
		for (uint32 t = w; t < SIFT_PAR_MAX_THREADS; t++)
			SIFT_CHECK(!atomic_load(&c.ran[t]));
	}
}

static void
test_run_failures(void)
{
	static SumCtx c;
	RunArgs		a = {.c = &c,.cfg = {.nthreads = 4,.items = ITEMS}};

	sum_setup(&c, 4);
	c.fail_at = ITEMS / 2;
	c.fail_code = SIFT_ERR_CORRUPT;
	SIFT_CHECK(!pgshim_try(run_it, &a) && pgshim_sqlstate != 0 && !c.finished && !sift_par_pool_busy());

	sum_setup(&c, 4);
	c.fail_at = ITEMS / 3;
	c.fail_code = SIFT_ERR_WORK_MEM;
	run_it(&a);
	SIFT_CHECK(!a.ok && c.drained && !c.finished && !sift_par_pool_busy());
	SIFT_CHECK(sum_folded(&c) + c.left_items == ITEMS && c.left_items > 0);

	sum_setup(&c, 4);
	c.fail_part = 5;
	run_it(&a);
	SIFT_CHECK(!a.ok && c.drained && c.left_items == 0 && sum_folded(&c) == ITEMS && !sift_par_pool_busy());

	sum_setup(&c, 1);
	a.cfg.nthreads = 1;
	c.fail_at = ITEMS / 5;
	c.fail_code = SIFT_ERR_WORK_MEM;
	run_it(&a);
	SIFT_CHECK(!a.ok && c.drained && sum_folded(&c) + c.left_items == ITEMS);
}

/* every thread fails its first morsel at once: the run raises the complete error of one of them, and an overflow of all leaves every item to the drain */
static void
test_run_all_fail(void)
{
	static SumCtx c;
	RunArgs		a = {.c = &c,.cfg = {.nthreads = WORKERS,.items = ITEMS}};
	int			together = 0;

	for (int round = 0; round < 50; round++)
	{
		int			raised = 0;

		sum_setup(&c, WORKERS);
		c.fail_all = true;
		c.fail_code = SIFT_ERR_CORRUPT;
		SIFT_CHECK(!pgshim_try(run_it, &a) && !c.finished && !c.drained && !sift_par_pool_busy());
		for (int t = 0; t < WORKERS; t++)
			raised += strstr(pgshim_errmsg, worker_failed[t]) != NULL && atomic_load(&c.ran[t]);
		SIFT_CHECKF(raised == 1, "the run raised \"%s\"", pgshim_errmsg);
		together += atomic_load(&c.failing) > 1;

		sum_setup(&c, WORKERS);
		c.fail_all = true;
		c.fail_code = SIFT_ERR_WORK_MEM;
		run_it(&a);
		SIFT_CHECK(!a.ok && c.drained && !c.finished && c.left_items == ITEMS && !sift_par_pool_busy());
	}
	SIFT_CHECK(together > 0);
}

/*
 * The exit of a backend (FATAL) in the middle of a run: the pool is stopped and waited for where the leader stands, and its threads end there with its lease (the backend goes): the exit of
 * the process finds none left
 */
static void
test_run_exit(void)
{
	static SumCtx c;
	RunArgs		a = {.c = &c,.cfg = {.nthreads = 4,.items = ITEMS}};

	sum_setup(&c, 4);
	c.drain_at = 1000;
	run_it(&a);
	SIFT_CHECK(!sift_par_pool_busy() && sum_folded(&c) < ITEMS);
	par_host_proc_exit();
	SIFT_CHECK(sift_par_pool_live() == 0);
}

/* ThreadSanitizer does not follow siglongjmp (PG_TRY): the cancel of the leader is run by the other builds */
#ifndef __SANITIZE_THREAD__
static void
test_run_cancel(void)
{
	static SumCtx c;
	RunArgs		a = {.c = &c,.cfg = {.nthreads = 4,.items = ITEMS}};

	for (int round = 0; round < 50; round++)
	{
		bool		caught = false;

		sum_setup(&c, 4);
		c.cancel_at = 1000 * (1 + round % 4);
		PG_TRY();
		{
			run_it(&a);
		}
		PG_CATCH();
		{
			caught = true;
		}
		PG_END_TRY();
		SIFT_CHECK(caught);
		SIFT_CHECK(!c.finished && !sift_par_pool_busy());
		SIFT_CHECK(sum_folded(&c) < ITEMS);
	}
	sum_setup(&c, 4);
	run_it(&a);
	SIFT_CHECK(a.ok && c.finished);
}
#endif

int
main(void)
{
	pgshim_keep();
	test_bound_keys();
	test_pool_threads();
	if (unit_wants("pool_settings"))
		test_pool_settings();
	if (unit_wants("pool_eagain"))
		test_pool_eagain();
	test_pool_jobs();
	test_pool_stop();
	if (unit_wants("pool_faults"))
		test_pool_faults();
	if (unit_wants("pool_nested"))
		test_pool_nested();
#ifndef __SANITIZE_THREAD__
	if (unit_wants("pool_fork"))
		test_pool_fork();
	if (unit_wants("pool_cluster_cap"))
		test_pool_cluster_cap();
#endif
	test_run_sums();
	test_run_failures();
	test_run_all_fail();
#ifndef __SANITIZE_THREAD__
	test_run_cancel();
	test_pool_wait_interrupt();
#endif
	test_run_exit();
	puts("par_core: ok");
	return 0;
}
