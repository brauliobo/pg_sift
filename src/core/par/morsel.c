/*
 * core/par/morsel.c - the guided work queue of core/par/morsel.h.
 */
#include "postgres.h"

#include <pthread.h>
#include <time.h>

#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "core/par/morsel.h"

Size
sift_morsel_size(uint32 n_parts)
{
	return add_size(offsetof(SiftMorselQueue, part_start), mul_size(sizeof(uint32), (Size) n_parts + 1));
}

void
sift_morsel_set_lanes(SiftMorselQueue *q, const uint32 *lane_ends)
{
	uint32		mask = 0;
	uint32		lo = 0;

	for (uint32 l = 0; l < q->n_lanes; l++)
	{
		const uint32 hi = l + 1 == q->n_lanes ? q->total : Min(Max(lane_ends[l], lo), q->total);

		pg_atomic_init_u32(&q->lanes[l].cursor, lo);
		q->lanes[l].end = hi;
		if (lo < hi)
			mask |= UINT32_C(1) << l;
		lo = hi;
	}
	pg_atomic_init_u32(&q->active_mask, mask);
	pg_atomic_init_u32(&q->steal_hint, 0);
}

void
sift_morsel_lane_plan_init(SiftMorselLanePlan *p, uint32 n_lanes, uint32 total, uint64 total_work)
{
	Assert(n_lanes >= 1 && n_lanes <= SIFT_MORSEL_LANES);
	memset(p, 0, sizeof(*p));
	p->n_lanes = n_lanes;
	p->total = total;
	p->total_work = total_work;
	p->next_lane = 1;
}

void
sift_morsel_lane_plan_add(SiftMorselLanePlan *p, uint32 ngranules, uint64 work)
{
	const uint64 w = ngranules == 0 ? 0 : (work > 0 ? work : (uint64) ngranules);

	if (ngranules == 0 || p->total_work == 0)
		return;
	while (p->next_lane < p->n_lanes)
	{
		const uint64 target = (uint64) ((double) p->total_work * (double) p->next_lane / (double) p->n_lanes);

		if (p->cum_w + w < target)
			break;
		{
			const uint64 rem = target > p->cum_w ? target - p->cum_w : 0;
			const uint32 off = w > 0 ? (uint32) ((double) rem / (double) w * (double) ngranules + 0.5) : 0;
			uint32		pos = p->cum_g + Min(off, ngranules);
			const uint32 prev = p->next_lane > 1 ? p->ends[p->next_lane - 2] : 0;

			if (pos < prev)
				pos = prev;
			if (pos > p->total)
				pos = p->total;
			p->ends[p->next_lane - 1] = pos;
			p->next_lane++;
		}
	}
	p->cum_g += ngranules;
	p->cum_w += w;
}

void
sift_morsel_lane_plan_finish(SiftMorselLanePlan *p, SiftMorselQueue *q)
{
	if (p->total_work == 0)
	{
		for (uint32 l = 0; l < p->n_lanes; l++)
			p->ends[l] = (uint32) ((uint64) p->total * (l + 1) / p->n_lanes);
	}
	else
	{
		while (p->next_lane < p->n_lanes)
		{
			p->ends[p->next_lane - 1] = p->total;
			p->next_lane++;
		}
		p->ends[p->n_lanes - 1] = p->total;
	}
	sift_morsel_set_lanes(q, p->ends);
}

void
sift_morsel_init_weighted(SiftMorselQueue *q, uint32 n_parts, const uint32 *granules, const uint64 *work, uint32 n_participants)
{
	uint64		total = 0;
	uint64		total_work = 0;

	Assert(n_participants >= 1);
	for (uint32 p = 0; p < n_parts; p++)
	{
		q->part_start[p] = (uint32) total;
		total += granules[p];
		if (total > UINT32_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("too many granules in one parallel scan"),
							errdetail("A parallel scan holds at most %u granules.", UINT32_MAX), errhint("Scan fewer parts at once.")));
		if (work != NULL && granules[p] > 0)
			total_work += work[p] > 0 ? work[p] : (uint64) granules[p];
	}
	q->part_start[n_parts] = (uint32) total;
	q->total = (uint32) total;
	q->n_parts = n_parts;
	q->n_participants = n_participants;
	q->n_lanes = Min(n_participants, SIFT_MORSEL_LANES);
	sift_bound_init(&q->topn_theta, 0);
	if (work != NULL && total_work > 0 && q->n_lanes > 1)
	{
		SiftMorselLanePlan plan;

		sift_morsel_lane_plan_init(&plan, q->n_lanes, (uint32) total, total_work);
		for (uint32 p = 0; p < n_parts; p++)
			sift_morsel_lane_plan_add(&plan, granules[p], work[p]);
		sift_morsel_lane_plan_finish(&plan, q);
	}
	else
	{
		uint32		ends[SIFT_MORSEL_LANES];

		for (uint32 l = 0; l < q->n_lanes; l++)
			ends[l] = (uint32) (total * (l + 1) / q->n_lanes);
		sift_morsel_set_lanes(q, ends);
	}
}

