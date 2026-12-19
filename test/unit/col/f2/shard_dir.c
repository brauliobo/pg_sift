/*
 * test/unit/col/f2/shard_dir.c - the errors of the hot micro-slab directory (col/f2/l0/shard_dir.c) over pages in memory, where a record that is done is written and one that is not
 * leaves nothing: an allocator that fails in the middle of a batch leaves no request placed, so that the retry the combiner gives every request of it places each once; a commit of
 * the anchor that fails leaves the tails of the directory open, as the writers that go on into it append to them. A flush takes, writes and commits no page while it holds the shard stripes, and
 * the shared table of the hot partitions gives the entry of a partition that is cold, or that no one uses, to another partition.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <setjmp.h>

#include "test/common/bench.h"
#include "test/common/pgshim.h"

#include "col/f2/l0/href_fetch.h"

#define SIFT_HREF_STANDALONE 1
#include "col/f2/l0/shard_dir.c"
#include "col/f2/l0/shard_retire.c"

enum { NPAGES = 280, NSHARDS = 2, NITEMS = 16, REC_BYTES = 3000 };

typedef struct MemIo
{
	PGAlignedBlock page[NPAGES];
	PGAlignedBlock work[SIFT_L0_REC_PAGES];
	BlockNumber wblk[SIFT_L0_REC_PAGES];
	int			nwork;
	BlockNumber next;
	int			allocs_left;	/* -1: no failure */
	int			pool_left;		/* the pages the pool of the file holds, -1: no end */
	bool		released[NPAGES];
} MemIo;

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
static MemIo mem;
static sigjmp_buf fail_jmp;
static bool stripes_held;
static int	io_under_stripes;
static uint32 chain_reads;
static SiftL0GcSlot items[NITEMS];

void
sift_page_seal(Page page)
{
}

void
sift_xlog_catch_release(SiftXlog *x, uint32 holdoff, Buffer extra)
{
	SIFT_CHECK(x->n == 0 && extra == InvalidBuffer);
	mem.nwork = 0;
}

void
sift_fsm_release_quiet(Relation rel, const SiftExtent *ext, int n, FullTransactionId safexid)
{
	for (int i = 0; i < n; i++)
	{
		SIFT_CHECK(ext[i].nblocks == 1 && !mem.released[ext[i].start]);
		mem.released[ext[i].start] = true;
	}
}

void
sift_fsm_release_unpublished_blocks_quiet(Relation rel, const BlockNumber *blocks, int *n)
{
	for (int i = 0; i < *n; i++)
	{
		SiftExtent ext = {.start = blocks[i], .nblocks = 1};

		sift_fsm_release_quiet(rel, &ext, 1, InvalidFullTransactionId);
	}
	*n = 0;
}

FullTransactionId
ReadNextFullTransactionId(void)
{
	return FullTransactionIdFromEpochAndXid(0, 1000);
}

uint32
sift_l0_gc_lock_shards(SiftL0GroupCommit *gc, const RelFileLocator *loc, uint64 part_id, uint32 nshards, uint32 *held)
{
	stripes_held = true;
	return 0;
}

void
sift_l0_gc_unlock_shards(SiftL0GroupCommit *gc, const uint32 *held, uint32 nheld)
{
	stripes_held = false;
}

void
LWLockInitialize(LWLock *lock, int tranche_id)
{
}

bool
LWLockAcquire(LWLock *lock, LWLockMode mode)
{
	return true;
}

void
LWLockRelease(LWLock *lock)
{
}

static void
host_init(char *pg)
{
	PageHeader	ph = (PageHeader) pg;

	memset(pg, 0, BLCKSZ);
	ph->pd_special = ph->pd_upper = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	ph->pd_lower = SIFT_PAGE_DATA_OFFSET;
}

static BlockNumber
m_alloc(void *ctx)
{
	io_under_stripes += stripes_held;
	if (mem.allocs_left == 0)
		siglongjmp(fail_jmp, 1);
	if (mem.allocs_left > 0)
		mem.allocs_left--;
	return mem.next++;
}

