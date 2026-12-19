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

#include "fsm_sort.h"
#include "core/f2/fsm/fsm.c"
#include "core/f2/fsm/quarantine.c"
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

static PGAlignedBlock disk_pages[3];
#define disk (disk_pages[0])
char	   *BufferBlocks = disk_pages[0].data;
int			NBuffers = 3;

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
RecoveryInProgress(void)
{
	return false;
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
	return blockNum == 2 ? 2 : 1;
}

void
LockBuffer(Buffer buffer, int mode)
{
}

Buffer
sift_col_meta_lock(Relation rel, int mode)
{
	(void) rel;
	(void) mode;
	return 3;
}

const char *
sift_index_ident(Relation rel)
{
	(void) rel;
	return "mock_idx";
}

void
sift_fsm_root_struct_init(Page root)
{
	*FSMSTRUCT(root) = (SiftFsmStructQueue) {.head = InvalidBlockNumber,.tail = InvalidBlockNumber};
	FSMM(root)->version = SIFT_FSM_VERSION;
}

void
sift_fsm_walk_struct_queue(Relation rel, Page root, ExtVec *out, ExtVec *pages)
{
	(void) rel;
	(void) root;
	(void) out;
	(void) pages;
}

void
UnlockReleaseBuffer(Buffer buffer)
{
}

BlockNumber
BufferGetBlockNumber(Buffer buffer)
{
	return buffer == 2 ? 2 : SIFT_FSM_BLKNO;
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name pg_attribute_unused())
{
	return AllocSetContextCreate(parent, "fsm_corrupt_pages", ALLOCSET_DEFAULT_SIZES);
}

SiftFsmSlabDir
sift_fsm_dir_read(Relation rel, Page root, SiftXlog *x)
{
	SiftFsmSlabDir d = {.rel = rel,.x = x,.npages = 1,.maxpages = 1,.lowest_free = -1};
	SiftFsmSlabTable *t = SLABS(root);

	d.blk = palloc(sizeof(BlockNumber));
	d.page = palloc(sizeof(Page));
	d.own = palloc(sizeof(bool));
	d.blk[0] = SIFT_FSM_BLKNO;
	d.page[0] = root;
	d.own[0] = false;
	d.n = t->nslabs;
	d.slab = palloc(Max(d.n, 1) * sizeof(SiftFsmSlab *));
	d.on = palloc0(Max(d.n, 1) * sizeof(int));
	d.has_free_bits = palloc0(sizeof(uint64));
	for (uint32 i = 0; i < d.n; i++)
		d.slab[i] = &t->slab[i];
	return d;
}

void
sift_fsm_dir_free(SiftFsmSlabDir *d)
{
	if (d->own != NULL && d->page != NULL && d->npages > 0 && d->own[0])
		pfree(d->page[0]);
	pfree(d->blk);
	pfree(d->page);
	pfree(d->own);
	pfree(d->slab);
	pfree(d->on);
	pfree(d->has_free_bits);
}

BlockNumber *
sift_manifest_tier_blocks(Relation rel, const SiftColMetaPageData *meta, int *n)
{
	(void) rel;
	(void) meta;
	*n = 0;
	return NULL;
}

SiftManifestRead
sift_manifest_read_range(Relation rel, const uint8 *lo, const uint8 *hi)
{
	(void) rel;
	(void) lo;
	(void) hi;
	return (SiftManifestRead) {0};
}

SiftManifestScopeRef *
sift_manifest_read_scopes(Relation rel, const SiftColMetaPageData *meta, int *n)
{
	(void) rel;
	(void) meta;
	*n = 0;
	return NULL;
}

SiftPartDesc *
sift_manifest_read_parts(Relation rel pg_attribute_unused(), const SiftPartitionEntry *entry pg_attribute_unused(), int *nparts)
{
	*nparts = 0;
	return palloc(sizeof(SiftPartDesc));
}

void
sift_part_tail_read(Relation rel pg_attribute_unused(), const struct SiftPartitionEntry *entry pg_attribute_unused(), SiftPartTailView *out)
{
	*out = (SiftPartTailView) {.l0_head = InvalidBlockNumber,.pd_head = InvalidBlockNumber,.col_delta = {.delta_head_blkno = InvalidBlockNumber}};
}

