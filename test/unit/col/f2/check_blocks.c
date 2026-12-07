/*
 * test/unit/col/f2/check_blocks.c - the block ownership pass of sift.check() (col/f2/check_blocks.c) ends a chain of list pages that loops outside the window it names: two part list
 * pages that point at each other, each listing one part of a partition whose entry counts 4 billion, are refused as a loop once the walk passes the blocks of the file, answering a cancel
 * at every page, where the count of the parts listed wrapped and the walk never ended.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "core/f2/block_walk.c"
#include "col/f2/check_blocks.c"

#define NBLOCKS 4

volatile sig_atomic_t InterruptPending = false;
char	   *BufferBlocks;
static int	interrupts;
static FormData_pg_class rel_form = {.relkind = RELKIND_INDEX};
static RelationData fake_rel = {.rd_rel = &rel_form};

void
ProcessInterrupts(void)
{
	interrupts++;
}

Buffer
sift_blk_read(Relation rel, BlockNumber blk, int lockmode)
{
	return (Buffer) blk + 1;
}

void
UnlockReleaseBuffer(Buffer buf)
{
}

bool
sift_page_sum_ok(const Page page)
{
	return true;
}

BlockNumber
RelationGetNumberOfBlocksInFork(Relation rel, ForkNumber fork)
{
	return NBLOCKS;
}

const char *
sift_index_ident(Relation index)
{
	return "facts_idx";
}

/* Block blk: a part list page of partition 1 listing one part, its next page next */
static void
list_page(BlockNumber blk, BlockNumber next)
{
	Page		page = BufferBlocks + (Size) blk * BLCKSZ;
	PageHeader	ph = (PageHeader) page;
	SiftPartListPageData *l = (SiftPartListPageData *) SiftPageGetData(page);

	memset(page, 0, BLCKSZ);
	ph->pd_special = ph->pd_upper = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	SiftPageSetUsed(page, sizeof(*l));
	SiftPageGetOpaque(page)->type = SIFT_PT_PARTLIST;
	*l = (SiftPartListPageData) {.magic = SIFT_PARTLIST_MAGIC,.nparts = 1,.next_blk = next,.part_id = 1};
}

static void
walk_cycle(void *arg)
{
	BlockMap   *m = arg;
	SiftF2BlockWalk w = {.rel = m->rel,.meta = m->meta,.emit = claim,.ctx = m,.strict = true};
	SiftPartitionEntry e = {.part_id = 1,.manifest_blk = 2,.nparts = PG_UINT32_MAX};

	(void) walk_partition(&w, &e);
}

static void
test_list_cycle_outside_window(void)
{
	uint8		owner[1] = {0};
	BlockMap	m = {.rel = &fake_rel,.owner = owner,.from = 0,.span = 1,.complete = true};

	m.meta.high_water = NBLOCKS;
	list_page(2, 3);
	list_page(3, 2);
	InterruptPending = true;
	SIFT_CHECK(!pgshim_try(walk_cycle, &m));
	SIFT_CHECKF(pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED, "the loop is not reported as damage: %s", pgshim_errmsg);
	SIFT_CHECKF(interrupts == NBLOCKS + 1, "the walk answered %d cancels for %d pages", interrupts, NBLOCKS);
	pgshim_reset();
}

typedef struct PackedCount
{
	int			packed;
	BlockNumber blk;
} PackedCount;

static void
count_packed(void *arg, SiftF2BlockKind kind, uint64 gen, BlockNumber start, uint32 nblocks)
{
	PackedCount *pc = arg;

	(void) gen;
	if (kind == SIFT_BLK_PACKED)
	{
		pc->packed++;
		pc->blk = start;
		SIFT_CHECK(nblocks == 1);
	}
}

static void
test_non_strict_list_cycle(void)
{
	uint8		owner[1] = {0};
	BlockMap	m = {.rel = &fake_rel,.owner = owner,.from = 0,.span = 1,.complete = true};
	SiftF2BlockWalk w = {.rel = m.rel,.meta = m.meta,.emit = claim,.ctx = &m,.strict = false};
	SiftPartitionEntry e = {.part_id = 1,.manifest_blk = 2,.nparts = PG_UINT32_MAX};

	m.meta.high_water = NBLOCKS;
	w.meta = m.meta;
	list_page(2, 3);
	list_page(3, 2);
	SIFT_CHECK(!walk_partition(&w, &e));
	SIFT_CHECK(w.why != NULL);
}

static void
test_packed_dedup(void)
{
	PackedCount pc = {0};
	SiftF2BlockWalk w = {.rel = &fake_rel,.emit = count_packed,.ctx = &pc};

	w.cx = CurrentMemoryContext;
	record_packed(&w, 77);
	record_packed(&w, 99);
	record_packed(&w, 77);
	flush_packed(&w);
	SIFT_CHECKF(pc.packed == 2, "deduplicated 3 packed parts into %d blocks", pc.packed);
}

int
main(void)
{
	BufferBlocks = calloc(NBLOCKS, BLCKSZ);
	test_list_cycle_outside_window();
	test_non_strict_list_cycle();
	test_packed_dedup();
	free(BufferBlocks);
	return sift_check_summary();
}