static bool
m_alloc_pooled(void *ctx, BlockNumber *blks, int n)
{
	if (mem.pool_left >= 0 && mem.pool_left < n)
		return false;
	if (mem.pool_left >= 0)
		mem.pool_left -= n;
	for (int i = 0; i < n; i++)
		blks[i] = mem.next++;
	return true;
}

static void
m_release(void *ctx, const BlockNumber *blocks, int n)
{
}

static void
m_begin(void *ctx)
{
	mem.nwork = 0;
}

static char *
m_page(void *ctx, BlockNumber blk, SiftPageType type, bool full)
{
	for (int i = 0; i < mem.nwork; i++)
		if (mem.wblk[i] == blk)
			return mem.work[i].data;
	mem.wblk[mem.nwork] = blk;
	if (full)
		host_init(mem.work[mem.nwork].data);
	else
		memcpy(mem.work[mem.nwork].data, mem.page[blk].data, BLCKSZ);
	SiftPageGetOpaque(mem.work[mem.nwork].data)->type = type;
	return mem.work[mem.nwork++].data;
}

static void
m_done(void *ctx)
{
	io_under_stripes += stripes_held;
	for (int i = 0; i < mem.nwork; i++)
		memcpy(mem.page[mem.wblk[i]].data, mem.work[i].data, BLCKSZ);
	mem.nwork = 0;
}

static void
m_abort(void *ctx)
{
	mem.nwork = 0;
}

static const char *
m_read(void *ctx, BlockNumber blk, SiftPageType type)
{
	const char *pg = mem.page[blk].data;

	chain_reads += type == SIFT_PT_PEND_DEL || !sift_l0_page_is_dir(pg);
	return pg;
}

static void
m_unread(void *ctx, BlockNumber blk)
{
}

static const SiftL0PageIO io = {.alloc = m_alloc,.alloc_pooled = m_alloc_pooled,.release = m_release,.record_begin = m_begin,.record_page = m_page,.record_done = m_done,.record_abort = m_abort,
.read_lock = m_read,.read_unlock = m_unread};

static void
count_rows(void *ctx, const SiftL0BatchHeader *rec)
{
	*(uint32 *) ctx += rec->nrows;
}

static uint32
rows_of(BlockNumber anchor)
{
	uint32		rows = 0;
	SiftL0ScanVisitor v = {.batch = count_rows,.ctx = &rows};

	sift_l0_scan(&io, anchor, &v, true);
	return rows;
}

typedef struct SlabScan
{
	uint32		units;
	uint32		rows;
} SlabScan;

static void
read_unit(void *ctx, BlockNumber head)
{
	SlabScan   *scan = ctx;

	scan->units++;
	scan->rows += rows_of(head);
}

static void
check_slab_units(BlockNumber anchor, uint32 units, uint32 rows)
{
	SlabScan	scan = {0};
	SiftL0ScanVisitor v = {.slab = read_unit,.ctx = &scan};

	sift_l0_scan(&io, anchor, &v, true);
	SIFT_CHECKF(scan.units == units && scan.rows == rows, "%u slab units hold %u rows", scan.units, scan.rows);
}

static BlockNumber
fresh_dir(SiftL0ShardShm *shm)
{
	BlockNumber dir;

	memset(&mem, 0, sizeof(mem));
	mem.allocs_left = -1;
	mem.pool_left = -1;
	memset(shm, 0, sizeof(*shm));
	pg_atomic_init_u64(&shm->write_epoch, 0);
	dir = sift_l0_dir_create(&io, NSHARDS, NO_BLOCK, 1, 0, FullTransactionIdFromEpochAndXid(0, 3));
	sift_l0_shm_load(&io, shm, dir);
	return dir;
}

static void
make_items(BlockNumber dir)
{
	for (int i = 0; i < NITEMS; i++)
	{
		SiftL0BatchHeader *rec = (SiftL0BatchHeader *) items[i].payload;

		memset(&items[i].h, 0, sizeof(items[i].h));
		items[i].h.slab_bytes = REC_BYTES;
		items[i].h.expect_slab_blk = dir;
		memset(rec, 0, REC_BYTES);
		*rec = (SiftL0BatchHeader) {.nrows = 1,.bytes = REC_BYTES,.xmin = 100 + i};
	}
}

