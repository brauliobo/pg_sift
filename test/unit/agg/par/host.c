/*
 * agg/par/host.c - the backend of core/par/pool.c and core/par/morsel.c for the unit tests: the process flags the pool reads, the exit callbacks it registers (a test runs them as the backend does at
 * exit, and at FATAL), and the interrupt and error stack that a cancelled statement unwinds through (an interrupt jumps to the innermost PG_TRY, as ereport(ERROR) does).
 */
#include "postgres.h"

#include "access/parallel.h"
#include "miscadmin.h"
#include "storage/ipc.h"
#include "storage/procnumber.h"

#include <sys/mman.h>

#include "core/maint/ffi.h"
#include "core/pg.h"
#include "core/runtime.h"

#include "host.h"

bool		IsUnderPostmaster = true;
BackendType MyBackendType = B_BACKEND;
ProcNumber	MyProcNumber = 0;
int			ParallelWorkerNumber = -1;
int			max_parallel_workers_per_gather = 3;
int			max_parallel_workers = 64;
bool		sift_parallel_scan = true;
volatile int par_host_cancels_taken;
int			par_host_aux_workers;
volatile sig_atomic_t InterruptPending = false;
volatile sig_atomic_t QueryCancelPending = false;
volatile sig_atomic_t ProcDiePending = false;
volatile uint32 InterruptHoldoffCount = 0;
volatile uint32 QueryCancelHoldoffCount = 0;
sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;

/* A table of the shared memory of the server: mapped shared, so that a process the test forks is another backend of the same server */
void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	void	   *raw = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);

	if (raw == MAP_FAILED)
		return NULL;
	SIFT_DSM_INIT_CALL(init, raw);
	return raw;
}

typedef struct ExitCb
{
	pg_on_exit_callback fn;
	Datum		arg;
} ExitCb;

static ExitCb before_exit[8];
static int	nbefore;
static ExitCb proc_exit_cb[8];
static int	nproc;

void
before_shmem_exit(pg_on_exit_callback function, Datum arg)
{
	before_exit[nbefore++] = (ExitCb) {function, arg};
}

/* The pool registers its drain through the multiplexed exit of core/shm/budget.c: here it is one more callback of the backend */
void
sift_shm_register_before_exit(pg_on_exit_callback fn, Datum arg)
{
	before_shmem_exit(fn, arg);
}

void
on_proc_exit(pg_on_exit_callback function, Datum arg)
{
	proc_exit_cb[nproc++] = (ExitCb) {function, arg};
}

void
par_host_before_shmem_exit(void)
{
	for (int i = nbefore; i-- > 0;)
		before_exit[i].fn(0, before_exit[i].arg);
}

void
par_host_proc_exit(void)
{
	for (int i = nproc; i-- > 0;)
		proc_exit_cb[i].fn(0, proc_exit_cb[i].arg);
}

void
sift_maint_aux_workers(int change)
{
	par_host_aux_workers += change;
}

void
ProcessInterrupts(void)
{
	if (InterruptHoldoffCount != 0)
		return;
	InterruptPending = false;
	if (ProcDiePending)
	{
		ProcDiePending = false;
		par_host_cancels_taken++;
		if (PG_exception_stack != NULL)
			siglongjmp(*PG_exception_stack, 1);
		errfinish(__FILE__, __LINE__, __func__);
	}
	if (QueryCancelPending && QueryCancelHoldoffCount == 0)
	{
		QueryCancelPending = false;
		par_host_cancels_taken++;
		if (PG_exception_stack != NULL)
			siglongjmp(*PG_exception_stack, 1);
		errfinish(__FILE__, __LINE__, __func__);
	}
}

void
pg_re_throw(void)
{
	if (PG_exception_stack != NULL)
	{
		InterruptHoldoffCount = 0;
		siglongjmp(*PG_exception_stack, 1);
	}
	errfinish(__FILE__, __LINE__, __func__);
	pg_unreachable();
}

