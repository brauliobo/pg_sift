#ifndef SIFT_CORE_PG_H
#define SIFT_CORE_PG_H

#include "postgres.h"
#include "core/shm/combiner.h"
#include "storage/lmgr.h"
#include "storage/lock.h"
#include "storage/lwlock.h"
#include "storage/relfilelocator.h"
#include "utils/rel.h"
#include "core/hash.h"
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

/* The stripe of a shard of a partition of a relation: the partition lock is the stripe of its shard 0 */
extern uint32 sift_part_shard_stripe(const RelFileLocator *locator, uint64 part_id, uint32 shard);
extern uint32 sift_part_lock_stripe(const RelFileLocator *locator, uint32 part_id);
extern SiftPartStripe *sift_part_stripes(void);

extern bool sift_part_lock_conditional(const RelFileLocator *locator, uint32 part_id, LWLockMode mode);
extern void sift_part_unlock(const RelFileLocator *locator, uint32 part_id);

/* Two partitions exclusive (a split, a merge): the lower stripe first, one lock where both are on the same stripe */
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

/* SQL advisory locks use field4 values 1 and 2, and the sift advisory gates use 2 through 4. */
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

/*
 * The partition's new SiftPartitionEntry image (192 bytes), the oldest transaction of the parts it added (0: none), the key of the parts it added (col/f2/ffi.h, 0: none of a sift_table), the
 * least generation of a part of its list (0: the list is not written again) and the extents its commit frees
 */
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

/* Under the relation's queue lock, once per batch: reads the PARTDIR tree once, applies deltas[0..n), takes Block 0 exclusively once, logs one record, publishes to the registry once; returns the new manifest_version */
typedef uint64 (*SiftMcPublishFn) (void *ctx, const SiftManifestEntryDelta *const *deltas, uint32 n);

/* Returns the manifest_version the batch of this delta published */
extern uint64 sift_mc_commit(SiftManifestCommitCombiner *mc, const RelFileLocator *rel, const SiftManifestEntryDelta *delta,
							 SiftMcPublishFn publish, void *ctx);

/*
 * The nodes of a plan that an enable_ setting disabled, and its cost, so that plans are ranked alike on every major: 18 counts the nodes apart from the cost. 17 has
 * disable_cost in the cost of each, which a nested loop multiplies by the rows of its outer side, so the nodes are counted in the tree: a leaf that carries the penalty in
 * its startup cost (a scan whose enable_ is off, or a path made to lose), a bitmap heap scan (it has the index scan below), a join or a sort whose enable_ is off. The cost of 17 is the plan's own, as PostgreSQL ranks it.
 */
#if PG_VERSION_NUM >= 180000
static inline int
sift_plan_disabled(const Plan *plan, double *cost)
{
	*cost = plan->total_cost;
	return plan->disabled_nodes;
}
#else
/* The plans below a node besides its left and right trees */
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
	List	   *kids = sift_plan_kids(plan);
	int			nodes = sift_node_disabled(plan, kids);
	ListCell   *lc;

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
	*cost = plan->total_cost;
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

/* Four stores: nothing is looked up until an error is reported. Pop before the relation can go away, in the order of the pushes */
extern void sift_errctx_push(SiftErrCtx *ctx, Oid relid);
extern void sift_errctx_pop(SiftErrCtx *ctx);

/* The scope of a function that reports what is wrong with an index (sift.check, col_verify, ...): the damage it finds is its answer, and does not take the index out of service */
extern void sift_errctx_push_diagnostic(SiftErrCtx *ctx, Oid relid);

/* The segment (generation) the errors from now on belong to */
static inline void
sift_errctx_segment(SiftErrCtx *ctx, uint64 gen)
{
	ctx->segment = gen;
	ctx->segmented = true;
}

static inline void
sift_errctx_whole(SiftErrCtx *ctx)
{
	ctx->segmented = false;
}

/*
 * Resolves the line of every scope on the stack that is not frozen yet and keeps it there until sift_errctx_thaw(owner), so that a report raised where no lock may be taken
 * (core/ffi.h) reads no catalog and no cache. A scope pushed after the freeze is not frozen
 */
extern void sift_errctx_freeze(const void *owner);
extern void sift_errctx_thaw(const void *owner);

/* "schema.name" of the relation of a frozen scope, NULL when no frozen scope is of it */
extern const char *sift_errctx_frozen_name(Oid relid);

/* "schema.name" of the relation, "OID n" when it is gone */
extern char *sift_errctx_name(Oid relid);

/* The one refusal of an ALTER INDEX that would leave the segments of an index that holds some under other options (0A000): the replacement is built beside it */
extern void sift_lane_alter_refuse(Relation index, const char *what);

static inline const char *
sift_error_keep(const char *s)
{
	return s == NULL ? NULL : MemoryContextStrdup(ErrorContext, s);
}

/*
 * e with its file, function, domains and message id in ErrorContext: ReThrowError and ThrowErrorData copy its message there but keep those, and a frame the error unwinds can delete the
 * context of a CopyErrorData copy (its PG_FINALLY) before the report reads them. They live until the error is flushed
 */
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

/* ReThrowError of a CopyErrorData copy */
static inline void __attribute__((noreturn))
sift_error_rethrow(const ErrorData *e)
{
	ErrorData	r = sift_error_kept(e);

	ReThrowError(&r);
}

/* ThrowErrorData of an ERROR, a CopyErrorData copy or the error of an ErrorSaveContext: raised as a new error, with the error context of the frame that throws it */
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

#endif	/* SIFT_CORE_PG_H */
