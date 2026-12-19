/*
 * test/unit/col/f2/check_blocks.c - the format-2 block walker stops a chain of part list pages that loops: two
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
count_list_page(void *arg, SiftF2BlockKind kind, uint64 gen, BlockNumber start, uint32 nblocks)
{
	int		   *pages = arg;

	SIFT_CHECK(kind == SIFT_BLK_LIST);
	SIFT_CHECK(start == 2 || start == 3);
	SIFT_CHECK(nblocks == 1);
	(*pages)++;
}

static void
walk_cycle(void *arg)
{
	SiftF2BlockWalk *w = arg;
	SiftPartitionEntry e = {.part_id = 1,.manifest_blk = 2,.nparts = PG_UINT32_MAX};

	(void) walk_partition(w, &e);
}

static void
test_list_cycle(void)
{
	int			pages = 0;
	SiftF2BlockWalk w = {.rel = &fake_rel,.meta = {.high_water = NBLOCKS},.emit = count_list_page,.ctx = &pages,.strict = true};

	list_page(2, 3);
	list_page(3, 2);
	InterruptPending = true;
	SIFT_CHECK(!pgshim_try(walk_cycle, &w));
	SIFT_CHECKF(pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED, "the loop is not reported as damage: %s", pgshim_errmsg);
	SIFT_CHECKF(interrupts == NBLOCKS + 1, "the walk answered %d cancels for %d pages", interrupts, NBLOCKS);
	SIFT_CHECK(pages == NBLOCKS);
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
	int			pages = 0;
	SiftF2BlockWalk w = {.rel = &fake_rel,.meta = {.high_water = NBLOCKS},.emit = count_list_page,.ctx = &pages};
	SiftPartitionEntry e = {.part_id = 1,.manifest_blk = 2,.nparts = PG_UINT32_MAX};

	list_page(2, 3);
	list_page(3, 2);
	SIFT_CHECK(!walk_partition(&w, &e));
	SIFT_CHECK(w.why != NULL);
	SIFT_CHECK(pages == NBLOCKS);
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
	test_list_cycle();
	test_non_strict_list_cycle();
	test_packed_dedup();
	free(BufferBlocks);
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
SiftExtent * sift_col_delta_chain_extents(const SiftColDeltaChain *c, int *n) { pgshim_unreached("sift_col_delta_chain_extents"); }
void sift_col_delta_chain_free(SiftColDeltaChain *c) { pgshim_unreached("sift_col_delta_chain_free"); }
const char * sift_col_delta_chain_read(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, SiftColDeltaChain *out) { pgshim_unreached("sift_col_delta_chain_read"); }
SiftColDeltaPageReader sift_col_delta_disk_reader(SiftColDeltaDiskReader *d) { pgshim_unreached("sift_col_delta_disk_reader"); }
int sift_dv_extents(Relation rel, const SiftPartDesc *d, SiftExtent **out) { pgshim_unreached("sift_dv_extents"); }
SiftF2PartPin * sift_f2_pin_hold(SiftF2PartPin *pin) { pgshim_unreached("sift_f2_pin_hold"); }
SiftF2PartPin * sift_f2_pin_open(Relation rel, SiftF2Store *store, const SiftPartDesc *d, uint32 part_id) { pgshim_unreached("sift_f2_pin_open"); }
void sift_f2_pin_unhold(SiftF2PartPin *pin) { pgshim_unreached("sift_f2_pin_unhold"); }
SiftF2Store * sift_f2_store_open(Relation rel) { pgshim_unreached("sift_f2_store_open"); }
void sift_l0_dir_pages(Relation rel, uint64 part_id, BlockNumber anchor, void (*visit) (void *ctx, BlockNumber blk, const char *pg), void *ctx) { pgshim_unreached("sift_l0_dir_pages"); }
bool sift_l0_page_is_dir(const char *pg) { pgshim_unreached("sift_l0_page_is_dir"); }
bool sift_l0_slab_read(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, BlockNumber **pages, int *npages) { pgshim_unreached("sift_l0_slab_read"); }
SiftPartDesc * sift_manifest_read_parts(Relation rel, const SiftPartitionEntry *entry, int *nparts) { pgshim_unreached("sift_manifest_read_parts"); }
void sift_mem_release_os(Size freed_bytes) { pgshim_unreached("sift_mem_release_os"); }
SiftExtent * sift_part_blocks(const SiftPart *part, int *n) { pgshim_unreached("sift_part_blocks"); }
SiftPart * sift_part_open(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id) { pgshim_unreached("sift_part_open"); }
SiftPart * sift_part_open_desc(Relation rel, const SiftPartDesc *d, uint32 part_id) { pgshim_unreached("sift_part_open_desc"); }
void sift_part_tail_decode_page(const char *page, BlockNumber blk, SiftPartTailView *out) { pgshim_unreached("sift_part_tail_decode_page"); }
const char * sift_part_tail_page_check(Relation rel, const char *page, BlockNumber blk, uint32 part_id, uint64 snap_manifest_ver) { pgshim_unreached("sift_part_tail_page_check"); }
void sift_part_tail_read(Relation rel, const struct SiftPartitionEntry *entry, SiftPartTailView *out) { pgshim_unreached("sift_part_tail_read"); }
void sift_part_wide_extents(Relation rel, struct SiftF2Store *store, struct SiftF2PartPin *pin, struct SiftExtVec *v) { pgshim_unreached("sift_part_wide_extents"); }
void sift_rowbuf_free(SiftRowBuf *rb) { pgshim_unreached("sift_rowbuf_free"); }
SiftRowBuf * sift_rowbuf_new(const SiftPartSpec *spec) { pgshim_unreached("sift_rowbuf_new"); }
SiftExtent * sift_scope_part_blocks(Relation rel, const SiftPart *part, const SiftPart *keep, bool owned_only, int *n) { pgshim_unreached("sift_scope_part_blocks"); }
