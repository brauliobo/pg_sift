/*
 * core/part_lock.h - the locks of the partitions of a format 2 index.
 *
 * The fast tier uses shared LWLock stripes for appends, flushes and rewrites.
 * Heavyweight locks preserve database, relation and partition identity when
 * a hold spans buffer I/O or waits that the deadlock detector must see.
 *
 * Canonical F2 lock order: relation, maintenance, split, partition compaction,
 * slab flush, partition change, combiner stripes (ascending), buffer,
 * metapage, FSM, extension. Acquire multiple locks of a partition kind in
 * ascending partition ID order. Column delta append takes ShareLock, then
 * serializes the in-place write on the page's content lock.
 * The key lock of a unique index (never held while waiting for a transaction) precedes the F2 locks.
 */
#ifndef SIFT_PART_LOCK_H
#define SIFT_PART_LOCK_H

#include "postgres.h"

#include "core/shm/combiner.h"
#include "storage/lmgr.h"
#include "storage/lock.h"
#include "storage/lwlock.h"
#include "storage/relfilelocator.h"
#include "utils/rel.h"

#define SIFT_LOCK_REL_BULK_BLKNO	0xFFFFE000U		/* a sift_table row locker's intention or coarse lock of the whole relation (table/f2/lock/esc.h) */
#define SIFT_LOCK_PART_ESC_BASE		0xFFFFE001U		/* the same for one partition, one of SIFT_LOCK_PART_ESC_SLOTS by its number */
#define SIFT_LOCK_PART_ESC_SLOTS	4095U
#define SIFT_LOCK_PART_ESC_BLKNO(part_id) (SIFT_LOCK_PART_ESC_BASE + (BlockNumber) ((part_id) % SIFT_LOCK_PART_ESC_SLOTS))

#define SIFT_UNIQUE_LOCK_BASE		0xFFFF8000U		/* the rows of one key of a unique index, one of SIFT_UNIQUE_LOCK_SLOTS by the hash of the key: held from the lookup of a key to the write of its row (f2_unique.c) */
#define SIFT_UNIQUE_LOCK_SLOTS		16384U

#define SIFT_PART_LOCK_STRIPES		4096U

#define SIFT_F2_MAINT_LOCK_BLKNO	0xFFFFF800U		/* relation-wide maintenance, VACUUM, the orphan sweep, block-ownership check */
#define SIFT_F2_LOAD_LOCK_BLKNO		0xFFFFF801U		/* shared by the loads in progress, exclusive for the orphan sweep */
#define SIFT_F2_SPLIT_LOCK_BLKNO	0xFFFFF803U		/* the splits of partitions and the rewrites of the scope directory */
#define SIFT_F2_VACUUM_READ_LOCK_BLKNO 0xFFFFF804U	/* shared by the VACUUM runs that read the manifest; the reclaim of the allocator only tries it, exclusive, and frees no extent while it is held (core/horizon.h) */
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
#define SIFT_VM_LOCK_SLOTS		32U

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

extern void sift_part_lock(const RelFileLocator *locator, uint32 part_id, LWLockMode mode);
extern bool sift_part_lock_conditional(const RelFileLocator *locator, uint32 part_id, LWLockMode mode);
extern void sift_part_unlock(const RelFileLocator *locator, uint32 part_id);

/* Two partitions exclusive (a split, a merge): the lower stripe first, one lock where both are on the same stripe */
extern void sift_part_lock_pair(const RelFileLocator *locator, uint32 part_a, uint32 part_b);
extern void sift_part_unlock_pair(const RelFileLocator *locator, uint32 part_a, uint32 part_b);

/*
 * The writes in place of the newest page of a chain of column deltas, counted in one of SIFT_PART_APPEND_SLOTS counters by the hash of the partition (one count for the partitions that share it).
 * The writer counts while it still holds the page, so a reader that took the count before it read the page has the page as it is now while the count stays: it need not read the page again. The other changes of a chain move its anchor in the manifest.
 */
#define SIFT_PART_APPEND_SLOTS		4096U

extern pg_atomic_uint64 *sift_part_append_counter(const RelFileLocator *locator, uint32 part_id);
extern uint64 sift_part_appends(const RelFileLocator *locator, uint32 part_id);
extern pg_atomic_uint64 *sift_part_cd_append_counter(const RelFileLocator *locator, uint32 part_id);
extern uint64 sift_part_cd_appends(const RelFileLocator *locator, uint32 part_id);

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

extern bool sift_part_lock_held(void);
extern bool sift_part_lock_acquire(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode, bool nowait);
extern void sift_part_lock_release(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode);
extern bool sift_part_lock_mode_held(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode);

#endif