static SiftL0GcSlot *const batch[NITEMS] = {&items[0], &items[1], &items[2], &items[3], &items[4], &items[5], &items[6], &items[7], &items[8], &items[9], &items[10],
&items[11], &items[12], &items[13], &items[14], &items[15]};

/* A compact record (the first SIFT_L0_COMPACT_HDR bytes of a header, no key bounds) is shorter than a full header: the last one of a page is read as the others */
static void
test_compact_records_scan(void)
{
	SiftL0ShardShm shm;
	BlockNumber dir = fresh_dir(&shm);
	SiftL0ShardCtx c = {.io = &io,.shm = &shm};

	make_items(dir);
	for (int i = 0; i < NITEMS; i++)
	{
		SiftL0BatchHeader *rec = (SiftL0BatchHeader *) items[i].payload;

		items[i].h.slab_bytes = 80;
		rec->bytes = 80;
		rec->flags = SIFT_L0_BATCH_ROW_COMPACT;
	}
	sift_l0_shard_apply(&c, batch, NITEMS);
	SIFT_CHECKF(rows_of(dir) == NITEMS, "the compact records of 80 bytes are read back (%u rows of %d)", rows_of(dir), NITEMS);
	check_slab_units(dir, 1, NITEMS);
}

static void
throw_damage(void)
{
	siglongjmp(fail_jmp, 1);
}

/* A record whose length is no multiple of 8 bytes, or no longer than its header, is damage of the slab page: the reader stops there and does not take the bytes after it for a record */
static void
test_record_length_is_damage(void)
{
	static const uint32 bad[] = {REC_BYTES - 4, sizeof(SiftL0BatchHeader)};

	for (int b = 0; b < lengthof(bad); b++)
	{
		SiftL0ShardShm shm;
		BlockNumber dir = fresh_dir(&shm);
		SiftL0ShardCtx c = {.io = &io,.shm = &shm};
		SiftL0BatchHeader *rec;
		volatile bool raised = false;

		make_items(dir);
		sift_l0_shard_apply(&c, batch, 1);
		rec = (SiftL0BatchHeader *) (mem.page[pg_atomic_read_u32(&shm.tail[0])].data + SIFT_L0_PAGE_DATA_OFFSET + sizeof(SiftL0SlabPageData));
		SIFT_CHECKF(rec->bytes == REC_BYTES, "the first record of the tail is the one applied (%u bytes)", rec->bytes);
		rec->bytes = bad[b];
		pgshim_error_hook = throw_damage;
		if (sigsetjmp(fail_jmp, 0) == 0)
			(void) rows_of(dir);
		else
			raised = true;
		pgshim_error_hook = NULL;
		SIFT_CHECKF(raised, "a record of %u bytes is reported as damage", bad[b]);
	}
}

static void
test_dry_pool_places_nothing(void)
{
	SiftL0ShardShm shm;
	BlockNumber dir = fresh_dir(&shm);
	SiftL0ShardCtx c = {.io = &io,.shm = &shm};

	make_items(dir);
	mem.allocs_left = 0;
	mem.pool_left = 2;
	if (sigsetjmp(fail_jmp, 0) != 0)
		SIFT_CHECKF(false, "the apply asked the allocator for a page under the stripe");
	sift_l0_shard_apply(&c, batch, NITEMS);
	SIFT_CHECKF(items[0].h.hdr.result == SIFT_L0_GC_NO_PAGES && items[NITEMS - 1].h.hdr.result == SIFT_L0_GC_NO_PAGES,
				"a batch the pool has too few pages for asks its writers for pages, not for the anchor again (a writer that reads the same anchor would submit forever)");
	SIFT_CHECKF(rows_of(dir) == 0 && mem.pool_left == 2, "a batch the pool has too few pages for places no request and takes no page (%u rows)", rows_of(dir));
	mem.pool_left = -1;
	sift_l0_shard_apply(&c, batch, NITEMS);
	mem.allocs_left = -1;
	SIFT_CHECKF(rows_of(dir) == NITEMS, "the retry of every request places each once, its pages from the pool (%u rows of %d)", rows_of(dir), NITEMS);
}

