/*
 * col/f2/check_blocks.c - the block ownership pass of sift.check() for an index or a sift_table of format major 2: every block below the high-water mark has one owner, named by the
 * unified F2 reachable-block walker (core/f2/block_walk.c). A block with two owners (a live part whose extent is also free) is damage that the next allocation turns into two writers of one
 * page; a block with none is a leak, what a failed write left allocated.
 *
 * The owners are one byte for each block of a window that the maintenance budget bounds, and the pass walks the relation once for each window. It needs the relation to itself against writers
 * (ShareLock, taken without waiting: a writer between the allocation of an extent and the commit that names it would be an orphan): busy, or on a standby, it is left out with a NOTICE that says
 * so; a read-only transaction checks the owners and counts no leak (the pool of metadata pages is not given back), and says so too.
 */
#include "core/host.h"

#include "access/xact.h"
#include "access/xlog.h"
#include "storage/lmgr.h"

#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "core/f2/block_walk.h"
#include "core/f2/fsm/fsm.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/restrict.h"

typedef struct BlockMap
{
	Relation	rel;
	SiftColMetaPageData meta;
	uint8	   *owner;			/* 0: unowned; else (uint8)(SiftF2BlockKind + 1) */
	uint64		from;
	uint64		span;
	bool		complete;
} BlockMap;

static void
claim(void *ctx, SiftF2BlockKind kind, uint64 gen pg_attribute_unused(), BlockNumber start, uint32 nblocks)
{
	BlockMap   *m = ctx;
	uint64		lo = Max((uint64) start, m->from),
				hi = Min((uint64) start + nblocks, m->from + m->span);

	if ((uint64) start + nblocks > m->meta.high_water)
		SIFT_CORRUPT(m->rel, "A %s at block %u holds %u blocks and the index was allocated only up to block %u.",
					 sift_f2_block_label(kind), start, nblocks, m->meta.high_water);
	for (uint64 b = lo; b < hi; b++)
	{
		uint8	   *o = &m->owner[b - m->from];

		if (*o != 0)
			SIFT_CORRUPT(m->rel, "Block %llu is named twice: as a %s and as a %s.",
						 (unsigned long long) b, sift_f2_block_label((SiftF2BlockKind) (*o - 1)), sift_f2_block_label(kind));
		*o = (uint8) (kind + 1);
	}
}

static void
report_leaks(const BlockMap *m)
{
	uint64		end = Min(m->from + m->span, m->meta.high_water),
				first = 0,
				n = 0;

	for (uint64 b = m->from; b < end; b++)
		if (m->owner[b - m->from] == 0)
		{
			first = n == 0 ? b : first;
			n++;
		}
	if (n > 0)
		SIFT_CORRUPT(m->rel, "%llu blocks below the high-water mark are named by no part, list, chain or free list, the first is block %llu.",
					 (unsigned long long) n, (unsigned long long) first);
}

static void
walk(BlockMap *m)
{
	SiftF2BlockWalk w = {
		.rel = m->rel,
		.meta = m->meta,
		.emit = claim,
		.ctx = m,
		.strict = true,
		.walk_free = true,
		.emit_pool = true,
	};

	memset(m->owner, 0, m->span);
	(void) sift_f2_walk_blocks(&w);
}

static void
check_windows(Relation rel, bool leaks)
{
	BlockMap	m = {.rel = rel,.meta = sift_col_meta_read(rel),.complete = leaks && sift_fsm_names_all_extents(rel)};
	Size		budget = Min(Max(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2), (Size) (1024 * 1024)), (Size) 256 << 20);
	MemoryContext walk_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 check blocks window");
	MemoryContext old;

	m.span = Min((uint64) m.meta.high_water, budget);
	/* check-memory: allow one window of the maintenance budget */
	m.owner = palloc(Max(m.span, 1));
	old = MemoryContextSwitchTo(walk_cx);
	for (m.from = 0; m.from < m.meta.high_water; m.from += m.span)
	{
		CHECK_FOR_INTERRUPTS();
		walk(&m);
		if (m.complete)
			report_leaks(&m);
		MemoryContextReset(walk_cx);
	}
	MemoryContextSwitchTo(old);
	pfree(m.owner);
	MemoryContextDelete(walk_cx);
}

/* The pass, or the part of it, left out: said, so that a check that found nothing is not taken for one that looked everywhere */
static void
left_out(Relation rel, const char *what, const char *why)
{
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
	check_windows(rel, leaks);
	if (!held)
		UnlockRelation(rel, ShareLock);
}