Size
add_size(Size s1, Size s2)
{
	return s1 + s2;
}

#ifdef __SANITIZE_THREAD__
#include "core/scan_types.h"

extern void __tsan_acquire(void *addr);
extern void __tsan_release(void *addr);

extern void __real_sift_par_pool_start(int nthreads, SiftParJobFn fn, SiftParStopFn stop, void *ctx);
extern void __real_sift_par_pool_wait(void);
extern void __real_sift_par_pool_drain(void);
extern bool __real_sift_par_run(const SiftParCfg *cfg, const SiftParOps *ops, void *ctx, SiftParArenas *arenas, Relation rel);

typedef struct TsanPoolWrap
{
	SiftParJobFn fn;
	SiftParStopFn stop;
	void	   *ctx;
} TsanPoolWrap;

static TsanPoolWrap tsan_pool_wrap;
static int	tsan_pool_go;
static int	tsan_pool_done;

static void
tsan_pool_fn(int worker, void *arg)
{
	TsanPoolWrap *w = (TsanPoolWrap *) arg;

	__tsan_acquire(&tsan_pool_go);
	w->fn(worker, w->ctx);
	__tsan_release(&tsan_pool_done);
}

static void
tsan_pool_stop(void *arg)
{
	TsanPoolWrap *w = (TsanPoolWrap *) arg;

	if (w->stop != NULL)
		w->stop(w->ctx);
}

void
__wrap_sift_par_pool_start(int nthreads, SiftParJobFn fn, SiftParStopFn stop, void *ctx)
{
	__tsan_acquire(&tsan_pool_done);
	tsan_pool_wrap = (TsanPoolWrap) {.fn = fn,.stop = stop,.ctx = ctx};
	__tsan_release(&tsan_pool_go);
	__real_sift_par_pool_start(nthreads, tsan_pool_fn, stop != NULL ? tsan_pool_stop : NULL, &tsan_pool_wrap);
}

void
__wrap_sift_par_pool_wait(void)
{
	__real_sift_par_pool_wait();
	__tsan_acquire(&tsan_pool_done);
}

void
__wrap_sift_par_pool_drain(void)
{
	__real_sift_par_pool_drain();
	__tsan_acquire(&tsan_pool_done);
}

static int	tsan_run_p1_done;
static int	tsan_run_p2_done;

void
pgshim_tsan_on_catch(void)
{
	__tsan_acquire(&tsan_run_p1_done);
	__tsan_acquire(&tsan_run_p2_done);
}

typedef struct TsanRunWrap
{
	const SiftParOps *ops;
	void	   *ctx;
	bool		ring;
	int			start_sig;
	int			p1_done;
	int			p2_start;
	int			p2_done;
	int			slot_ready[64];
	int			slot_done[64];
} TsanRunWrap;

static bool
tsan_feed_slot(void *arg, uint32 item)
{
	TsanRunWrap *w = (TsanRunWrap *) arg;
	bool		ok = w->ops->feed_slot(w->ctx, item);

	if (ok)
		__tsan_release(&w->slot_ready[item & 63]);
	return ok;
}

static void
tsan_release_slot(void *arg, uint32 item)
{
	TsanRunWrap *w = (TsanRunWrap *) arg;

	__tsan_acquire(&w->slot_done[item & 63]);
	w->ops->release_slot(w->ctx, item);
}

static bool
tsan_may_feed(void *arg)
{
	TsanRunWrap *w = (TsanRunWrap *) arg;

	return w->ops->may_feed(w->ctx);
}

static void
tsan_fallback_item(void *arg, uint32 item)
{
	TsanRunWrap *w = (TsanRunWrap *) arg;

	__tsan_acquire(&w->slot_done[item & 63]);
	w->ops->fallback_item(w->ctx, item);
}