static void
fail_anchor(void *ctx, BlockNumber anchor, SiftL0Totals totals)
{
	siglongjmp(fail_jmp, 1);
}

static void
test_failed_anchor_leaves_tails_open(void)
{
	SiftL0ShardShm shm;
	BlockNumber dir = fresh_dir(&shm);
	SiftL0ShardDirData d = sift_l0_dir_read(&io, dir);
	SiftL0Flush f = {.io = &io,.shm = &shm,.old_dir = dir,.floor = FullTransactionIdFromEpochAndXid(0, 3)};
	bool		failed = false;

	if (sigsetjmp(fail_jmp, 0) == 0)
		sift_l0_flush_seal(&f, fail_anchor, NULL);
	else
		failed = true;
	SIFT_CHECKF(failed, "the commit of the new anchor fails");
	SIFT_CHECK(pg_atomic_read_u32(&shm.dir_blk) == NO_BLOCK);
	sift_l0_flush_resume(&f, dir);
	SIFT_CHECKF(pg_atomic_read_u32(&shm.dir_blk) == dir, "the writers resume on the old directory");
	for (uint32 s = 0; s < NSHARDS; s++)
		SIFT_CHECKF((SIFT_L0_SL(mem.page[d.slab_tail[s]].data)->flags & SIFT_L0_SLAB_NOCRC_OPEN) != 0, "the tail of shard %u takes appends", s);
}

static void
note_anchor(void *ctx, BlockNumber anchor, SiftL0Totals totals)
{
	io_under_stripes += stripes_held;
	*(BlockNumber *) ctx = anchor;
}

static void
test_flush_holds_no_stripe_across_io(void)
{
	SiftL0ShardShm shm;
	BlockNumber dir = fresh_dir(&shm);
	SiftL0ShardCtx c = {.io = &io,.shm = &shm};
	SiftL0Flush f = {.io = &io,.shm = &shm,.old_dir = dir,.floor = FullTransactionIdFromEpochAndXid(0, 3)};
	BlockNumber anchor = NO_BLOCK;

	make_items(dir);
	sift_l0_shard_apply(&c, batch, NITEMS / 2);
	io_under_stripes = 0;
	sift_l0_flush_seal(&f, note_anchor, &anchor);
	SIFT_CHECKF(anchor == f.active_dir && pg_atomic_read_u32(&shm.dir_blk) == f.active_dir, "the seal commits and installs the new directory");
	make_items(f.active_dir);
	sift_l0_shard_apply(&c, batch, NITEMS / 4);
	check_slab_units(anchor, 2, 3 * NITEMS / 4);
	io_under_stripes = 0;
	sift_l0_flush_publish(&f, note_anchor, &anchor);
	sift_l0_flush_retire(&f);
	SIFT_CHECKF(io_under_stripes == 0, "the flush takes, writes and commits no page under the stripes (%d did)", io_under_stripes);
	SIFT_CHECKF(anchor != NO_BLOCK && pg_atomic_read_u32(&shm.dir_blk) == anchor, "the writers go to the published directory");
	SIFT_CHECKF(rows_of(anchor) == NITEMS / 4, "the published directory holds the rows placed after the seal (%u)", rows_of(anchor));
}

typedef struct Published
{
	BlockNumber anchor;
	SiftL0Totals totals;
} Published;

static void
capture_totals(void *ctx, BlockNumber anchor, SiftL0Totals totals)
{
	*(Published *) ctx = (Published) {anchor, totals};
}

