#ifndef SIFT_CORE_PG_H
#define SIFT_CORE_PG_H
extern void (*const sift_vtbl_runtime_crt_host[])(void);
extern void (*const sift_vtbl_runtime_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg_testing[])(void);
#include "postgres.h"
#include "storage/ipc.h"
extern PGDLLIMPORT int sift_shared_cache_kb;
extern PGDLLIMPORT int sift_max_server_memory_usage;
typedef enum SiftMemAdmitState
{
	SIFT_ADMIT_OK = 0,			/* below 80% watermark */
	SIFT_ADMIT_SPILL = 1,		/* >= 80% soft watermark: spill aggressively */
	SIFT_ADMIT_DENY = 2			/* >= 100% hard limit: refuse/backpressure before OOM */
} SiftMemAdmitState;
extern Size sift_shm_server_memory_limit(void);
extern Size sift_shm_server_memory_used(void);
#define sift_shm_mem_pressure ((SiftMemAdmitState (*)(Size extra)) sift_vtbl_runtime_crt_host[60])
extern bool sift_shm_mem_admit(Size bytes);
extern void sift_shm_mem_release(Size bytes);
#ifdef SIFT_TESTING
#define sift_shm_backend_cache_reserved ((Size (*)(void)) sift_vtbl_runtime_host_pg_testing[14])
#endif
#ifdef SIFT_TEST_CHECK_H
#include "utils/dsa.h"
static inline void
sift_shm_register_before_exit(pg_on_exit_callback fn, Datum arg)
{
	before_shmem_exit(fn, arg);
}
static inline void
sift_shm_register_dsa_exit(pg_on_exit_callback fn, Datum arg)
{
	before_shmem_exit(fn, arg);
}
static inline bool
sift_shm_is_exiting(void)
{
	return false;
}
static inline MemoryContext
sift_shm_create_context(const char *name)
{
	(void) name;
	return NULL;
}
static inline void
sift_shm_drop_context(MemoryContext *cx)
{
	*cx = NULL;
}
#else
#include "utils/dsa.h"
#include "utils/memutils.h"
extern void sift_shm_exit_after_connect(void);
extern void sift_shm_register_before_exit(pg_on_exit_callback fn, Datum arg);
extern void sift_shm_register_dsa_exit(pg_on_exit_callback fn, Datum arg);
extern bool sift_shm_is_exiting(void);
extern MemoryContext sift_shm_create_context(const char *name);
static inline void
sift_shm_drop_context(MemoryContext *cx)
{
	if (*cx != NULL)
	{
		MemoryContextDelete(*cx);
		*cx = NULL;
	}
}
#endif
#include "postgres.h"
#include "port/atomics.h"
#include "port/pg_bitutils.h"
#ifdef SIFT_SHM_STANDALONE
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <setjmp.h>
#define SIFT_SHM_MAX_PROCS	128
typedef pthread_mutex_t SiftShmLock;
extern sem_t sift_shm_sems[SIFT_SHM_MAX_PROCS];
extern __thread int sift_shm_procno;
extern void sift_shm_wake(int procno);
static inline int
sift_shm_my_procno(void)
{
	return sift_shm_procno;
}
static inline void
sift_shm_lock_init(SiftShmLock *lock, int tranche_id)
{
	(void) tranche_id;
	pthread_mutex_init(lock, NULL);
}
static inline void
sift_shm_lock(SiftShmLock *lock)
{
	pthread_mutex_lock(lock);
}
static inline void
sift_shm_lock_shared(SiftShmLock *lock)
{
	pthread_mutex_lock(lock);
}
static inline void
sift_shm_unlock(SiftShmLock *lock)
{
	pthread_mutex_unlock(lock);
}
static inline void
sift_shm_wait(void)
{
	while (sem_wait(&sift_shm_sems[sift_shm_procno]) != 0)
		;
}
static inline void
sift_shm_wait_done(void)
{
}
#define SIFT_SHM_HOLD_INTERRUPTS()
#define SIFT_SHM_RESUME_INTERRUPTS()
#ifndef SIFT_SHM_INTERRUPTS_HOOK
static inline bool
sift_shm_interrupts_pending(void)
{
	return false;
}
static inline void
sift_shm_check_interrupts(void)
{
}
#endif
static inline void
sift_shm_backoff(int tries)
{
	(void) tries;
}
#else
#include "miscadmin.h"
#include "storage/s_lock.h"
#include "storage/ipc.h"
#include "storage/latch.h"
#include "storage/lwlock.h"
#include "storage/proc.h"
#include "storage/procnumber.h"
#include "utils/wait_event.h"
typedef LWLock SiftShmLock;
static inline int
sift_shm_my_procno(void)
{
	return MyProcNumber;
}
static inline void
sift_shm_lock_init(SiftShmLock *lock, int tranche_id)
{
	LWLockInitialize(lock, tranche_id);
}
static inline void
sift_shm_lock(SiftShmLock *lock)
{
	LWLockAcquire(lock, LW_EXCLUSIVE);
}
static inline void
sift_shm_lock_shared(SiftShmLock *lock)
{
	LWLockAcquire(lock, LW_SHARED);
}
static inline void
sift_shm_unlock(SiftShmLock *lock)
{
	LWLockRelease(lock);
}
static inline void
sift_shm_wake(int procno)
{
	SetLatch(&GetPGProcByNumber(procno)->procLatch);
}
static inline void
sift_shm_wait(void)
{
	static uint32 wait_event;
	if (wait_event == 0)
		wait_event = WaitEventExtensionNew("SiftShmCombiner");
	(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, 10, wait_event);
	ResetLatch(MyLatch);
}
static inline void
sift_shm_backoff(int tries)
{
	static uint32 wait_event;
	if (tries < 8)
		return;
	if (wait_event == 0)
		wait_event = WaitEventExtensionNew("SiftShmCombiner");
	(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, Min(tries - 7, 10), wait_event);
	ResetLatch(MyLatch);
}
static inline bool
sift_shm_interrupts_pending(void)
{
	return InterruptHoldoffCount == 0 &&
		((QueryCancelPending && QueryCancelHoldoffCount == 0) || ProcDiePending);
}
static inline void
sift_shm_check_interrupts(void)
{
	CHECK_FOR_INTERRUPTS();
}
static inline void
sift_shm_wait_done(void)
{
	SetLatch(MyLatch);
}
#define SIFT_SHM_HOLD_INTERRUPTS()		HOLD_INTERRUPTS()
#define SIFT_SHM_RESUME_INTERRUPTS()	RESUME_INTERRUPTS()
#endif							/* SIFT_SHM_STANDALONE */
static inline void
sift_spin_backoff_no_cfi(uint32 *spins)
{
	uint32		n = *spins;
	uint32		delay = UINT32_C(1) << (n < 6 ? n : 6);
	for (uint32 k = 0; k < delay; k++)
#ifndef SIFT_SHM_STANDALONE
		pg_spin_delay();
#else
		sched_yield();
#endif
	*spins = n + 1;
}
#define SIFT_COMB_NONE			UINT32_MAX
#define SIFT_COMB_POOL_SLOTS	64		/* the slots of one shard of the pool */
#define SIFT_COMB_SHARDS		16
#define SIFT_COMB_MAX_SLOTS		(SIFT_COMB_POOL_SLOTS * SIFT_COMB_SHARDS)
#define SIFT_COMB_BATCH_MAX		32
#define SIFT_COMB_HOT_STREAK	2
typedef struct SiftCombHdr
{
	pg_atomic_uint32 state;
	uint32		next;
	int32		procno;
	uint32		result;			/* written by apply() */
	uint64		out;			/* written by apply() */
} SiftCombHdr;
StaticAssertDecl(sizeof(SiftCombHdr) == 24, "SiftCombHdr must stay 24 bytes");
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftCombQueue
{
	SiftShmLock lock;
	pg_atomic_uint32 wait_head;
	pg_atomic_uint32 contend_streak;
	pg_atomic_uint32 hot_epoch;
	uint32		appliers;		/* the leaders that apply a batch with the queue lock let go (apply_unlocked); read and written under the lock */
#if defined(SIFT_TESTING) && !defined(SIFT_SHM_STANDALONE)
	pg_atomic_uint32 test_gathering;
#endif
} SiftCombQueue;
StaticAssertDecl(sizeof(SiftCombQueue) == PG_CACHE_LINE_SIZE, "SiftCombQueue must occupy exactly one cache line");
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftCombShard
{
	pg_atomic_uint64 free_mask;
} SiftCombShard;
typedef struct SiftCombPool
{
	SiftCombShard shard[SIFT_COMB_SHARDS];
} SiftCombPool;
StaticAssertDecl(sizeof(SiftCombShard) == PG_CACHE_LINE_SIZE, "a shard of the pool occupies exactly one cache line");
typedef struct SiftCombArena
{
	SiftCombPool *pool;
	char	   *slots;
	Size		stride;
} SiftCombArena;
typedef struct SiftCombOps
{
	bool		(*same_group) (const SiftCombHdr *lead, const SiftCombHdr *other);
	void		(*apply) (void *ctx, SiftCombHdr *const *batch, uint32 n);
	uint32		max_batch;
	uint32		gather_spins;	/* where the queue is hot, the leader waits for this many pauses for the writers that find the lock busy to join its batch (0: it does not) */
	bool		apply_unlocked;	/* apply() is safe beside another of the group (it retries where one moved what it read): the queue lock is let go before it, so a batch's I/O holds no queue, and the writers park until it ends */
} SiftCombOps;
extern void sift_comb_submit(const SiftCombArena *arena, SiftCombQueue *q, const SiftCombOps *ops, void *ctx, SiftCombHdr *req, Size used);
#include "postgres.h"
#include "storage/lmgr.h"
#include "storage/lock.h"
#include "storage/lwlock.h"
#include "storage/relfilelocator.h"
#include "utils/rel.h"
#include "core/cpu.h"
#include "storage/block.h"
#include "nodes/extensible.h"
#include "nodes/plannodes.h"
#include "optimizer/cost.h"
#include "utils/memutils.h"
#include "utils/relcache.h"
#define SIFT_LOCK_REL_BULK_BLKNO	0xFFFFE000U		/* a sift_table row locker's intention or coarse lock of the whole relation (table/f2/lock/ffi.h) */
#define SIFT_LOCK_PART_ESC_BASE		0xFFFFE001U		/* the same for one partition, one of SIFT_LOCK_PART_ESC_SLOTS by its number */
#define SIFT_LOCK_PART_ESC_SLOTS	4095U
#define SIFT_UNIQUE_LOCK_BASE		0xFFFF8000U		/* the rows of one key of a unique index, one of SIFT_UNIQUE_LOCK_SLOTS by the hash of the key: held from the lookup of a key to the write of its row (f2_unique.c) */
#define SIFT_UNIQUE_LOCK_SLOTS		16384U
#define SIFT_PART_LOCK_STRIPES		4096U
#define SIFT_F2_MAINT_LOCK_BLKNO	0xFFFFF800U		/* relation-wide maintenance, VACUUM, the orphan sweep, block-ownership check */
#define SIFT_F2_SPLIT_LOCK_BLKNO	0xFFFFF803U		/* the splits of partitions and the rewrites of the scope directory */
#define SIFT_F2_VACUUM_READ_LOCK_BLKNO 0xFFFFF804U	/* shared by the VACUUM runs that read the manifest; the reclaim of the allocator only tries it, exclusive, and frees no extent while it is held (core/ffi.h) */
#define SIFT_F2_LINEAGE_LOCK_BLKNO	0xFFFFF805U		/* serializes durable compaction lineage log updates before SIFT_PART_CHANGE */
static inline bool
sift_f2_maint_lock_try(Relation rel)
{
	return ConditionalLockPage(rel, SIFT_F2_MAINT_LOCK_BLKNO, ExclusiveLock);
}
static inline void
sift_f2_maint_lock_release(Relation rel)
{
	UnlockPage(rel, SIFT_F2_MAINT_LOCK_BLKNO, ExclusiveLock);
}
#define SIFT_VM_LOCK_BASE		0xFFFFF820U
StaticAssertDecl(SIFT_UNIQUE_LOCK_BASE >= 0xFFFF0000U, "the unique key locks are above the blocks of a relation");
StaticAssertDecl(SIFT_UNIQUE_LOCK_BASE + SIFT_UNIQUE_LOCK_SLOTS <= SIFT_LOCK_REL_BULK_BLKNO, "the unique key locks end before the row lock escalation blocks");
StaticAssertDecl(SIFT_LOCK_REL_BULK_BLKNO >= 0xFFFF0000U, "the row lock escalation blocks are above the blocks of a relation");
StaticAssertDecl(SIFT_LOCK_PART_ESC_BASE == SIFT_LOCK_REL_BULK_BLKNO + 1U, "the partition escalation blocks follow the relation's");
StaticAssertDecl(SIFT_LOCK_PART_ESC_BASE + SIFT_LOCK_PART_ESC_SLOTS <= SIFT_F2_MAINT_LOCK_BLKNO, "the escalation blocks end before the F2 locks");
StaticAssertDecl(SIFT_F2_SPLIT_LOCK_BLKNO < InvalidBlockNumber, "the F2 locks are valid block numbers");
StaticAssertDecl((SIFT_PART_LOCK_STRIPES & (SIFT_PART_LOCK_STRIPES - 1)) == 0, "the stripes are a power of two");
typedef SiftCombQueue SiftPartStripe;
typedef struct SiftPartLockShm
{
	SiftPartStripe stripe[SIFT_PART_LOCK_STRIPES];
} SiftPartLockShm;
StaticAssertDecl(sizeof(SiftPartLockShm) == 512 * 1024, "the partition lock stripes are 512 kB");
extern uint32 sift_part_shard_stripe(const RelFileLocator *locator, uint64 part_id, uint32 shard);
extern uint32 sift_part_lock_stripe(const RelFileLocator *locator, uint32 part_id);
extern SiftPartStripe *sift_part_stripes(void);
extern bool sift_part_lock_conditional(const RelFileLocator *locator, uint32 part_id, LWLockMode mode);
extern void sift_part_unlock(const RelFileLocator *locator, uint32 part_id);
extern void sift_part_lock_pair(const RelFileLocator *locator, uint32 part_a, uint32 part_b);
extern void sift_part_unlock_pair(const RelFileLocator *locator, uint32 part_a, uint32 part_b);
extern pg_atomic_uint64 *sift_part_append_counter(const RelFileLocator *locator, uint32 part_id);
extern uint64 sift_part_appends(const RelFileLocator *locator, uint32 part_id);
extern pg_atomic_uint64 *sift_part_cd_append_counter(const RelFileLocator *locator, uint32 part_id);
typedef enum SiftPartLockKind
{
	SIFT_PART_CHANGE = 0x51FA,
	SIFT_PART_FLUSH,
	SIFT_PART_COMPACT
} SiftPartLockKind;
static inline LOCKTAG
sift_part_lock_tag(LockRelId rel, uint32 part_id, SiftPartLockKind kind)
{
	LOCKTAG		tag;
	SET_LOCKTAG_ADVISORY(tag, rel.dbId, rel.relId, part_id, kind);
	return tag;
}
extern bool sift_part_lock_acquire(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode, bool nowait);
extern void sift_part_lock_release(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode);
extern bool sift_part_lock_mode_held(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode);
#define SIFT_MC_SLOTS			SIFT_COMB_MAX_SLOTS
#define SIFT_MC_QUEUES			512
#define SIFT_MC_MAX_BATCH		32
#define SIFT_MC_ENTRY_BYTES		192
#define SIFT_MC_MAX_RELEASE		16
typedef struct SiftManifestExtent
{
	BlockNumber start;
	uint32		nblocks;
} SiftManifestExtent;
typedef struct SiftManifestEntryDelta
{
	uint64		part_id;
	uint64		min_xid;
	uint64		key_least_gen;
	uint32		nrelease;
	uint32		key_sig;
	uint8		entry[SIFT_MC_ENTRY_BYTES];
	SiftManifestExtent release[SIFT_MC_MAX_RELEASE];
	BlockNumber release_blk;
	uint32		pad;
} SiftManifestEntryDelta;
StaticAssertDecl(sizeof(SiftManifestEntryDelta) == 40 + SIFT_MC_ENTRY_BYTES + 8 * SIFT_MC_MAX_RELEASE,
				 "SiftManifestEntryDelta must carry no padding");