SiftColDeltaPageReader
sift_col_delta_disk_reader(SiftColDeltaDiskReader *d pg_attribute_unused())
{
	return (SiftColDeltaPageReader) {0};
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
test_queue_trailer(void)
{
	PGAlignedBlock page;
	SiftFsmPageData *p = FSMP(page.data);
	FsmQueueForest forest = {0};

	list_page(page.data, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_CAP);
	SIFT_CHECK(sift_fsm_list_page_ok(page.data, SIFT_FSM_CLASS_QUEUE));
	list_page(page.data, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_QUEUE_CAP);
	sift_fsm_queue_push(&forest, 3, p);
	sift_fsm_list_seal(page.data);
	SIFT_CHECK(sift_fsm_list_page_ok(page.data, SIFT_FSM_CLASS_QUEUE));
	FSMQ(p)->min_safexid = FullTransactionIdFromU64(100);
	sift_page_seal(page.data);
	SIFT_CHECK(!sift_fsm_list_page_ok(page.data, SIFT_FSM_CLASS_QUEUE));
	FSMQ(p)->rank = 32;
	sift_fsm_list_seal(page.data);
	SIFT_CHECK(!sift_fsm_list_page_ok(page.data, SIFT_FSM_CLASS_QUEUE));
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

static void
test_sweep_collect_slabs_lifetime(void)
{
	FormData_pg_class rd_rel = {.relname = {.data = "t"}};
	RelationData rel = {.rd_id = 42,.rd_rel = &rd_rel,.rd_locator = {.spcOid = 1663,.dbOid = 5,.relNumber = 42000}};
	Sweep		s = {
		.rel = &rel,
		.meta = {.common = {.compat_flags = SIFT_COMPAT_FSM_STRUCT_Q,.ro_compat_flags = SIFT_ROCOMPAT_FSM_ROOT_V2},
				 .high_water = 50,.partdir_root_blk = 2,.scope_dir_blk = InvalidBlockNumber,.jrnl_blk = InvalidBlockNumber},
		.held = fsm_sort_begin(false), .gaps = sift_spool_budget(4096)
	};
	SiftExtent	orphans[2];
	SiftPartDirPageData *pd;

	sift_page_init_part(disk_pages[2].data, SIFT_PT_META, 0, 0);
	*SIFT_COL_META(disk_pages[2].data) = s.meta;
	sift_page_init_part(disk_pages[0].data, SIFT_PT_FSM_META, 0, 0);
	memset(FSMM(disk_pages[0].data), 0, sizeof(*FSMM(disk_pages[0].data)));
	FSMM(disk_pages[0].data)->magic = SIFT_FSM_MAGIC;
	sift_fsm_root_v2_init(disk_pages[0].data, (SiftFsmRootV2) {0});
	sift_fsm_root_struct_init(disk_pages[0].data);
	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
		FSMM(disk_pages[0].data)->class_head[k] = InvalidBlockNumber;
	FSMM(disk_pages[0].data)->quarantine_head = InvalidBlockNumber;
	SLABS(disk_pages[0].data)->nslabs = 0;
	sift_fsm_slab_add(disk_pages[0].data, 10, 16);
	sift_fsm_root_seal(disk_pages[0].data);

	sift_page_init_part(disk_pages[1].data, SIFT_PT_PARTDIR, 0, 0);
	pd = (SiftPartDirPageData *) SiftPageGetData(disk_pages[1].data);
	pd->magic = SIFT_PARTDIR_MAGIC;
	pd->level = 0;
	pd->nentries = 1;
	((SiftPartitionEntry *) ((char *) pd + sizeof(SiftPartDirPageData)))[0] = (SiftPartitionEntry) {
		.manifest_blk = InvalidBlockNumber,
		.l0_slab_blk = InvalidBlockNumber,
		.pend_del_blk = InvalidBlockNumber,
	};
	SiftPageSetUsed(disk_pages[1].data, sizeof(SiftPartDirPageData) + sizeof(SiftPartitionEntry));
	sift_page_seal(disk_pages[1].data);

	SIFT_CHECKF(collect(&s), "collect failed: %s", s.why ? s.why : "unknown");
	SIFT_CHECK(orphan_runs(&s));
	SIFT_CHECK(sift_spool_len(s.gaps) == sizeof(orphans) && s.blocks == 31);
	sift_spool_rewind(s.gaps);
	sift_spool_read(s.gaps, orphans, sizeof(orphans));
	SIFT_CHECK(orphans[0].start == 3 && orphans[0].nblocks == 7 && orphans[1].start == 26 && orphans[1].nblocks == 24);
	sift_spool_close(s.gaps);
	tuplesort_end(s.held);
	sift_fsm_dir_free(&s.walk.slabs);
}

int
main(void)
{
	test_empty_class_page();
	test_queue_trailer();
	test_slab_bounds();
	test_dir_page_bounds();
	test_sort_empty();
	test_sweep_collect_slabs_lifetime();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
SiftExtent * sift_col_delta_chain_extents(const SiftColDeltaChain *c, int *n) { pgshim_unreached("sift_col_delta_chain_extents"); }
void sift_col_delta_chain_free(SiftColDeltaChain *c) { pgshim_unreached("sift_col_delta_chain_free"); }
const char * sift_col_delta_chain_read(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, SiftColDeltaChain *out) { pgshim_unreached("sift_col_delta_chain_read"); }
void sift_derived_ledger_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only) { pgshim_unreached("sift_derived_ledger_read"); }
uint32 sift_derived_part_id(Relation index) { pgshim_unreached("sift_derived_part_id"); }
SiftF2Store * sift_f2_store_open(Relation rel) { pgshim_unreached("sift_f2_store_open"); }
void sift_l0_dir_pages(Relation rel, uint64 part_id, BlockNumber anchor, void (*visit) (void *ctx, BlockNumber blk, const char *pg), void *ctx) { pgshim_unreached("sift_l0_dir_pages"); }
bool sift_l0_page_is_dir(const char *pg) { pgshim_unreached("sift_l0_page_is_dir"); }
bool sift_l0_slab_read(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, BlockNumber **pages, int *npages) { pgshim_unreached("sift_l0_slab_read"); }
void sift_mem_release_os(Size freed_bytes) { pgshim_unreached("sift_mem_release_os"); }
void sift_mf_walk_owners(Relation rel, void (*visit) (void *, BlockNumber), void *arg) { pgshim_unreached("sift_mf_walk_owners"); }
SiftExtent * sift_part_blocks(const SiftPart *part, int *n) { pgshim_unreached("sift_part_blocks"); }
SiftPart * sift_part_open(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id) { pgshim_unreached("sift_part_open"); }
void sift_part_tail_decode_page(const char *page, BlockNumber blk, SiftPartTailView *out) { pgshim_unreached("sift_part_tail_decode_page"); }
const char * sift_part_tail_page_check(Relation rel, const char *page, BlockNumber blk, uint32 part_id, uint64 snap_manifest_ver) { pgshim_unreached("sift_part_tail_page_check"); }
void sift_rowbuf_free(SiftRowBuf *rb) { pgshim_unreached("sift_rowbuf_free"); }
SiftRowBuf * sift_rowbuf_new(const SiftPartSpec *spec) { pgshim_unreached("sift_rowbuf_new"); }
SiftExtent * sift_scope_part_blocks(Relation rel, const SiftPart *part, const SiftPart *keep, bool owned_only, int *n) { pgshim_unreached("sift_scope_part_blocks"); }
bool sift_struct_epoch_enter(Relation rel) { pgshim_unreached("sift_struct_epoch_enter"); }
void sift_struct_epoch_leave(Relation rel) { pgshim_unreached("sift_struct_epoch_leave"); }
int sift_dv_extents(Relation rel, const SiftPartDesc *d, SiftExtent **out) { pgshim_unreached("sift_dv_extents"); }

void sift_cache_delete_context(MemoryContext cx) { MemoryContextDelete(cx); }