static void
test_flush_totals(void)
{
	static const uint32 sizes[] = {4, 16};

	for (int i = 0; i < lengthof(sizes); i++)
	{
		SiftL0ShardShm shm;
		BlockNumber dir = fresh_dir(&shm);
		SiftL0ShardCtx c = {.io = &io,.shm = &shm};
		SiftL0Flush f = {.io = &io,.shm = &shm,.old_dir = dir,.floor = FullTransactionIdFromEpochAndXid(0, 3)};
		Published sealed, published;
		uint32		n = sizes[i], rows = n * 128, pages = NSHARDS + (n - 1) / 2;
		uint32		seal_reads, publish_reads;

		make_items(dir);
		for (uint32 j = 0; j < n; j++)
			((SiftL0BatchHeader *) items[j].payload)->nrows = 128;
		sift_l0_shard_apply(&c, batch, n);
		chain_reads = 0;
		sift_l0_flush_seal(&f, capture_totals, &sealed);
		seal_reads = chain_reads;
#ifndef USE_ASSERT_CHECKING
		SIFT_CHECKF(seal_reads == 2 * NSHARDS, "seal read %u slab or pending-delete pages for %u rows, not the tails of both directories", seal_reads, rows);
#endif
		SIFT_CHECK(sealed.anchor == f.active_dir && sealed.totals.rows == rows && sealed.totals.pages == 2 + NSHARDS + pages);

		for (uint32 j = 0; j < n; j++)
			items[j].h.expect_slab_blk = f.active_dir;
		sift_l0_shard_apply(&c, batch, n);
		chain_reads = 0;
		sift_l0_flush_publish(&f, capture_totals, &published);
		publish_reads = chain_reads;
#ifndef USE_ASSERT_CHECKING
		SIFT_CHECKF(publish_reads == NSHARDS, "publish read %u slab or pending-delete pages for %u rows, not the shard tails", publish_reads, rows);
#endif
		SIFT_CHECK(published.anchor == f.replacement && published.totals.rows == rows && published.totals.pages == 1 + pages);
		SIFT_CHECK(rows_of(published.anchor) == rows);
		printf("flush totals for %u rows: seal read %u chain pages, publish read %u chain pages\n", rows, seal_reads, publish_reads);
	}
}

static void
test_flush_pending_pages(void)
{
	SiftL0ShardShm shm;
	BlockNumber dir = fresh_dir(&shm);
	SiftL0ShardCtx c = {.io = &io,.shm = &shm};
	SiftL0Flush f = {.io = &io,.shm = &shm,.old_dir = dir,.floor = FullTransactionIdFromEpochAndXid(0, 3)};
	Published published;
	SiftL0ShardDirData legacy;
	SiftL0Totals totals;
	const uint32 pending = 257;

	sift_l0_flush_seal(&f, capture_totals, &published);
	for (uint32 i = 0; i < pending; i++)
		rotate_pd(&c, 0, io.alloc(io.ctx));
	sift_l0_flush_publish(&f, capture_totals, &published);
	SIFT_CHECK(published.anchor != NO_BLOCK && published.totals.rows == 0);
	SIFT_CHECK(published.totals.pd_pages == pending && published.totals.pages == 1 + NSHARDS + pending);

	legacy = sift_l0_dir_read(&io, published.anchor);
	legacy.dir_flags &= ~SIFT_L0_DIR_PD_PAGES;
	legacy.pd_pages[0] = 256;
	totals = sift_l0_dir_totals(&io, published.anchor, legacy, false);
	SIFT_CHECK(totals.pd_pages == pending && totals.pages == published.totals.pages);
}

/* Pending-delete pages alone want the flush that bounds their uint16 count, at a cap reduced to 16 pages */
static void
test_pending_pages_want_flush(void)
{
	SiftL0ShardShm shm;
	SiftL0ShardCtx c = {.io = &io,.shm = &shm,.flush_now_pages = 16};
	uint32		async_at = 0;

	(void) fresh_dir(&shm);
	for (uint32 i = 1; pg_atomic_read_u32(&shm.flush_wanted) != SIFT_L0_FLUSH_NOW; i++)
	{
		SIFT_CHECK(i <= 16);
		rotate_pd(&c, 0, io.alloc(io.ctx));
		if (async_at == 0 && pg_atomic_read_u32(&shm.flush_wanted) == SIFT_L0_FLUSH_ASYNC)
			async_at = i;
	}
	SIFT_CHECKF(async_at == 16 / 4 - NSHARDS, "the async flush was wanted at %u pending-delete pages", async_at);
	SIFT_CHECK(sift_l0_dir_read(&io, pg_atomic_read_u32(&shm.dir_blk)).pd_pages[0] == 16 - NSHARDS);
}

