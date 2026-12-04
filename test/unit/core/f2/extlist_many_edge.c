/*
 * test/unit/core/f2/extlist_many_edge.c - the chains of new pages (core/f2/chain_io.c) and the lists that use them: a list of no extent writes no page and names no block
 * (P2-3), a chain links each page to the next one, every block is taken before a page is locked, and an error while the pages are built drops the open record and gives
 * back the buffers it holds before it goes on (P0-4); a commit of no edit runs no change.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/pgtry.h"

#include "core/f2/chain_io.c"
#include "core/f2/extent.c"
#include "core/f2/manifest/many.c"

#define NPAGES	8

static PGAlignedBlock pages[NPAGES];
static BlockNumber logged[NPAGES];
static int	nlogged;
static int	allocs;
static int	alloc_at_lock;
static int	released;
static int	fail_at = -1;
static int	changes;

BlockNumber
sift_fsm_alloc_meta_page(Relation rel)
{
	return 100 + allocs++;
}

Page
sift_newlog_page(SiftNewPageLog *l, BlockNumber blk)
{
	if (nlogged == fail_at)
		ereport(ERROR, (errmsg("the page cannot be built")));
	if (l->x.n == MAX_GENERIC_XLOG_PAGES)
		sift_newlog_end(l);
	if (nlogged == 0)
		alloc_at_lock = allocs;
	l->x.n++;
	logged[nlogged] = blk;
	return pages[nlogged++].data;
}

void
sift_newlog_end(SiftNewPageLog *l)
{
	l->x.n = 0;
}

void
sift_xlog_catch_release(SiftXlog *x, uint32 holdoff, Buffer extra)
{
	released += x->n;
	x->n = 0;
}

void
sift_page_init_part(char *page, SiftPageType type, uint64 gen, uint32 part_id)
{
	memset(page, 0, BLCKSZ);
	((PageHeader) page)->pd_lower = SIFT_PAGE_DATA_OFFSET;
}

void
sift_page_seal(char *page)
{
}

void
sift_test_phase_wait(int phase)
{
}

uint64
sift_mf_run_change(Relation rel, const uint64 *lock_ids, int nlocks, BuildFn build, void *arg, const uint8 *path_key, bool combine)
{
	return ++changes;
}

static void
reset(int fail)
{
	nlogged = allocs = released = alloc_at_lock = 0;
	fail_at = fail;
}

static SiftExtent ext[SIFT_EXTLIST_CAP * 2 + 1];
static RelationData rel;

static void
write_list(void *arg)
{
	*(BlockNumber *) arg = sift_extlist_write(&rel, 9, 3, ext, lengthof(ext));
}

static void
test_empty_list(void)
{
	reset(-1);
	SIFT_CHECKF(sift_extlist_write(&rel, 9, 3, ext, 0) == InvalidBlockNumber, "a list of no extent names no block");
	SIFT_CHECK(allocs == 0 && nlogged == 0);
}

static void
test_chain_links(void)
{
	BlockNumber head = InvalidBlockNumber;

	for (int i = 0; i < lengthof(ext); i++)
		ext[i] = (SiftExtent) {.start = 1000 + i,.nblocks = 1};
	reset(-1);
	SIFT_CHECK(pgshim_try(write_list, &head));
	SIFT_CHECK(allocs == 3 && nlogged == 3 && alloc_at_lock == 3);
	SIFT_CHECKF(head == 100 && logged[0] == 102, "the head is the first block, the last page is built first");
	for (int i = 0; i < nlogged; i++)
	{
		const SiftExtentListPageData *l = (const SiftExtentListPageData *) SiftPageGetData(pages[i].data);
		int			p = (int) (logged[i] - 100);

		SIFT_CHECKF(l->next_blk == (p + 1 < 3 ? 100 + p + 1 : InvalidBlockNumber), "page %d links to the next one", p);
		SIFT_CHECK(l->nentries == (p < 2 ? SIFT_EXTLIST_CAP : 1) && l->ext[0].start == 1000 + p * SIFT_EXTLIST_CAP);
	}
}

static void
test_error_releases(void)
{
	BlockNumber head = InvalidBlockNumber;

	pgshim_error_hook = pgtry_throw;
	reset(2);
	SIFT_CHECKF(!pgshim_try(write_list, &head), "the error goes on");
	SIFT_CHECKF(released == 2, "the two buffers of the open record are given back (%d)", released);
	pgshim_error_hook = NULL;
}

static void
test_many_none(void)
{
	changes = 0;
	SIFT_CHECK(sift_manifest_commit_many(&rel, NULL, 0) == 0 && changes == 0);
	SIFT_CHECK(sift_manifest_commit_many(&rel, &(SiftManifestEdit) {0}, 1) == 1 && changes == 1);
}

int
main(void)
{
	rel.rd_rel = &(FormData_pg_class) {.relname = {"idx"}};
	test_empty_list();
	test_chain_links();
	test_error_releases();
	test_many_none();
	return sift_check_summary();
}
