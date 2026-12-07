/*
 * test/unit/core/f2/fsm_corrupt_pages.c - the allocator refuses pages that would make it index past what it holds: a linked page of free extents with no entry (P0-8), a slab
 * of no block, of more than SIFT_FSM_META_SLAB blocks or past the last block number (P0-9), a directory page that names more entries than it holds (P0-10), and it sorts
 * an empty vector without handing qsort a NULL array (P2-2).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "core/f2/fsm/fsm.c"
#include "core/f2/fsm/lists.c"
#include "core/f2/fsm/slab.c"

static void
mock_fsm_release(Relation rel, const SiftExtent *ext, int n, FullTransactionId safexid)
{
}

static uint64
mock_fsm_reclaim(Relation rel)
{
	return 0;
}

#define sift_fsm_release mock_fsm_release
#define sift_fsm_reclaim mock_fsm_reclaim
#include "core/f2/block_walk.c"
#include "core/f2/fsm/sweep.c"
#undef sift_fsm_release
#undef sift_fsm_reclaim

static PGAlignedBlock disk;
char	   *BufferBlocks = disk.data;
int			NBuffers = 1;

void
PageInit(Page page, Size pageSize, Size specialSize)
{
	PageHeader	p = (PageHeader) page;

	memset(p, 0, pageSize);
	p->pd_lower = SizeOfPageHeaderData;
	p->pd_upper = p->pd_special = (uint16) (pageSize - specialSize);
	PageSetPageSizeAndVersion(page, pageSize, PG_PAGE_LAYOUT_VERSION);
}

bool
sift_maint_standby_streams(void)
{
	return false;
}

BlockNumber
RelationGetNumberOfBlocksInFork(Relation relation, ForkNumber forkNum)
{
	return 1000;
}

Buffer
ReadBufferExtended(Relation reln, ForkNumber forkNum, BlockNumber blockNum, ReadBufferMode mode, BufferAccessStrategy strategy)
{
	return 1;
}

void
LockBuffer(Buffer buffer, int mode)
{
}

void
UnlockReleaseBuffer(Buffer buffer)
{
}

/* A list page of class cls holding n extents, sealed */
static void
list_page(char *page, uint16 cls, uint32 n)
{
	sift_fsm_init_list_page(page, cls, 0, InvalidBlockNumber);
	for (uint32 i = 0; i < n; i++)
		FSMP(page)->ext[i] = (SiftFsmExtent) {.start = 100 + i * 8,.nblocks = 1};
	FSMP(page)->nentries = n;
	sift_fsm_list_seal(page);
}

static void
test_empty_class_page(void)
{
	PGAlignedBlock p;

	list_page(p.data, 0, 0);
	SIFT_CHECKF(!sift_fsm_list_page_ok(p.data, 0), "a linked free-class page with no extent is refused");
	list_page(p.data, 0, 1);
	SIFT_CHECK(sift_fsm_list_page_ok(p.data, 0));
	list_page(p.data, SIFT_FSM_CLASS_QUEUE, 0);
	SIFT_CHECKF(sift_fsm_list_page_ok(p.data, SIFT_FSM_CLASS_QUEUE), "an empty page of the release queue is allowed");
	list_page(p.data, 0, 1);
	FSMP(p.data)->nentries = SIFT_FSM_PAGE_CAP + 1;
	sift_fsm_list_seal(p.data);
	SIFT_CHECK(!sift_fsm_list_page_ok(p.data, 0));
}

typedef struct SlabCase
{
	BlockNumber start;
	uint32		nblocks;
	bool		ok;
} SlabCase;

static void
test_slab_bounds(void)
{
	static const SlabCase cases[] = {
		{1, SIFT_FSM_META_SLAB, true},
		{1, 1, true},
		{1, 0, false},
		{1, SIFT_FSM_META_SLAB + 1, false},
		{UINT32_MAX - 3, 1000, false},
		{MaxBlockNumber - 4, 4, true},
		{MaxBlockNumber - 4, 5, false},
	};
	union
	{
		SiftFsmSlabTable t;
		char		room[offsetof(SiftFsmSlabTable, slab) + 4 * sizeof(SiftFsmSlab)];
	}			u = {0};

	for (int i = 0; i < lengthof(cases); i++)
	{
		u.t.nslabs = 1;
		u.t.slab[0] = (SiftFsmSlab) {.start = cases[i].start,.nblocks = cases[i].nblocks};
		SIFT_CHECKF(sift_fsm_slabs_ok(&u.t, 4) == cases[i].ok, "slab case %d (start %u, %u blocks)", i, cases[i].start, cases[i].nblocks);
	}
	u.t.slab[0] = (SiftFsmSlab) {.start = 1,.nblocks = 1};
	u.t.nslabs = 5;
	SIFT_CHECKF(!sift_fsm_slabs_ok(&u.t, 4), "a table of more slabs than its page holds is refused");
}

/* A directory page of the level, its entry count n, the bytes it says it uses used */
static void
dir_page(uint32 level, uint32 n, uint32 used)
{
	SiftPartDirPageData *d;

	sift_page_init_part(disk.data, SIFT_PT_PARTDIR, 0, 0);
	d = (SiftPartDirPageData *) SiftPageGetData(disk.data);
	d->magic = SIFT_PARTDIR_MAGIC;
	d->level = level;
	d->nentries = n;
	SiftPageSetUsed(disk.data, used);
	sift_page_seal(disk.data);
}

static void
noop_emit(void *ctx pg_attribute_unused(), SiftF2BlockKind kind pg_attribute_unused(), uint64 gen pg_attribute_unused(),
		  BlockNumber start pg_attribute_unused(), uint32 nblocks pg_attribute_unused())
{
}

static void
test_dir_page_bounds(void)
{
	RelationData rel = {0};
	SiftF2BlockWalk w = {.rel = &rel,.emit = noop_emit};
	Page		p = NULL;

	dir_page(0, 2, sizeof(SiftPartDirPageData) + 2 * sizeof(SiftPartitionEntry));
	SIFT_CHECK(walk_dir_page(&w, 7, 0, &p) && p != NULL);
	pfree(p);
	dir_page(0, 2, sizeof(SiftPartDirPageData) + sizeof(SiftPartitionEntry));
	SIFT_CHECKF(!walk_dir_page(&w, 7, 0, &p), "a leaf naming more entries than its bytes hold gives the sweep up");
	dir_page(0, SIFT_PARTDIR_LEAF_CAP + 1, SIFT_PAGE_PAYLOAD);
	SIFT_CHECKF(!walk_dir_page(&w, 7, 0, &p), "a leaf naming more entries than a leaf holds gives the sweep up");
	dir_page(1, SIFT_PARTDIR_INT_CAP + 1, SIFT_PAGE_PAYLOAD);
	SIFT_CHECKF(!walk_dir_page(&w, 7, 1, &p), "an interior page naming more keys than it holds gives the sweep up");
}

static void
test_sort_empty(void)
{
	ExtVec		v = {0};

	sift_fsm_ext_sort(&v);
	SIFT_CHECK(v.n == 0 && v.v == NULL);
	sift_fsm_extvec_add(&v, 9, 1, InvalidFullTransactionId);
	sift_fsm_extvec_add(&v, 3, 1, InvalidFullTransactionId);
	sift_fsm_ext_sort(&v);
	SIFT_CHECK(v.v[0].start == 3 && v.v[1].start == 9);
	pfree(v.v);
}

int
main(void)
{
	test_empty_class_page();
	test_slab_bounds();
	test_dir_page_bounds();
	test_sort_empty();
	return sift_check_summary();
}