enum { NPARTS = 300 };

static SiftL0HotTable hot;

static RelFileLocator
part_loc(uint32 rel)
{
	return (RelFileLocator) {.spcOid = 1663,.dbOid = 5,.relNumber = 16384 + rel};
}

/* Partitions that went cold, or that no one uses any more (a dropped table), give their entries to new ones */
static void
test_hot_entries_are_reclaimed(bool unload)
{
	int			claimed = 0;

	memset(&hot, 0, sizeof(hot));
	sift_l0_hot_init(&hot, 0);
	for (uint32 r = 0; r < NPARTS; r++)
	{
		RelFileLocator loc = part_loc(r + (unload ? 0 : NPARTS));
		SiftL0ShardShm *e = sift_l0_hot_claim(&hot, &loc, 1);

		if (e == NULL)
			continue;
		claimed++;
		SIFT_CHECKF(sift_l0_hot_find(&hot, &loc, 1) == e, "the partition finds its entry");
		sift_l0_hot_unpin(e);
		pg_atomic_write_u32(&e->dir_blk, 7);
		if (unload)
			sift_l0_shm_unload(e);
		sift_l0_hot_unpin(e);
	}
	SIFT_CHECKF(claimed == NPARTS, "%s: every one of %d partitions has an entry (%d)", unload ? "cold" : "idle", NPARTS, claimed);
}

/* An entry that a flush or a promotion holds is given to no other partition */
static void
test_pinned_entry_stays(void)
{
	RelFileLocator a = part_loc(0);
	SiftL0ShardShm *ea;
	int			given = 0;

	memset(&hot, 0, sizeof(hot));
	sift_l0_hot_init(&hot, 0);
	ea = sift_l0_hot_claim(&hot, &a, 1);
	for (uint32 r = 1; r < NPARTS; r++)
	{
		RelFileLocator loc = part_loc(r);
		SiftL0ShardShm *e = sift_l0_hot_claim(&hot, &loc, 1);

		given += e == ea;
		if (e != NULL)
			sift_l0_hot_unpin(e);
	}
	SIFT_CHECKF(given == 0 && sift_l0_hot_find(&hot, &a, 1) == ea, "the held entry stays the partition's");
	sift_l0_hot_unpin(ea);
	sift_l0_hot_unpin(ea);
}

/* P0-04: sift_l0_dir_promote walks cold_tail and sets dir->min_xid to older(floor, cold_min_xid) */
static void
test_dir_promote_preserves_cold_min_xid(void)
{
	SiftL0ShardShm shm;
	BlockNumber p0, p1, p2, dir;
	SiftL0SlabPageData *sl;

	(void) fresh_dir(&shm);
	p0 = m_alloc(NULL);
	p1 = m_alloc(NULL);
	p2 = m_alloc(NULL);
	host_init(mem.page[p0].data);
	sift_l0_slab_format(mem.page[p0].data, NO_BLOCK, 1, 1);
	SIFT_L0_SL(mem.page[p0].data)->min_xid = FullTransactionIdFromEpochAndXid(0, 120);
	host_init(mem.page[p1].data);
	sift_l0_slab_format(mem.page[p1].data, p0, 2, 2);
	SIFT_L0_SL(mem.page[p1].data)->min_xid = FullTransactionIdFromEpochAndXid(0, 90);
	host_init(mem.page[p2].data);
	sift_l0_slab_format(mem.page[p2].data, p1, 3, 3);
	SIFT_L0_SL(mem.page[p2].data)->min_xid = FullTransactionIdFromEpochAndXid(0, 300);

	dir = sift_l0_dir_promote(&io, p2, NSHARDS, FullTransactionIdFromEpochAndXid(0, 500));
	sl = SIFT_L0_SL(mem.page[dir].data);
	SIFT_CHECKF(FullTransactionIdEquals(sl->min_xid, FullTransactionIdFromEpochAndXid(0, 90)),
				"promoted dir min_xid preserves oldest cold page xid 90 (got %llu)",
				(unsigned long long) U64FromFullTransactionId(sl->min_xid));

	dir = sift_l0_dir_promote(&io, p2, NSHARDS, FullTransactionIdFromEpochAndXid(0, 50));
	sl = SIFT_L0_SL(mem.page[dir].data);
	SIFT_CHECKF(FullTransactionIdEquals(sl->min_xid, FullTransactionIdFromEpochAndXid(0, 50)),
				"promoted dir min_xid preserves older floor xid 50 (got %llu)",
				(unsigned long long) U64FromFullTransactionId(sl->min_xid));
}

