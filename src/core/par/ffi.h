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
typedef void (*SiftParJobFn) (int worker, void *ctx);
typedef void (*SiftParStopFn) (void *ctx);
extern bool sift_par_pool_usable(void);
extern int	sift_par_pool_threads(void);
extern void sift_par_pool_start(int nthreads, SiftParJobFn fn, SiftParStopFn stop, void *ctx);
extern void sift_par_pool_wait(void);
extern void sift_par_pool_drain(void);
extern bool sift_par_pool_busy(void);
#ifdef SIFT_TESTING
extern int	sift_par_pool_live(void);
#endif
typedef struct SiftMorsel
{
	uint32		part;
	uint32		first;			/* the first granule of the run, within the part */
	uint32		n;
	bool		stolen;			/* true when claimed from another participant's lane */
} SiftMorsel;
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
extern Size sift_morsel_size(uint32 n_parts);
extern void sift_morsel_init(SiftMorselQueue *q, uint32 n_parts, const uint32 *granules, uint32 n_participants);
extern void sift_morsel_init_weighted(SiftMorselQueue *q, uint32 n_parts, const uint32 *granules, const uint64 *work, uint32 n_participants);
extern bool sift_morsel_claim(SiftMorselQueue *q, uint32 participant, SiftMorsel *m);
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
#define SIFT_PAR_RING_MAX		(2 * SIFT_PAR_MAX_THREADS)
typedef struct SiftParCfg
{
	SiftParMode mode;
	uint32		nthreads;		/* 1: every phase runs on the leader, with no wakeup of the pool */
	uint32		items;			/* RANGE: the number of items */
	uint32		ring_slots;		/* RING: the slots, 1 .. SIFT_PAR_RING_MAX (0: twice the threads); item i is in slot i % ring_slots */
} SiftParCfg;
typedef struct SiftParOps
{
	bool		(*feed_slot) (void *ctx, uint32 item);
	void		(*release_slot) (void *ctx, uint32 item);
	bool		(*may_feed) (void *ctx);
	bool		release_emits;
	void		(*fallback_item) (void *ctx, uint32 item);
	bool		(*phase1) (void *ctx, int worker, uint32 lo, uint32 hi, SiftArena *scratch, uint32 *done, SiftErr *err);
	bool		(*prepare) (void *ctx, int worker, SiftErr *err);
	bool		(*seal) (void *ctx, uint32 *nparts, SiftErr *err);
	bool		(*phase2) (void *ctx, int worker, uint32 part, SiftArena *work, SiftErr *err);
	void		(*finish) (void *ctx);
	void		(*overflow_drain) (void *ctx, const SiftParRange *left, uint32 nleft);
} SiftParOps;
extern bool sift_par_run(const SiftParCfg *cfg, const SiftParOps *ops, void *ctx, SiftParArenas *arenas, Relation rel);
struct SiftPartDesc;
struct SiftStrMemo;
typedef struct SiftPinWin SiftPinWin;
typedef struct SiftPinSlot SiftPinSlot;
typedef bool (*SiftPinPartOk) (void *arg, const struct SiftPartDesc *d);
extern SiftPinWin *sift_pin_win_new(Relation rel, Snapshot snap, const int *leaves, int nleaves, uint32 nslots, SiftPinPartOk part_ok, void *part_arg);
extern uint32 sift_pin_win_items(const SiftPinWin *w);
extern uint32 sift_pin_win_refused(const SiftPinWin *w);
extern bool sift_pin_win_feed(SiftPinWin *w, uint32 item, uint32 job);
extern void sift_pin_win_release(SiftPinWin *w, uint32 item);
extern const SiftPinSlot *sift_pin_win_slot(const SiftPinWin *w, uint32 item);
extern void sift_pin_win_end(SiftPinWin *w);
extern struct SiftStrMemo *sift_pin_memo_new(SiftArena *a);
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
#endif	/* SIFT_CORE_PAR_FFI_H */