static bool
tsan_phase1(void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, uint32 *done, SiftErr *err)
{
	TsanRunWrap *w = (TsanRunWrap *) arg;
	bool		ok;

	__tsan_acquire(&w->start_sig);
	if (w->ring)
		__tsan_acquire(&w->slot_ready[lo & 63]);
	ok = w->ops->phase1(w->ctx, worker, lo, hi, scratch, done, err);
	if (w->ring)
		__tsan_release(&w->slot_done[lo & 63]);
	__tsan_release(&w->p1_done);
	__tsan_release(&tsan_run_p1_done);
	return ok;
}

static bool
tsan_prepare(void *arg, int worker, SiftErr *err)
{
	TsanRunWrap *w = (TsanRunWrap *) arg;
	bool		ok;

	__tsan_acquire(&w->start_sig);
	__tsan_acquire(&w->p1_done);
	ok = w->ops->prepare(w->ctx, worker, err);
	__tsan_release(&w->p1_done);
	__tsan_release(&tsan_run_p1_done);
	return ok;
}

static bool
tsan_seal(void *arg, uint32 *nparts, SiftErr *err)
{
	TsanRunWrap *w = (TsanRunWrap *) arg;
	bool		ok;

	__tsan_acquire(&w->p1_done);
	ok = w->ops->seal(w->ctx, nparts, err);
	__tsan_release(&w->p2_start);
	return ok;
}

static bool
tsan_phase2(void *arg, int worker, uint32 part, SiftArena *work, SiftErr *err)
{
	TsanRunWrap *w = (TsanRunWrap *) arg;
	bool		ok;

	__tsan_acquire(&w->p2_start);
	ok = w->ops->phase2(w->ctx, worker, part, work, err);
	__tsan_release(&w->p2_done);
	__tsan_release(&tsan_run_p2_done);
	return ok;
}

static void
tsan_finish(void *arg)
{
	TsanRunWrap *w = (TsanRunWrap *) arg;

	__tsan_acquire(&w->p1_done);
	__tsan_acquire(&w->p2_done);
	w->ops->finish(w->ctx);
}

static void
tsan_overflow_drain(void *arg, const SiftParRange *left, uint32 nleft)
{
	TsanRunWrap *w = (TsanRunWrap *) arg;

	__tsan_acquire(&w->p1_done);
	__tsan_acquire(&w->p2_done);
	w->ops->overflow_drain(w->ctx, left, nleft);
}

bool
__wrap_sift_par_run(const SiftParCfg *cfg, const SiftParOps *ops, void *ctx, SiftParArenas *arenas, Relation rel)
{
	TsanRunWrap wrap = {.ops = ops,.ctx = ctx,.ring = ops->feed_slot != NULL};
	SiftParOps	wops = {
		.feed_slot = ops->feed_slot ? tsan_feed_slot : NULL,
		.release_slot = ops->release_slot ? tsan_release_slot : NULL,
		.may_feed = ops->may_feed ? tsan_may_feed : NULL,
		.release_emits = ops->release_emits,
		.fallback_item = ops->fallback_item ? tsan_fallback_item : NULL,
		.phase1 = ops->phase1 ? tsan_phase1 : NULL,
		.prepare = ops->prepare ? tsan_prepare : NULL,
		.seal = ops->seal ? tsan_seal : NULL,
		.phase2 = ops->phase2 ? tsan_phase2 : NULL,
		.finish = ops->finish ? tsan_finish : NULL,
		.overflow_drain = ops->overflow_drain ? tsan_overflow_drain : NULL,
	};
	bool		volatile ok = false;

	__tsan_release(&wrap.start_sig);
	PG_TRY();
	{
		ok = __real_sift_par_run(cfg, &wops, &wrap, arenas, rel);
	}
	PG_FINALLY();
	{
		__tsan_acquire(&tsan_pool_done);
		__tsan_acquire(&wrap.p1_done);
		__tsan_acquire(&wrap.p2_done);
	}
	PG_END_TRY();
	return ok;
}
#endif