static bool fail_on_rotate;

static char *
m_page_fail_rotate(void *ctx, BlockNumber blk, SiftPageType type, bool full)
{
	if (fail_on_rotate && full)
		siglongjmp(fail_jmp, 1);
	return m_page(ctx, blk, type, full);
}

/* P0-02: Round-1 placed items are stamped SIFT_COMB_APPLIED and leader committed=true before rotate_slab fails */
static void
test_multiround_partial_apply_stamps(void)
{
	SiftL0ShardShm shm;
	BlockNumber dir = fresh_dir(&shm);
	SiftL0PageIO fio = io;
	volatile bool committed = false;
	SiftL0ShardCtx c = {.io = &fio,.shm = &shm,.committed = &committed,.leader_procno = 7};
	volatile bool threw = false;

	fio.record_page = m_page_fail_rotate;
	make_items(dir);
	/* 3 items of 3000B each: 2 fit on Round 1 (6000B <= 8112B), 3rd triggers rotate_slab */
	items[0].h.hdr.procno = 7;
	items[1].h.hdr.procno = 8;
	items[2].h.hdr.procno = 9;
	pg_atomic_write_u32(&items[0].h.hdr.state, SIFT_COMB_WAITING);
	pg_atomic_write_u32(&items[1].h.hdr.state, SIFT_COMB_APPLYING);
	pg_atomic_write_u32(&items[2].h.hdr.state, SIFT_COMB_APPLYING);

	fail_on_rotate = true;
	if (sigsetjmp(fail_jmp, 0) == 0)
		sift_l0_shard_apply(&c, batch, 3);
	else
		threw = true;
	fail_on_rotate = false;

	SIFT_CHECK(threw);
	SIFT_CHECKF(committed, "leader committed=true must be set after Round 1 before rotate_slab fails");
	SIFT_CHECKF(pg_atomic_read_u32(&items[0].h.hdr.state) == SIFT_COMB_APPLIED &&
				items[0].h.hdr.result == SIFT_L0_GC_APPLIED,
				"Round-1 item 0 stamped SIFT_COMB_APPLIED");
	SIFT_CHECKF(pg_atomic_read_u32(&items[1].h.hdr.state) == SIFT_COMB_APPLIED &&
				items[1].h.hdr.result == SIFT_L0_GC_APPLIED,
				"Round-1 item 1 stamped SIFT_COMB_APPLIED");
	SIFT_CHECKF(pg_atomic_read_u32(&items[2].h.hdr.state) == SIFT_COMB_APPLYING,
				"unplaced item 2 stays SIFT_COMB_APPLYING for SIFT_COMB_RETRY");
}

static char *
m_page_fail_pd(void *ctx, BlockNumber blk, SiftPageType type, bool full)
{
	if (full && type == SIFT_PT_PEND_DEL)
		siglongjmp(fail_jmp, 1);
	return m_page(ctx, blk, type, full);
}

