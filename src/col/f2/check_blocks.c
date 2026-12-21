/*
 * col/f2/check_blocks.c - the block ownership pass of sift.check() for an index or a sift_table of format major 2: every block below the high-water mark has one owner, named by the
 * unified F2 reachable-block walker (core/f2/block_walk.c). A block with two owners (a live part whose extent is also free) is damage that the next allocation turns into two writers of one
 * page; a block with none is a leak, what a failed write left allocated.
 *
 * One walk of the relation puts every extent it names into a sort that spills past maintenance_work_mem: in the order of their first blocks, an extent that starts before the one before
 * it ends has two owners, and a gap between two is a leak. The pass needs the relation to itself against writers
 * (ShareLock, taken without waiting: a writer between the allocation of an extent and the commit that names it would be an orphan): busy, or on a standby, it is left out with a NOTICE that says
 * so; a read-only transaction checks the owners and counts no leak (the pool of metadata pages is not given back), and says so too.
 */
#include "core/host.h"

#include "access/xact.h"
#include "access/xlog.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "executor/tuptable.h"
#include "storage/lmgr.h"
#include "utils/tuplesort.h"

#include "agg/stats.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "core/compat.h"
#include "core/f2/block_walk.h"
#include "core/f2/fsm/fsm.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/restrict.h"

#ifdef SIFT_TESTING
int			sift_test_check_owner_walks = 0;
#endif

/* An extent as the walk named it: sorted by its first block, ties in the order of the walk, so that the second of two owners is the one reported */
enum
{
	OWN_START = 1,
	OWN_SEQ,
	OWN_END,
	OWN_KIND,
	OWN_NATTS = OWN_KIND
};

typedef struct BlockOwners
{
	Relation	rel;
	BlockNumber high_water;
	int64		seq;
	Tuplesortstate *sort;
	TupleTableSlot *put;		/* virtual, to the sort */
	TupleTableSlot *get;		/* minimal, from the sort */
} BlockOwners;

static void
claim(void *ctx, SiftF2BlockKind kind, uint64 gen pg_attribute_unused(), BlockNumber start, uint32 nblocks)
{
	BlockOwners *owners = ctx;
	TupleTableSlot *slot = owners->put;

	if ((uint64) start + nblocks > owners->high_water)
		SIFT_CORRUPT(owners->rel, "A %s at block %u holds %u blocks and the index was allocated only up to block %u.",
					 sift_f2_block_label(kind), start, nblocks, owners->high_water);
	ExecClearTuple(slot);
	slot->tts_values[OWN_START - 1] = Int64GetDatum(start);
	slot->tts_values[OWN_SEQ - 1] = Int64GetDatum(owners->seq++);
	slot->tts_values[OWN_END - 1] = Int64GetDatum((int64) start + nblocks);
	slot->tts_values[OWN_KIND - 1] = Int32GetDatum(kind);
	memset(slot->tts_isnull, false, OWN_NATTS * sizeof(bool));
	ExecStoreVirtualTuple(slot);
	tuplesort_puttupleslot(owners->sort, slot);
}

/* The extents by first block: one that starts before the end of the one before has two owners, a gap between them is a leak */
static void
check_sorted(BlockOwners *owners, bool leaks)
{
	TupleTableSlot *slot = owners->get;
	int64		end = 0,
				first = -1,
				missing = 0;
	SiftF2BlockKind prev = SIFT_BLK_META;

	tuplesort_performsort(owners->sort);
	while (tuplesort_gettupleslot(owners->sort, true, false, slot, NULL))
	{
		int64		start;
		SiftF2BlockKind kind;

		CHECK_FOR_INTERRUPTS();
		slot_getallattrs(slot);
		start = DatumGetInt64(slot->tts_values[OWN_START - 1]);
		kind = (SiftF2BlockKind) DatumGetInt32(slot->tts_values[OWN_KIND - 1]);
		if (start < end)
			SIFT_CORRUPT(owners->rel, "Block %lld is named twice: as a %s and as a %s.",
						 (long long) start, sift_f2_block_label(prev), sift_f2_block_label(kind));
		if (start > end && first < 0)
			first = end;
		missing += start - end;
		end = DatumGetInt64(slot->tts_values[OWN_END - 1]);
		prev = kind;
	}
	if (end < owners->high_water && first < 0)
		first = end;
	missing += owners->high_water - end;
	if (leaks && missing > 0)
		SIFT_CORRUPT(owners->rel, "%lld blocks below the high-water mark are named by no part, list, chain or free list, the first is block %lld.",
					 (long long) missing, (long long) first);
}

