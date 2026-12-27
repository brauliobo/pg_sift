#ifndef SIFT_CORE_PAR_FFI_H
#define SIFT_CORE_PAR_FFI_H

#include "postgres.h"
#include "port/atomics.h"
#include "core/par/portable.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
#include "core/scan_types.h"
#include "core/host.h"
#include "storage/spin.h"

#define SIFT_PAR_MAX_THREADS	256	/* the backend's thread and its helpers */

/* Runs on helper thread worker (1 .. nthreads - 1) */
typedef void (*SiftParJobFn) (int worker, void *ctx);
/* Makes every fn of the job return, at its next unit of work: the backend calls it, and waits for the job, when it exits in the middle of one */
typedef void (*SiftParStopFn) (void *ctx);
/* Runs on a helper thread when it ends, for what the thread holds that only it can free (the decompression contexts of its thread) */

/* Whether this process may have pool threads: a backend, not a parallel worker (a thread of the pool and a fork of the postmaster never meet) */
extern bool sift_par_pool_usable(void);
/*
 * The threads a statement may use, the backend's own included: max_parallel_workers_per_gather + 1, at most max_parallel_workers + 1 and SIFT_PAR_MAX_THREADS; 1 when the pool is not usable here,
 * when sift.parallel_scan is off or max_parallel_workers is 0, and while a job is in flight (what runs on the backend thread meanwhile, a callback of the job's operator, runs alone)
 */
extern int	sift_par_pool_threads(void);

/*
 * Wakes up to nthreads - 1 helpers (created as needed) to run fn(worker, ctx): as many as max_parallel_workers leaves to the server and the system lets the process make, maybe none (the job is then
 * the backend's alone); a job is started only when the one before it was waited for
 */
extern void sift_par_pool_start(int nthreads, SiftParJobFn fn, SiftParStopFn stop, void *ctx);
/* Returns when every helper of the job has returned from fn: none touches the job's memory after that; checks interrupts while waiting */
extern void sift_par_pool_wait(void);
/* Drains helpers after stop without throwing on a second interrupt (PG_FINALLY / before_shmem_exit) */
extern void sift_par_pool_drain(void);
extern bool sift_par_pool_busy(void);
#ifdef SIFT_TESTING
/* Helper threads of the pool that have not ended */
extern int	sift_par_pool_live(void);
#endif

/* the most granules of a claim: 8 * 8192 rows */

typedef struct SiftMorsel
{
	uint32		part;
	uint32		first;			/* the first granule of the run, within the part */
	uint32		n;
	bool		stolen;			/* true when claimed from another participant's lane */
} SiftMorsel;

/* the lanes of a queue: the most that the participants are spread over */
#define SIFT_MORSEL_LANES		32