void
sift_morsel_init(SiftMorselQueue *q, uint32 n_parts, const uint32 *granules, uint32 n_participants)
{
	sift_morsel_init_weighted(q, n_parts, granules, NULL, n_participants);
}

uint32
sift_morsel_run(uint32 left, uint32 n_participants)
{
	return pg_prevpower2_32(Max(1, Min(left / (4 * n_participants), SIFT_MORSEL_MAX)));
}

/* The part of the flat granule g: the last part that starts at or before it (the parts with no granule start where the next does) */
static uint32
part_of(const SiftMorselQueue *q, uint32 g)
{
	uint32		lo = 0,
				hi = q->n_parts;

	while (hi - lo > 1)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (q->part_start[mid] <= g)
			lo = mid;
		else
			hi = mid;
	}
	return lo;
}

/* A run from the lane: guided by the granules the lane has left, shared by the participants that read it */
static bool
lane_claim(SiftMorselQueue *q, SiftMorselLane *lane, uint32 sharers, SiftMorsel *m)
{
	uint32		cur = pg_atomic_read_u32(&lane->cursor);

	while (cur < lane->end)
	{
		const uint32 part = part_of(q, cur);
		const uint32 run = Min(sift_morsel_run(lane->end - cur, sharers), q->part_start[part + 1] - cur);

		if (pg_atomic_compare_exchange_u32(&lane->cursor, &cur, cur + run))
		{
			m->part = part;
			m->first = cur - q->part_start[part];
			m->n = run;
			return true;
		}
	}
	return false;
}

static inline void
lane_mark_empty(SiftMorselQueue *q, uint32 l)
{
	const uint32 bit = UINT32_C(1) << l;

	if ((pg_atomic_read_u32(&q->active_mask) & bit) != 0)
		pg_atomic_fetch_and_u32(&q->active_mask, ~bit);
}

bool
sift_morsel_claim(SiftMorselQueue *q, uint32 participant, SiftMorsel *m)
{
	const uint32 own = participant % q->n_lanes;
	const uint32 sharers = Max(1U, (q->n_participants + q->n_lanes - 1) / q->n_lanes);

	if ((pg_atomic_read_u32(&q->active_mask) & (UINT32_C(1) << own)) != 0)
	{
		if (lane_claim(q, &q->lanes[own], sharers, m))
		{
			m->stolen = false;
			return true;
		}
		lane_mark_empty(q, own);
	}
	for (;;)
	{
		const uint32 mask = pg_atomic_read_u32(&q->active_mask);
		uint32		hint,
					target;

		if (mask == 0)
			return false;
		hint = pg_atomic_read_u32(&q->steal_hint) % q->n_lanes;
		if ((mask & (UINT32_C(1) << hint)) != 0)
			target = hint;
		else
		{
			const uint32 hi = mask & (~UINT32_C(0) << hint);

			target = (uint32) pg_rightmost_one_pos32(hi != 0 ? hi : mask);
			pg_atomic_write_u32(&q->steal_hint, target);
		}
		if (lane_claim(q, &q->lanes[target], q->n_participants, m))
		{
			m->stolen = true;
			return true;
		}
		lane_mark_empty(q, target);
		pg_atomic_write_u32(&q->steal_hint, (target + 1) % q->n_lanes);
	}
}