static void
check_owners(Relation rel, bool leaks)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	TupleDesc	desc = CreateTemplateTupleDesc(OWN_NATTS);
	AttrNumber	keys[2] = {OWN_START, OWN_SEQ};
	Oid			ops[2] = {Int8LessOperator, Int8LessOperator},
				colls[2] = {InvalidOid, InvalidOid};
	bool		nulls_first[2] = {false, false};
	int			sort_kb = (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2) / 1024);
	BlockOwners owners = {.rel = rel,.high_water = meta.high_water};
	SiftF2BlockWalk walk = {.rel = rel,.meta = meta,.emit = claim,.ctx = &owners,.strict = true,.walk_free = true,.emit_pool = true};
	bool		complete = leaks && sift_fsm_names_all_extents(rel);

	TupleDescInitEntry(desc, OWN_START, NULL, INT8OID, -1, 0);
	TupleDescInitEntry(desc, OWN_SEQ, NULL, INT8OID, -1, 0);
	TupleDescInitEntry(desc, OWN_END, NULL, INT8OID, -1, 0);
	TupleDescInitEntry(desc, OWN_KIND, NULL, INT4OID, -1, 0);
	sift_tupdesc_finalize(desc);
	owners.sort = tuplesort_begin_heap(desc, 2, keys, ops, colls, nulls_first, sort_kb, NULL, TUPLESORT_NONE);
	owners.put = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	owners.get = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	(void) sift_f2_walk_blocks(&walk);
#ifdef SIFT_TESTING
	sift_test_check_owner_walks++;
#endif
	check_sorted(&owners, complete);
	ExecDropSingleTupleTableSlot(owners.put);
	ExecDropSingleTupleTableSlot(owners.get);
	tuplesort_end(owners.sort);
	FreeTupleDesc(desc);
}

/* The pass, or the part of it, left out: said and counted, so that a check that found nothing is not taken for one that looked everywhere */
static void
left_out(Relation rel, const char *what, const char *why)
{
	sift_stat_add(SIFT_STAT_CHECKS_INCOMPLETE, 1);
	ereport(NOTICE, (errmsg("sift relation \"%s\": %s were not checked, as %s", RelationGetRelationName(rel), what, why),
					 errhint("Run sift.check on the primary in a read-write transaction to check them.")));
}

void
sift_f2_check_blocks(Relation rel)
{
	bool		held = CheckRelationLockedByMe(rel, ShareLock, true);
	bool		leaks = false;

	if (RecoveryInProgress() || (!held && !ConditionalLockRelation(rel, ShareLock)))
	{
		left_out(rel, "the owners of its blocks", RecoveryInProgress() ? "the server is a standby, whose replay writes the relation" : "another session is writing the relation");
		return;
	}
	if (!sift_f2_maint_lock_try(rel))
	{
		if (!held)
			UnlockRelation(rel, ShareLock);
		left_out(rel, "the owners of its blocks", "maintenance is running on the relation");
		return;
	}
	/* the pages of the metadata pool are named by no page until the pool gives them back to the free list, which writes: a read-only transaction counts no block as a leak */
	if (XactReadOnly)
		left_out(rel, "the blocks that nothing names", "the transaction is read-only");
	else
	{
		sift_fsm_meta_pool_drain(rel);
		if (!sift_xid_unassignable() && sift_fsm_sweep_due(rel))
			(void) sift_fsm_sweep_orphans(rel);
		leaks = !sift_fsm_sweep_due(rel);
		if (!leaks)
			left_out(rel, "the blocks that nothing names", "the orphan sweep is still pending");
	}
	check_owners(rel, leaks);
	sift_f2_maint_lock_release(rel);
	if (!held)
		UnlockRelation(rel, ShareLock);
}
