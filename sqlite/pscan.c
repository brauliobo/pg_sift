#include "vtab.h"

#include <pthread.h>

#define PAR_MAX		16

/* ---------- a pool of threads that run the participants of a scan ---------- */

typedef struct Run
{
	const SqSearchCall *call;
	const SqWork *work;
	uint32		end;
	SqFailure	failure;
	int			n,
				taken,
				done;
	struct Run *next;
} Run;

static pthread_mutex_t pool_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t pool_wake = PTHREAD_COND_INITIALIZER,
			run_done = PTHREAD_COND_INITIALIZER;
static Run *queue;
static int	nthreads;

/* The next participant of a queued run (of only, when given); pool_lock held */
static Run *
take(Run *only)
{
	for (Run **pp = &queue; *pp; pp = &(*pp)->next)
	{
		Run		   *r = *pp;

		if ((only && r != only) || r->taken == r->n)
			continue;
		if (++r->taken == r->n)
			*pp = r->next;
		return r;
	}
	return NULL;
}

static void
execute(Run *r)
{
	MemoryContext old = sq_enter();
	SqStore    *prev = sq_store_enter(r->call->st);
	SqFailure	failure = {0};

	sq_participate(r->call, r->work, r->end, &failure);
	sq_store_leave(prev);
	sq_leave(old);
	pthread_mutex_lock(&pool_lock);
	if (failure.text[0])
		r->failure = failure;
	if (++r->done == r->n)
		pthread_cond_broadcast(&run_done);
	pthread_mutex_unlock(&pool_lock);
}

static void *
pool_main(void *unused)
{
	pthread_mutex_lock(&pool_lock);
	for (;;)
	{
		Run		   *r = take(NULL);

		if (r == NULL)
		{
			pthread_cond_wait(&pool_wake, &pool_lock);
			continue;
		}
		pthread_mutex_unlock(&pool_lock);
		execute(r);
		pthread_mutex_lock(&pool_lock);
	}
	return NULL;
}

static void
run_all(Run *r)
{
	pthread_mutex_lock(&pool_lock);
	r->next = queue;
	queue = r;
	while (nthreads < r->n - 1)
	{
		pthread_t	t;

		if (pthread_create(&t, NULL, pool_main, NULL) != 0)
			break;
		pthread_detach(t);
		nthreads++;
	}
	pthread_cond_broadcast(&pool_wake);
	while (take(r))
	{
		pthread_mutex_unlock(&pool_lock);
		execute(r);
		pthread_mutex_lock(&pool_lock);
	}
	while (r->done < r->n)
		pthread_cond_wait(&run_done, &pool_lock);
	pthread_mutex_unlock(&pool_lock);
}

/* The superblocks the keys of the directory live in */
static uint32
superblocks(const SqStore *st)
{
	const SqDirectory *d = sq_store_dir(st);
	uint32		nsb = 0;

	for (int i = 0; i < d->nsegs; i++)
		nsb = Max(nsb, d->segs[i].sb_hi + 1);
	return nsb;
}

/* The connection thread makes the whole snapshot resident before letting workers pin pages. */
bool
sq_parallel(const SqSearchCall *call, const SqWork *work, SqFailure *failure)
{
	bool volatile fits = false;

	SQ_TRY();
	fits = sq_store_preload(call->st);
	SQ_CATCH();
	sq_failure_keep(failure);
	SQ_END();
	if (fits)
	{
		Run			r = {.call = call, .work = work, .end = superblocks(call->st), .n = Min(call->parallel, PAR_MAX)};

		call->vt->par_scans++;
		sq_store_set_shared(call->st, true);
		run_all(&r);
		sq_store_set_shared(call->st, false);
		*failure = r.failure;
	}
	return fits;
}