uint32
sift_morsel_drain(SiftMorselQueue *q)
{
	uint32		drained = 0;

	for (uint32 l = 0; l < q->n_lanes; l++)
	{
		SiftMorselLane *lane = &q->lanes[l];
		uint32		cur = pg_atomic_read_u32(&lane->cursor);

		while (cur < lane->end)
		{
			if (pg_atomic_compare_exchange_u32(&lane->cursor, &cur, lane->end))
			{
				drained += lane->end - cur;
				break;
			}
		}
		lane_mark_empty(q, l);
	}
	return drained;
}

uint64
sift_morsel_theta_load(SiftMorselQueue *q)
{
	return sift_bound_load(&q->topn_theta);
}

void
sift_morsel_theta_raise(SiftMorselQueue *q, uint64 bits)
{
	sift_bound_raise(&q->topn_theta, bits);
}

/* ---- the driver ---- */

SiftParArenas *
sift_par_arenas_create(MemoryContext cx, uint32 nthreads, size_t scratch_bytes, size_t state_bytes, size_t work_bytes)
{
	SiftParArenas *ar = MemoryContextAllocAligned(cx, sizeof(SiftParArenas), PG_CACHE_LINE_SIZE, MCXT_ALLOC_ZERO);
	const size_t sz[3] = {TYPEALIGN(SIFT_ARENA_ALIGN, scratch_bytes), TYPEALIGN(SIFT_ARENA_ALIGN, state_bytes), TYPEALIGN(SIFT_ARENA_ALIGN, work_bytes)};

	Assert(nthreads >= 1 && nthreads <= SIFT_PAR_MAX_THREADS);
	ar->n = nthreads;
	for (uint32 t = 0; t < nthreads; t++)
	{
		uint8	   *slab = MemoryContextAllocAligned(cx, sz[0] + sz[1] + sz[2], SIFT_ARENA_ALIGN, MCXT_ALLOC_HUGE);

		sift_arena_init(&ar->w[t].scratch, slab, sz[0]);
		sift_arena_init(&ar->w[t].state, slab + sz[0], sz[1]);
		sift_arena_init(&ar->w[t].work, slab + sz[0] + sz[1], sz[2]);
	}
	return ar;
}

#define RING_POLL_NS	50000000	/* how long the leader waits for a thread before it looks at the interrupts */

/* What a slot of the ring holds, by the item in it */
enum
{
	RING_RUN = 0,
	RING_DONE,
	RING_REPLAY,
	RING_FAILED
};

/*
 * Lock-free MorselRing: leader publishes via atomic release, helpers claim via lock-free CAS
 * and mark completion via atomic release; mutex/condvar are only entered when actually sleeping
 * on an empty or full ring, eliminating thread-0 per-item mutex contention.
 */
typedef struct MorselRing
{
	pthread_mutex_t mu;
	pthread_cond_t cv_work;
	pthread_cond_t cv_reclaim;
	uint32		slots;
	atomic_uint published pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	atomic_uint claimed pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	atomic_uint released pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	atomic_bool eof;
	atomic_uint helpers_waiting;
	atomic_bool leader_waiting;
	atomic_uchar state[SIFT_PAR_RING_MAX];
} MorselRing;

typedef struct SiftParRun
{
	const SiftParOps *ops;
	void	   *ctx;
	SiftParArenas *ar;
	SiftMorselQueue *q;
	MorselRing	ring;
	SiftParMode mode;
	bool		completed;		/* run_phases returned: the error, if any, is one of the latch */
	int			nthreads;
	SiftErrLatch lt;
	atomic_bool halt pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	atomic_uint next_part pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	uint32		nparts;
	SiftParRange left[SIFT_PAR_MAX_THREADS];
} SiftParRun;

static bool
halted(const SiftParRun *r)
{
	return atomic_load_explicit(&r->halt, memory_order_relaxed) || sift_errlatch_peek(&r->lt);
}

static void
run_halt(SiftParRun *r)
{
	atomic_store_explicit(&r->halt, true, memory_order_relaxed);
	if (r->mode == SIFT_PAR_RING && r->nthreads > 1)
	{
		pthread_mutex_lock(&r->ring.mu);
		pthread_cond_broadcast(&r->ring.cv_work);
		pthread_cond_signal(&r->ring.cv_reclaim);
		pthread_mutex_unlock(&r->ring.mu);
	}
}

