/*
 * col/f2/l0/hot/int.h - the hot partitions of the micro-slab (col/f2/l0/shard_dir.h), private to col/f2/l0/hot/: the shared table of the directories
 * that writers go to without a lock of the partition (table.c), the group commit of their appends (write.c), the promotion of a partition whose
 * lock the writers contend for (promote.c), the flush of a directory (flush.c) and what a directory holds (read.c).
 */
#ifndef SIFT_COL_F2_L0_HOT_INT_H
#define SIFT_COL_F2_L0_HOT_INT_H

#include "core/errctx.h"
#include "core/shm/budget.h"
#include "core/host.h"

#include "access/transam.h"
#include "storage/ipc.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"

#include "core/shm/dsmreg.h"
#include "col/f2/compact/compact.h"
#include "col/f2/f2.h"
#include "col/f2/key_sig.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/store/store.h"
#include "col/f2/l0/shard_dir.h"
#include "core/derived.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/manifest.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "col/f2/vacuum/run.h"
#include "core/f2/fsm/fsm.h"
#include "core/page_io.h"
#include "core/part_lock.h"

#define TABLE_NAME		"sift_l0_gc"
#define TRANCHE_NAME	"sift_l0_claim"
#define NO_BLOCK		InvalidBlockNumber

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftL0Table
{
	SiftL0GroupCommit gc;
	SiftL0HotTable hot;
} SiftL0Table;

extern void hot_unhold(SiftL0ShardShm *e);
extern SiftL0ShardShm *hot_find_held(SiftL0Table *t, Relation rel, uint64 part_id);
extern SiftL0ShardShm *hot_claim_held(SiftL0Table *t, Relation rel, uint64 part_id);
extern SiftL0Table *hot_table_try(void);
extern bool hot_partition_is_hot(Relation rel, uint64 part_id, bool busy);
extern FullTransactionId hot_xid_floor(void);
extern void hot_commit_anchor(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const uint8 *key_lo, BlockNumber anchor, SiftL0Totals totals, const SiftL0Bounds *bounds, volatile bool *committed);
extern void hot_shm_load_sync(SiftL0Table *t, const SiftL0PageIO *io, SiftL0ShardShm *shm, Relation rel, uint64 part_id, BlockNumber dir_blk);
extern void hot_shm_load_quiet(SiftL0Table *t, const SiftL0PageIO *io, SiftL0ShardShm *shm, Relation rel, uint64 part_id, BlockNumber dir_blk);

#endif