typedef struct SiftMcSlotHdr
{
	SiftCombHdr hdr;
	RelFileLocator locator;
} SiftMcSlotHdr;
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftMcSlot
{
	SiftMcSlotHdr h;
	SiftManifestEntryDelta delta;
} SiftMcSlot;
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftManifestCommitCombiner
{
	SiftCombPool pool;
	SiftCombQueue queues[SIFT_MC_QUEUES];
	SiftMcSlot	slots[SIFT_MC_SLOTS];
} SiftManifestCommitCombiner;
StaticAssertDecl(sizeof(SiftCombQueue) == PG_CACHE_LINE_SIZE, "the per-relation queue is one cache line");
StaticAssertDecl(sizeof(SiftMcSlot) % PG_CACHE_LINE_SIZE == 0, "slots are cache-line multiples");
StaticAssertDecl(offsetof(SiftManifestCommitCombiner, queues) == sizeof(SiftCombPool), "the queues follow the lines of the pool");
StaticAssertDecl(SIFT_MC_MAX_BATCH <= SIFT_COMB_BATCH_MAX, "a batch cannot exceed the pool");
typedef uint64 (*SiftMcPublishFn) (void *ctx, const SiftManifestEntryDelta *const *deltas, uint32 n);
extern uint64 sift_mc_commit(SiftManifestCommitCombiner *mc, const RelFileLocator *rel, const SiftManifestEntryDelta *delta, SiftMcPublishFn publish, void *ctx);
#if PG_VERSION_NUM >= 180000
static inline int
sift_plan_disabled(const Plan *plan, double *cost)
{
	*cost = plan->total_cost;
	return plan->disabled_nodes;
}
#else
static inline List *
sift_plan_kids(const Plan *plan)
{
	extern List *sift_plan_extra_children(const Plan *p);
	List	   *extra = sift_plan_extra_children(plan);
	if (extra != NIL)
		return extra;
	if (IsA(plan, SubqueryScan))
		return list_make1(((const SubqueryScan *) plan)->subplan);
	return NIL;
}
static inline bool
sift_node_disabled(const Plan *plan, const List *kids)
{
	switch (nodeTag(plan))
	{
		case T_NestLoop:
			return !enable_nestloop;
		case T_MergeJoin:
			return !enable_mergejoin;
		case T_HashJoin:
			return !enable_hashjoin;
		case T_Sort:
			return !enable_sort && plan->startup_cost >= disable_cost;
		case T_IncrementalSort:
			return !enable_incremental_sort || (!enable_sort && plan->startup_cost >= disable_cost);
		case T_BitmapHeapScan:
			return !enable_bitmapscan;
		case T_CustomScan:
			if (strcmp(((const CustomScan *) plan)->methods->CustomName, "Sift Hash Join") == 0)
				return !enable_hashjoin;
			return kids == NIL && plan->startup_cost >= disable_cost;
		default:
			return plan->lefttree == NULL && plan->righttree == NULL && kids == NIL && plan->startup_cost >= disable_cost;
	}
}
static inline int
sift_nodes_disabled(const Plan *plan)
{
	List	   *kids;
	int			nodes;
	ListCell   *lc;
	/* Match PG 18: CustomScan (Sift *) does not propagate its custom_plans' disabled_nodes,
	 * except Sift Batch Aggregate which propagates its streaming child's disabled_nodes. */
	if (IsA(plan, CustomScan) && strncmp(((const CustomScan *) plan)->methods->CustomName, "Sift ", 5) == 0 &&
		strcmp(((const CustomScan *) plan)->methods->CustomName, "Sift Batch Aggregate") != 0)
		return strcmp(((const CustomScan *) plan)->methods->CustomName, "Sift Hash Join") == 0 ? !enable_hashjoin : 0;
	kids = sift_plan_kids(plan);
	nodes = sift_node_disabled(plan, kids);
	if (plan->lefttree)
		nodes += sift_nodes_disabled(plan->lefttree);
	if (plan->righttree)
		nodes += sift_nodes_disabled(plan->righttree);
	foreach(lc, kids)
		nodes += sift_nodes_disabled((const Plan *) lfirst(lc));
	return nodes;
}
static inline int
sift_plan_disabled(const Plan *plan, double *cost)
{
	double		c = plan->total_cost;
	if (c >= disable_cost)
		c -= (double) (int64) (c / disable_cost) * disable_cost;
	*cost = c;
	return sift_nodes_disabled(plan);
}
#endif
typedef struct SiftErrCtx
{
	ErrorContextCallback cb;
	Oid			relid;
	uint64		segment;
	bool		segmented;
	const void *owner;			/* who froze the line below (sift_errctx_freeze); NULL: nobody */
	const char *what;			/* the frozen line: "index" or "table", and the name ("schema.name", empty: not frozen), kept in the scope so that no context it outlives holds it */
	char		name[2 * NAMEDATALEN + 2];
} SiftErrCtx;
#define sift_errctx_push ((void (*)(SiftErrCtx *ctx, Oid relid)) sift_vtbl_runtime_host_pg[33])
#define sift_errctx_pop ((void (*)(SiftErrCtx *ctx)) sift_vtbl_runtime_host_pg[32])
extern void sift_errctx_push_diagnostic(SiftErrCtx *ctx, Oid relid);
static inline void
sift_errctx_segment(SiftErrCtx *ctx, uint64 gen)
{
	ctx->segment = gen;
	ctx->segmented = true;
}
#define sift_errctx_freeze ((void (*)(const void *owner)) sift_vtbl_runtime_host_pg[30])
#define sift_errctx_thaw ((void (*)(const void *owner)) sift_vtbl_runtime_host_pg[34])
#define sift_errctx_frozen_name ((const char *(*)(Oid relid)) sift_vtbl_runtime_host_pg[31])
extern char *sift_errctx_name(Oid relid);
extern void sift_lane_alter_refuse(Relation index, const char *what);
static inline const char *
sift_error_keep(const char *s)
{
	return s == NULL ? NULL : MemoryContextStrdup(ErrorContext, s);
}
static inline ErrorData
sift_error_kept(const ErrorData *e)
{
	ErrorData	r = *e;
	r.filename = sift_error_keep(e->filename);
	r.funcname = sift_error_keep(e->funcname);
	r.domain = sift_error_keep(e->domain);
	r.context_domain = sift_error_keep(e->context_domain);
	r.message_id = sift_error_keep(e->message_id);
	return r;
}
static inline void __attribute__((noreturn))
sift_error_rethrow(const ErrorData *e)
{
	ErrorData	r = sift_error_kept(e);
	ReThrowError(&r);
}
static inline void __attribute__((noreturn))
sift_error_throw(const ErrorData *e)
{
	ErrorData	r = sift_error_kept(e);
	Assert(e->elevel == ERROR);
	ThrowErrorData(&r);
	pg_unreachable();
}
#include "storage/bufmgr.h"
extern Buffer sift_pg_extend_to(Relation rel, BufferAccessStrategy strategy, BlockNumber block);
extern void sift_pg_lock_extension(Relation rel);
extern uint32 sift_pg_extend_by(Relation rel, uint32 count);
extern void *sift_pg_resize_huge(MemoryContext context, void *ptr, Size size);
extern MemoryContext sift_pg_backend_context(void);
extern void *sift_pg_relation_cache(Relation rel);
extern void sift_pg_set_relation_cache(Relation rel, void *cache);
#ifdef SIFT_TESTING
extern void sift_test_consume_relcache_slot(void);
extern void sift_test_leak_allocations(void);
#endif
#endif /* SIFT_CORE_PG_H */