static void
fail(SiftParRun *r, const SiftErr *err)
{
	sift_errlatch_post(&r->lt, err);
	run_halt(r);
}

static void
phase1_loop(SiftParRun *r, int t)
{
	SiftArena  *scratch = &r->ar->w[t].scratch;
	SiftMorsel	m;

	while (!halted(r) && sift_morsel_claim(r->q, t, &m))
	{
		uint32		done = 0;
		SiftErr		err = {0};

		sift_arena_reset(scratch);
		if (!r->ops->phase1(r->ctx, t, m.first, m.first + m.n, scratch, &done, &err))
		{
			r->left[t] = (SiftParRange) {m.first + done, m.first + m.n};
			fail(r, &err);
			return;
		}
		if (t == 0)
			CHECK_FOR_INTERRUPTS();
	}
}

/* ---- the ring ---- */

/* Thread t takes item: what it says of it is the state of the slot */
static uint8
ring_item(SiftParRun *r, int t, uint32 item)
{
	SiftArena  *scratch = &r->ar->w[t].scratch;
	SiftErr		err = {0};
	uint32		done = 0;

	sift_arena_reset(scratch);
	if (r->ops->phase1(r->ctx, t, item, item + 1, scratch, &done, &err))
		return RING_DONE;
	if (err.code == SIFT_ERR_ARENA_FULL || err.code == SIFT_ERR_SERIAL)
		return RING_REPLAY;
	fail(r, &err);
	return RING_FAILED;
}

/* An item of the ring is the leader's alone to pass on, when it is replayed on the backend path or done */
static void
ring_settle_item(SiftParRun *r, uint32 item, bool replay)
{
	if (replay && r->ops->fallback_item != NULL)
		r->ops->fallback_item(r->ctx, item);
	r->ops->release_slot(r->ctx, item);
}

/* Lock-free claim of the next published ring item; returns false if none currently available */
static inline bool
ring_try_claim(MorselRing *g, uint32 *item_out)
{
	uint32		c = atomic_load_explicit(&g->claimed, memory_order_relaxed);

	for (;;)
	{
		const uint32 pub = atomic_load_explicit(&g->published, memory_order_acquire);

		if (c >= pub)
			return false;
		if (atomic_compare_exchange_weak_explicit(&g->claimed, &c, c + 1,
												  memory_order_acq_rel, memory_order_relaxed))
		{
			*item_out = c;
			return true;
		}
	}
}

/* A helper thread: claims items lock-free until EOF, sleeping on cv_work only when ring is empty */
static void
ring_helper(SiftParRun *r, int t)
{
	MorselRing *g = &r->ring;

	while (!halted(r))
	{
		const bool eof = atomic_load_explicit(&g->eof, memory_order_acquire);
		uint32 item;

		if (ring_try_claim(g, &item))
		{
			const uint8 st = ring_item(r, t, item);

			atomic_store_explicit(&g->state[item % g->slots], st, memory_order_seq_cst);
			if (atomic_load_explicit(&g->leader_waiting, memory_order_seq_cst))
			{
				pthread_mutex_lock(&g->mu);
				pthread_cond_signal(&g->cv_reclaim);
				pthread_mutex_unlock(&g->mu);
			}
			continue;
		}
		if (eof)
			break;
		pthread_mutex_lock(&g->mu);
		atomic_fetch_add_explicit(&g->helpers_waiting, 1, memory_order_seq_cst);
		while (!halted(r) && !atomic_load_explicit(&g->eof, memory_order_acquire) &&
			   atomic_load_explicit(&g->claimed, memory_order_acquire) >= atomic_load_explicit(&g->published, memory_order_seq_cst))
			pthread_cond_wait(&g->cv_work, &g->mu);
		atomic_fetch_sub_explicit(&g->helpers_waiting, 1, memory_order_seq_cst);
		pthread_mutex_unlock(&g->mu);
	}
}

/* Reclaim completed items at the head of the ring lock-free (called only by thread 0) */
static void
ring_reclaim(SiftParRun *r)
{
	MorselRing   *g = &r->ring;
	uint32		rel = atomic_load_explicit(&g->released, memory_order_relaxed);
	const uint32 pub = atomic_load_explicit(&g->published, memory_order_relaxed);

	while (rel < pub)
	{
		const uint8 st = atomic_load_explicit(&g->state[rel % g->slots], memory_order_acquire);

		if (st == RING_RUN || st == RING_FAILED)
			break;
		ring_settle_item(r, rel, st == RING_REPLAY);
		rel++;
		atomic_store_explicit(&g->released, rel, memory_order_release);
	}
}

