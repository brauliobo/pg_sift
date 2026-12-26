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

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftL0Table
{
	SiftL0GroupCommit gc;
	SiftL0HotTable hot;
} SiftL0Table;

#endif