static void
test_mixed_round_retry(void)
{
	static SiftL0ShardShm shm;
	static SiftHrefIo pool;
	static RelationData rel;
	BlockNumber dir = fresh_dir(&shm);
	BlockNumber first_spare = mem.next;
	SiftL0PageIO fio = io;
	SiftL0ShardCtx c = {.io = &fio,.shm = &shm};
	SiftL0GcSlot *retry[3];
	uint32		nretry = 0;
	volatile bool threw = false;

	make_items(dir);
	items[1].h.ndels = 1;
	memset(items[1].payload + REC_BYTES, 0, sizeof(SiftL0GcDel));
	for (int i = 0; i < lengthof(retry); i++)
		pg_atomic_write_u32(&items[i].h.hdr.state, SIFT_COMB_APPLYING);
	sift_href_io_init(&pool, &rel, 1);
	for (int i = 0; i < 4; i++)
		pool.spare[pool.nspare++] = (SiftMetaNew) {mem.next++, i + 1};
	pool.bare[pool.nbare++] = mem.next++;
	fio.ctx = &pool;
	fio.alloc_pooled = pool.io.alloc_pooled;
	fio.record_page = m_page_fail_pd;
	if (sigsetjmp(fail_jmp, 0) == 0)
		sift_l0_shard_apply(&c, batch, lengthof(retry));
	else
		threw = true;
	SIFT_CHECK(threw);
	SIFT_CHECK(pool.nfresh == 2);
	sift_href_io_spare_abort(&pool, 0);
	for (BlockNumber blk = first_spare; blk < mem.next; blk++)
		SIFT_CHECK(mem.released[blk]);
	SIFT_CHECK(pool.nfresh == 0 && pool.nspare == 0 && pool.nbare == 0);
	SIFT_CHECK(rows_of(dir) == 1);
	for (int i = 0; i < lengthof(retry); i++)
		if (pg_atomic_read_u32(&items[i].h.hdr.state) != SIFT_COMB_APPLIED)
			retry[nretry++] = &items[i];
	SIFT_CHECK(nretry == 2);
	c.io = &io;
	sift_l0_shard_apply(&c, retry, nretry);
	SIFT_CHECK(rows_of(dir) == lengthof(retry));
	SIFT_CHECK(SIFT_L0_PD(mem.page[pg_atomic_read_u32(&shm.pd_tail[0])].data)->nrecs == 1);
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_l0_slab_flush_rows] = SIFT_L0_SLAB_FLUSH_ROWS;
	test_dry_pool_places_nothing();
	test_compact_records_scan();
	test_record_length_is_damage();
	test_failed_anchor_leaves_tails_open();
	test_flush_holds_no_stripe_across_io();
	test_flush_totals();
	test_flush_pending_pages();
	test_pending_pages_want_flush();
	test_hot_entries_are_reclaimed(true);
	test_hot_entries_are_reclaimed(false);
	test_pinned_entry_stays();
	test_dir_promote_preserves_cold_min_xid();
	test_multiround_partial_apply_stamps();
	test_mixed_round_retry();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
bool sift_blk_covered(Relation rel, const BlockNumber *blks, int n) { pgshim_unreached("sift_blk_covered"); }
Buffer sift_blk_new(Relation rel, BlockNumber blk) { pgshim_unreached("sift_blk_new"); }
Buffer sift_blk_read(Relation rel, BlockNumber blk, int lockmode) { pgshim_unreached("sift_blk_read"); }
void sift_fsm_release(Relation rel, const SiftExtent *ext, int n, FullTransactionId safexid) { pgshim_unreached("sift_fsm_release"); }
void sift_lease_page_take(void) { pgshim_unreached("sift_lease_page_take"); }
void sift_lease_take_try(void) { pgshim_unreached("sift_lease_take_try"); }
SiftMetaNew sift_meta_new(Relation rel, struct SiftUncommittedGuard *guard) { pgshim_unreached("sift_meta_new"); }
void sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id) { pgshim_unreached("sift_page_expect"); }
void sift_page_init_part(Page page, SiftPageType type, uint64 gen, uint32 part_id) { pgshim_unreached("sift_page_init_part"); }
void sift_span_fail(const char *what, size_t need, size_t have) { pgshim_unreached("sift_span_fail"); }