static bool
ring_may_feed(SiftParRun *r)
{
	return r->ops->may_feed == NULL || r->ops->may_feed(r->ctx);
}

/* Leader waits only when ring is full or draining; checks interrupts periodically */
static void
ring_wait(SiftParRun *r)
{
	MorselRing   *g = &r->ring;

	pthread_mutex_lock(&g->mu);
	atomic_store_explicit(&g->leader_waiting, true, memory_order_seq_cst);
	{
		const uint32 rel = atomic_load_explicit(&g->released, memory_order_relaxed);
		const uint32 pub = atomic_load_explicit(&g->published, memory_order_relaxed);
		const bool	ready = rel < pub && atomic_load_explicit(&g->state[rel % g->slots], memory_order_seq_cst) != RING_RUN;

		if (!halted(r) && !ready)
		{
#ifdef __APPLE__
			struct timespec delay = {.tv_nsec = RING_POLL_NS};

			pthread_cond_timedwait_relative_np(&g->cv_reclaim, &g->mu, &delay);
#else
			struct timespec until;

			clock_gettime(CLOCK_MONOTONIC, &until);
			until.tv_nsec += RING_POLL_NS;
			until.tv_sec += until.tv_nsec / 1000000000;
			until.tv_nsec %= 1000000000;
			pthread_cond_timedwait(&g->cv_reclaim, &g->mu, &until);
#endif
		}
	}
	atomic_store_explicit(&g->leader_waiting, false, memory_order_relaxed);
	pthread_mutex_unlock(&g->mu);
	if (InterruptPending)
		CHECK_FOR_INTERRUPTS();
}

/* Thread 0: feeds lock-free, helps lock-free when full, reclaims lock-free */
static void
ring_leader(SiftParRun *r)
{
	MorselRing *g = &r->ring;

	while (!halted(r))
	{
		uint32		pub,
					rel,
					item;

		ring_reclaim(r);
		pub = atomic_load_explicit(&g->published, memory_order_relaxed);
		rel = atomic_load_explicit(&g->released, memory_order_relaxed);
		if (!atomic_load_explicit(&g->eof, memory_order_relaxed) && pub - rel < g->slots && ring_may_feed(r))
		{
			bool		made;

			CHECK_FOR_INTERRUPTS();
			made = r->ops->feed_slot(r->ctx, pub);
			if (made)
			{
				atomic_store_explicit(&g->state[pub % g->slots], RING_RUN, memory_order_relaxed);
				/* Publishing and entering the wait must see one another even without a mutex on the fast path. */
				atomic_store_explicit(&g->published, pub + 1, memory_order_seq_cst);
				if (atomic_load_explicit(&g->helpers_waiting, memory_order_seq_cst) > 0)
				{
					pthread_mutex_lock(&g->mu);
					pthread_cond_signal(&g->cv_work);
					pthread_mutex_unlock(&g->mu);
				}
			}
			else
			{
				atomic_store_explicit(&g->eof, true, memory_order_release);
				pthread_mutex_lock(&g->mu);
				pthread_cond_broadcast(&g->cv_work);
				pthread_mutex_unlock(&g->mu);
			}
		}
		else if (ring_try_claim(g, &item))
		{
			const uint8 st = ring_item(r, 0, item);

			atomic_store_explicit(&g->state[item % g->slots], st, memory_order_release);
		}
		else if (atomic_load_explicit(&g->eof, memory_order_relaxed) && rel == pub)
			break;
		else
			ring_wait(r);
	}
}

/* One thread: the leader makes an item, runs it, passes its slot on */
static void
ring_inline(SiftParRun *r)
{
	for (uint32 item = 0; !halted(r); item++)
	{
		uint8		st;

		CHECK_FOR_INTERRUPTS();
		if (!r->ops->feed_slot(r->ctx, item))
			break;
		st = ring_item(r, 0, item);
		atomic_store_explicit(&r->ring.published, item + 1, memory_order_relaxed);
		atomic_store_explicit(&r->ring.state[item % r->ring.slots], st, memory_order_relaxed);
		if (st == RING_FAILED)
			break;
		ring_settle_item(r, item, st == RING_REPLAY);
		atomic_store_explicit(&r->ring.released, item + 1, memory_order_relaxed);
	}
}