typedef struct SiftMorselLane
{
	pg_atomic_uint32 cursor;	/* the next granule of the lane's share of the flat list */
	uint32		end;			/* one past its last */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftMorselLane;

typedef struct SiftMorselQueue
{
	uint32		total;
	uint32		n_parts;
	uint32		n_participants;
	uint32		n_lanes;
	pg_atomic_uint32 active_mask;	/* bit l set = lane l may still have granules */
	pg_atomic_uint32 steal_hint;	/* lane index hint for O(1) work stealing */
	SiftMorselLane lanes[SIFT_MORSEL_LANES] pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	SiftAtomicBound topn_theta pg_attribute_aligned(2 * PG_CACHE_LINE_SIZE);
	uint32		part_start[FLEXIBLE_ARRAY_MEMBER];	/* n_parts + 1: the flat index of the first granule of each part, then the total */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftMorselQueue;

/* The alignment of every shared block that holds a queue: its base and the offsets of the queues in it */
#define SIFT_PAR_SHM_ALIGN		(2 * PG_CACHE_LINE_SIZE)

StaticAssertDecl(_Alignof(SiftMorselQueue) == SIFT_PAR_SHM_ALIGN, "a queue is placed at the alignment of its type");
StaticAssertDecl(sizeof(SiftMorselLane) == PG_CACHE_LINE_SIZE && offsetof(SiftMorselQueue, lanes) == PG_CACHE_LINE_SIZE,
				 "every lane of the morsel queue is alone on its cache line");

/* The bytes of the queue of n_parts parts */
extern Size sift_morsel_size(uint32 n_parts);
/* Fills q (sift_morsel_size(n_parts) bytes) for the parts with granules[p] granules, shared by n_participants participants */
extern void sift_morsel_init(SiftMorselQueue *q, uint32 n_parts, const uint32 *granules, uint32 n_participants);
/* Like sift_morsel_init, but partitions lanes by cumulative estimated work instead of raw granule count (work == NULL: uniform per granule) */
extern void sift_morsel_init_weighted(SiftMorselQueue *q, uint32 n_parts, const uint32 *granules, const uint64 *work, uint32 n_participants);

/* The next run of granules for the participant (0 .. n_participants - 1), false when the list is consumed */
extern bool sift_morsel_claim(SiftMorselQueue *q, uint32 participant, SiftMorsel *m);

/* The memory of each thread, made by the leader before the run and freed with its context */
typedef struct SiftParThreadArenas
{
	SiftArena	scratch;		/* one morsel's decode: rewound before each */
	SiftArena	state;			/* what phase 1 leaves for phase 2: the partition streams, the table of a thread, its K best */
	SiftArena	work;			/* phase 2: rewound after each partition */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftParThreadArenas;

StaticAssertDecl(sizeof(SiftParThreadArenas) % PG_CACHE_LINE_SIZE == 0, "each thread's arenas own whole cache lines");

typedef struct SiftParArenas
{
	uint32		n;
	SiftParThreadArenas w[SIFT_PAR_MAX_THREADS];
} SiftParArenas;

extern SiftParArenas *sift_par_arenas_create(MemoryContext cx, uint32 nthreads, size_t scratch_bytes, size_t state_bytes, size_t work_bytes);

typedef struct SiftParRange
{
	uint32		lo;
	uint32		hi;
} SiftParRange;

typedef enum SiftParMode
{
	SIFT_PAR_RANGE = 0,			/* the items [0, items) are split in guided morsels that every thread takes */
	SIFT_PAR_RING = 1			/* the leader makes the items one by one into a ring of ring_slots slots (SiftParOps.feed), every thread takes the ones that are made */
} SiftParMode;

/* The ring of a run in RING mode: at most this many slots */
#define SIFT_PAR_RING_MAX		(2 * SIFT_PAR_MAX_THREADS)

/* A run: RANGE: the items [0, items) are split in morsels; RING: the items are what feed makes. Phase 2 has the partitions that seal returns */
typedef struct SiftParCfg
{
	SiftParMode mode;
	uint32		nthreads;		/* 1: every phase runs on the leader, with no wakeup of the pool */
	uint32		items;			/* RANGE: the number of items */
	uint32		ring_slots;		/* RING: the slots, 1 .. SIFT_PAR_RING_MAX (0: twice the threads); item i is in slot i % ring_slots */
} SiftParCfg;

typedef struct SiftParOps
{
	/*
	 * RING, the leader (the server may be called): makes item `item` in its slot, the next after the ones made; false: there are no more. The slot is not touched by the leader after
	 * feed returns until release.
	 */
	bool		(*feed_slot) (void *ctx, uint32 item);
	/* RING, the leader: item is done on every thread, or was replayed: its slot is free, in the order of the items */
	void		(*release_slot) (void *ctx, uint32 item);
	/* RING, the leader (NULL: always): false holds feed_slot back until a release changes the answer; it is true while no item is made and not released */
	bool		(*may_feed) (void *ctx);
	/* RING: release_slot delivers the item (the server is called): a run that fails does not release the items it leaves, which are not done */
	bool		release_emits;
	/*
	 * RING, the leader: phase 1 of the item said SIFT_ERR_ARENA_FULL or SIFT_ERR_SERIAL, so that nothing of it is folded: it is the backend path's, and its slot is still the item's. Runs
	 * before release_slot, in the order of the items.
	 */
	void		(*fallback_item) (void *ctx, uint32 item);
	/*
	 * Thread `worker`: the items [lo, hi) (RING: the item lo). false, with err filled, when it stops before the end: *done is the number of items from lo that are in. SIFT_ERR_WORK_MEM is the
	 * memory of the thread: the others stop, and overflow_drain follows. RING: SIFT_ERR_ARENA_FULL and SIFT_ERR_SERIAL leave the item to fallback_item and the run goes on.
	 */
	bool		(*phase1) (void *ctx, int worker, uint32 lo, uint32 hi, SiftArena *scratch, uint32 *done, SiftErr *err);
	bool		(*prepare) (void *ctx, int worker, SiftErr *err);
	/* The leader, after every thread has left phase 1: the partitions of phase 2 (0: the answer is done). May call the server */
	bool		(*seal) (void *ctx, uint32 *nparts, SiftErr *err);
	/* Thread `worker`: partition `part`; work is rewound after it */
	bool		(*phase2) (void *ctx, int worker, uint32 part, SiftArena *work, SiftErr *err);
	/* The leader, when every phase is done: merges the threads' results and emits them. May call the server */
	void		(*finish) (void *ctx);
	/* The leader, after SIFT_ERR_WORK_MEM: delivers everything that is folded, and the items that are not (left) are for the serial path. May call the server */
	void		(*overflow_drain) (void *ctx, const SiftParRange *left, uint32 nleft);
} SiftParOps;

/*
 * Runs the operator on cfg->nthreads threads: the leader is thread 0. A thread of the pool is started in PG_TRY and waited for in PG_FINALLY, so that an error, a cancel or a statement timeout of
 * the leader leaves none running; every thread reads sift_par_pool_cancelled between its units of work. The first error of a thread is raised on the leader as the backend path raises it
 * (rel: its index, or NULL), except SIFT_ERR_WORK_MEM, which hands the operator to overflow_drain and returns false: the caller goes on with the items in left on the serial path.
 */
extern bool sift_par_run(const SiftParCfg *cfg, const SiftParOps *ops, void *ctx, SiftParArenas *arenas, Relation rel);

struct SiftPartDesc;
struct SiftStrMemo;

typedef struct SiftPinWin SiftPinWin;
typedef struct SiftPinSlot SiftPinSlot;

/* Whether the rows of the part are all visible to the snapshot, so that no row of it needs a look at the heap: the consumer's word */
typedef bool (*SiftPinPartOk) (void *arg, const struct SiftPartDesc *d);

/* A window of nslots slots for the scan of rel; leaves: the leaves (columns of the schema) the consumer decodes, which the leader reads with the columns of the predicates */
extern SiftPinWin *sift_pin_win_new(Relation rel, Snapshot snap, const int *leaves, int nleaves, uint32 nslots, SiftPinPartOk part_ok, void *part_arg);

/* What the window holds: granules and their rows */
extern uint32 sift_pin_win_items(const SiftPinWin *w);
/* The granules the scan offered and the window did not take: their rows went through the scan */
extern uint32 sift_pin_win_refused(const SiftPinWin *w);

/* The leader: the slot of item is filled from the granule job of the list / free again / the granule job is run through the scan. w is the window */
extern bool sift_pin_win_feed(SiftPinWin *w, uint32 item, uint32 job);
extern void sift_pin_win_release(SiftPinWin *w, uint32 item);

/* The slot of an item that was fed and not released: read only */
extern const SiftPinSlot *sift_pin_win_slot(const SiftPinWin *w, uint32 item);

/* The pins and the memory of the window: after the run, before the scan ends */
extern void sift_pin_win_end(SiftPinWin *w);

/* A thread (pure C: the memory is the arena, the error is data). The memo of the strings its filters kept, zeroed for the granule */
extern struct SiftStrMemo *sift_pin_memo_new(SiftArena *a);
/*
 * Filter: the rows of the granule that no deletion vector kills and every predicate the chunks decide passes, as a bitmap of SIFT_PIN_ACTIVE_WORDS words, and their number; memo: the memo of
 * sift_pin_memo_new. SIFT_ERR_SERIAL for a predicate the stored chunk cannot test.
 */
extern bool sift_pin_slot_filter_a(const SiftPinSlot *sl, SiftArena *a, SiftErr *err, struct SiftStrMemo *memo, uint64 *active, uint32 *nactive);

#define SIFT_PAR_BUDGET_MIN_SLICE	((uint64) 64 * 1024)

typedef struct SiftParMemBudget
{
	uint64		total_budget;
	pg_atomic_uint32 active_workers;
	uint32		slots;
	pg_atomic_uint64 reserved_bytes;
	uint64		leader_bytes;
	uint64		slot_bytes;
	uint64		peak_reserved;
	uint32		generation;
	uint32		claimed;
	slock_t		lock;
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftParMemBudget;

StaticAssertDecl(sizeof(SiftParMemBudget) == PG_CACHE_LINE_SIZE,
				 "SiftParMemBudget occupies exactly one cache line");

static inline bool
sift_par_budget_init(SiftParMemBudget *b, uint64 total_budget, uint64 reserved_bytes)
{
	if (reserved_bytes > total_budget)
		return false;
	memset(b, 0, sizeof(*b));
	b->total_budget = total_budget;
	pg_atomic_init_u32(&b->active_workers, 0);
	pg_atomic_init_u64(&b->reserved_bytes, reserved_bytes);
	b->peak_reserved = reserved_bytes;
	SpinLockInit(&b->lock);
	return true;
}

static inline uint64
sift_par_budget_worker_limit(const SiftParMemBudget *b, uint32 slots, uint64 minimum)
{
	const uint64 reserved = pg_atomic_read_u64((pg_atomic_uint64 *) &b->reserved_bytes);
	const uint64 slice = slots > 0 ? (b->total_budget - reserved) / slots : 0;

	return slice >= minimum ? slice : 0;
}

static inline bool
sift_par_budget_reset(SiftParMemBudget *b)
{
	if (pg_atomic_read_u32(&b->active_workers) != 0 || b->generation == UINT32_MAX)
		return false;
	b->generation++;
	b->claimed = 0;
	b->peak_reserved = pg_atomic_read_u64(&b->reserved_bytes);
	return true;
}

static inline bool
sift_par_budget_close(SiftParMemBudget *b, uint32 launched)
{
	bool		ok;

	SpinLockAcquire(&b->lock);
	ok = launched >= b->claimed && launched <= b->slots;
	if (ok)
		b->slots = launched;
	SpinLockRelease(&b->lock);
	return ok;
}

/* A slot is held through partition output, independently of barrier membership. */
static inline bool
sift_par_budget_join(SiftParMemBudget *b, uint32 generation)
{
	bool		ok;
	uint32		active;

	SpinLockAcquire(&b->lock);
	active = pg_atomic_read_u32(&b->active_workers);
	ok = generation == b->generation && b->claimed < b->slots && b->slot_bytes > 0;
	if (ok)
	{
		const uint64 reserved = pg_atomic_read_u64(&b->reserved_bytes) + (active + 1) * b->slot_bytes;

		Assert(reserved <= b->total_budget);
		b->claimed++;
		b->peak_reserved = Max(b->peak_reserved, reserved);
		pg_atomic_write_u32(&b->active_workers, active + 1);
	}
	SpinLockRelease(&b->lock);
	return ok;
}

static inline bool
sift_par_budget_leave(SiftParMemBudget *b, uint32 generation)
{
	bool		ok;
	uint32		active;

	SpinLockAcquire(&b->lock);
	active = pg_atomic_read_u32(&b->active_workers);
	ok = generation == b->generation && active > 0;
	if (ok)
		pg_atomic_write_u32(&b->active_workers, active - 1);
	SpinLockRelease(&b->lock);
	return ok;
}

#endif	/* SIFT_CORE_PAR_FFI_H */
