/*
 * test/unit/col/f2/shard_io.c - a failed directory load or allocation gives back the hot partition entry held by a flush and notes the orphans of its relation.
 */
#include "postgres.h"

#include "col/f2/l0/shard_io.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;

static PGAlignedBlock dir_page;
static bool fail_read;
static const RelFileLocator *noted;

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

static const char *
read_dir(void *ctx, BlockNumber blk, SiftPageType type)
{
	SIFT_CHECK(blk == 7 && type == SIFT_PT_L0_SLAB);
	if (fail_read)
		pg_re_throw();
	return dir_page.data;
}

static void
unlock_dir(void *ctx, BlockNumber blk)
{
	SIFT_CHECK(blk == 7);
}

static BlockNumber
alloc_page(void *ctx)
{
	pg_re_throw();
	return InvalidBlockNumber;
}

static bool
alloc_pooled(void *ctx, BlockNumber *blks, int n)
{
	pg_re_throw();
	return false;
}

void
sift_href_io_init(SiftHrefIo *h, Relation rel, uint32 part_id)
{
	*h = (SiftHrefIo) {.rel = rel,.part_id = part_id,.io = {.alloc = alloc_page,.alloc_pooled = alloc_pooled,.read_lock = read_dir,.read_unlock = unlock_dir}};
}

void
sift_fsm_note_orphans(const RelFileLocator *loc)
{
	noted = loc;
}

FullTransactionId
ReadNextFullTransactionId(void)
{
	return FullTransactionIdFromEpochAndXid(0, 1000);
}

TransactionId
GetOldestNonRemovableTransactionId(Relation rel)
{
	return 900;
}

#ifndef __SANITIZE_THREAD__
static RelationData rel;
static SiftL0Table t;
static SiftL0ShardShm entry;

static void
test_failed_flush(bool read_error)
{
	HotFlush	hf = {.rel = &rel};
	volatile bool failed = false;

	fail_read = read_error;
	noted = NULL;
	SIFT_L0_DIR(dir_page.data)->dir_magic = SIFT_L0_SHARD_DIR_MAGIC;
	SIFT_L0_DIR(dir_page.data)->nshards = 1;
	pg_atomic_init_u32(&entry.dir_blk, 3);
	pg_atomic_init_u32(&entry.active, 1);
	PG_TRY();
	{
		flush_shared(&hf, NULL, &t, hold(&entry), 7);
	}
	PG_CATCH();
	{
		failed = true;
	}
	PG_END_TRY();
	SIFT_CHECK(failed);
	SIFT_CHECKF(noted == &rel.rd_locator, "a failed flush notes the orphans of its relation");
	SIFT_CHECKF(nheld == 0 && pg_atomic_read_u32(&entry.active) == 0,
				"a failed flush gives its hot entry back: %d held, %u pins", nheld, pg_atomic_read_u32(&entry.active));
}

#endif

int
main(void)
{
	pgshim_keep();
#ifndef __SANITIZE_THREAD__
	/* ThreadSanitizer does not find the jmp_buf of a PG_TRY that the ERROR goes to */
	for (int i = 0; i <= HELD_MAX; i++)
		test_failed_flush(true);
	test_failed_flush(false);
#endif
	return sift_check_summary();
}