static void
phase1_ring(SiftParRun *r, int t)
{
	if (r->nthreads == 1)
		ring_inline(r);
	else if (t == 0)
		ring_leader(r);
	else
		ring_helper(r, t);
}

/* What the ring holds when the run ends before its items did: the leader passes it on (the items not folded are replayed when the run goes on on the backend path) */
static void
ring_close(SiftParRun *r, bool replay)
{
	MorselRing   *g = &r->ring;
	uint32		rel = atomic_load_explicit(&g->released, memory_order_relaxed);
	const uint32 pub = atomic_load_explicit(&g->published, memory_order_relaxed);

	if (r->ops->release_emits && (!r->completed || sift_errlatch_peek(&r->lt)))
		return;
	for (; rel < pub; rel++)
		ring_settle_item(r, rel, replay && atomic_load_explicit(&g->state[rel % g->slots], memory_order_relaxed) != RING_DONE);
	atomic_store_explicit(&g->released, rel, memory_order_relaxed);
}

static void
phase2_loop(SiftParRun *r, int t)
{
	SiftArena  *work = &r->ar->w[t].work;

	while (!halted(r))
	{
		const uint32 part = atomic_fetch_add_explicit(&r->next_part, 1, memory_order_relaxed);
		const SiftArenaMark mark = sift_arena_mark(work);
		SiftErr		err = {0};
		bool		ok;

		if (part >= r->nparts)
			return;
		ok = r->ops->phase2(r->ctx, t, part, work, &err);
		sift_arena_rewind(work, mark);
		if (!ok)
			return fail(r, &err);
		if (t == 0)
			CHECK_FOR_INTERRUPTS();
	}
}

static void
job_phase1(int worker, void *r)
{
	if (((SiftParRun *) r)->mode == SIFT_PAR_RING)
		phase1_ring(r, worker);
	else
		phase1_loop(r, worker);
}

static void
job_prepare(SiftParRun *r, int worker)
{
	while (!halted(r))
	{
		const uint32 t = atomic_fetch_add_explicit(&r->next_part, 1, memory_order_relaxed);
		SiftErr		err = {0};

		if (t >= (uint32) r->nthreads)
			return;
		if (!r->ops->prepare(r->ctx, (int) t, &err))
			fail(r, &err);
	}
}

static void
pool_prepare(int worker, void *arg)
{
	job_prepare(arg, worker);
}

static void
job_phase2(int worker, void *r)
{
	phase2_loop(r, worker);
}

static void
job_stop(void *r)
{
	run_halt(r);
}

static void
run_phase(SiftParRun *r, SiftParJobFn job, void (*loop) (SiftParRun *r, int t))
{
	if (r->nthreads > 1)
		sift_par_pool_start(r->nthreads, job, job_stop, r);
	loop(r, 0);
	if (r->nthreads > 1)
		sift_par_pool_wait();
}

/* What the threads did not fold when they stopped: the rest of the morsels they failed in, and what no thread claimed */
static uint32
leftover(const SiftParRun *r, SiftParRange *out)
{
	uint32		n = 0;

	if (r->mode == SIFT_PAR_RING)
		return 0;
	for (int t = 0; t < r->nthreads; t++)
		if (r->left[t].lo < r->left[t].hi)
			out[n++] = r->left[t];
	for (uint32 l = 0; l < r->q->n_lanes; l++)
	{
		const uint32 cur = pg_atomic_read_u32(&r->q->lanes[l].cursor);

		if (cur < r->q->lanes[l].end)
			out[n++] = (SiftParRange) {cur, r->q->lanes[l].end};
	}
	return n;
}

static void
run_phases(SiftParRun *r)
{
	SiftErr		err = {0};

	run_phase(r, job_phase1, r->mode == SIFT_PAR_RING ? phase1_ring : phase1_loop);
	if (halted(r))
		return;
	if (r->ops->seal != NULL && !r->ops->seal(r->ctx, &r->nparts, &err))
		return fail(r, &err);
	if (r->nparts > 0 && r->ops->prepare != NULL)
	{
		run_phase(r, pool_prepare, job_prepare);
		atomic_store_explicit(&r->next_part, 0, memory_order_relaxed);
	}
	if (r->nparts > 0 && !halted(r))
		run_phase(r, job_phase2, phase2_loop);
}

/* Whether the run stopped for memory, and the operator drains what it folded */
static bool
overflowed(SiftParRun *r, SiftErr *err)
{
	return sift_errlatch_get(&r->lt, err) && err->code == SIFT_ERR_WORK_MEM && r->ops->overflow_drain != NULL;
}

bool
sift_par_run(const SiftParCfg *cfg, const SiftParOps *ops, void *ctx, SiftParArenas *arenas, Relation rel)
{
	SiftParRun	r = {.ops = ops,.ctx = ctx,.ar = arenas,.mode = cfg->mode,.nthreads = cfg->nthreads};
	SiftErr		err;

	Assert(cfg->nthreads >= 1 && cfg->nthreads <= arenas->n);
	sift_errlatch_init(&r.lt);
	atomic_init(&r.halt, false);
	atomic_init(&r.next_part, 0);
	if (cfg->mode == SIFT_PAR_RING)
	{
		Assert(ops->feed_slot != NULL && ops->release_slot != NULL && cfg->ring_slots <= SIFT_PAR_RING_MAX);
		r.ring.slots = cfg->ring_slots > 0 ? cfg->ring_slots : Min(2 * cfg->nthreads, SIFT_PAR_RING_MAX);
		pthread_mutex_init(&r.ring.mu, NULL);
		atomic_init(&r.ring.published, 0);
		atomic_init(&r.ring.claimed, 0);
		atomic_init(&r.ring.released, 0);
		atomic_init(&r.ring.eof, false);
		atomic_init(&r.ring.helpers_waiting, 0);
		atomic_init(&r.ring.leader_waiting, false);
		for (uint32 item = 0; item < r.ring.slots; item++)
			atomic_init(&r.ring.state[item], RING_RUN);
		pthread_cond_init(&r.ring.cv_work, NULL);
#ifdef __APPLE__
		pthread_cond_init(&r.ring.cv_reclaim, NULL);
#else
		pthread_condattr_t attr;

		pthread_condattr_init(&attr);
		pthread_condattr_setclock(&attr, CLOCK_MONOTONIC);
		pthread_cond_init(&r.ring.cv_reclaim, &attr);
		pthread_condattr_destroy(&attr);
#endif
	}
	else
	{
		r.q = MemoryContextAllocAligned(CurrentMemoryContext, sift_morsel_size(1), SIFT_PAR_SHM_ALIGN, 0);
		sift_morsel_init(r.q, 1, &cfg->items, cfg->nthreads);
	}
	PG_TRY();
	{
		run_phases(&r);
		r.completed = true;
	}
	PG_FINALLY();
	{
		if (r.nthreads > 1 && sift_par_pool_busy())
		{
			job_stop(&r);
			sift_par_pool_drain();
		}
		if (r.mode == SIFT_PAR_RING && !(r.completed && overflowed(&r, &err)))
			ring_close(&r, false);
		if (r.mode == SIFT_PAR_RING)
		{
			pthread_cond_destroy(&r.ring.cv_work);
			pthread_cond_destroy(&r.ring.cv_reclaim);
			pthread_mutex_destroy(&r.ring.mu);
		}
	}
	PG_END_TRY();
	if (sift_errlatch_get(&r.lt, &err))
	{
		SiftParRange left[SIFT_PAR_MAX_THREADS + SIFT_MORSEL_LANES];

		if (err.code != SIFT_ERR_WORK_MEM || ops->overflow_drain == NULL)
			sift_err_rethrow(rel, &err);
		if (r.mode == SIFT_PAR_RING)
			ring_close(&r, true);
		ops->overflow_drain(ctx, left, leftover(&r, left));
		if (r.q != NULL)
			pfree(r.q);
		return false;
	}
	if (ops->finish != NULL)
		ops->finish(ctx);
	if (r.q != NULL)
		pfree(r.q);
	return true;
}
